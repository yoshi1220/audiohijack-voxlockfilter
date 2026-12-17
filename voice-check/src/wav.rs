use std::fs::{self, File};
use std::io::{BufReader, BufWriter, ErrorKind};
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use tempfile::NamedTempFile;

pub const RATE: u32 = 16_000;
const SPEC: WavSpec = WavSpec {
    channels: 1,
    sample_rate: RATE,
    bits_per_sample: 16,
    sample_format: SampleFormat::Int,
};

fn open(path: &Path, reference: bool) -> Result<WavReader<BufReader<File>>> {
    ensure!(path.is_file(), "expected a WAV file");
    let reader = WavReader::open(path)?;
    let spec = reader.spec();
    if reference {
        ensure!(
            spec == SPEC
                || spec
                    == WavSpec {
                        sample_rate: 48_000,
                        ..SPEC
                    },
            "expected 16 or 48 kHz mono PCM16 reference WAV"
        );
    } else {
        ensure!(spec == SPEC, "expected 16 kHz mono PCM16 WAV");
    }
    Ok(reader)
}

/// Only this module can construct a validated mono, normalized reference.
pub struct Reference(Vec<f32>);

impl Reference {
    pub fn samples(&self) -> &[f32] {
        &self.0
    }
}

fn normalize(value: i16) -> f32 {
    f32::from(value) / 32768.0
}

/// Group delay of the anti-aliasing filter, in 48 kHz input frames.
pub const LOWPASS_DELAY: usize = 72;
pub type Lowpass48k = [f64; 2 * LOWPASS_DELAY + 1];

pub fn lowpass_48k() -> Lowpass48k {
    use std::f64::consts::PI;
    const CUTOFF: f64 = 7_000.0 / 48_000.0;
    let taps: Lowpass48k = std::array::from_fn(|i| {
        let x = i as f64 - LOWPASS_DELAY as f64;
        let angle = PI * x / LOWPASS_DELAY as f64;
        let window = 0.42 + 0.5 * angle.cos() + 0.08 * (2.0 * angle).cos();
        if x == 0.0 {
            2.0 * CUTOFF
        } else {
            window * (2.0 * PI * CUTOFF * x).sin() / (PI * x)
        }
    });
    let sum = taps.iter().sum::<f64>();
    taps.map(|x| x / sum)
}

/// Use complete windows only. The caller supplies either live history or
/// endpoint padding for an offline recording.
pub fn decimate_48k<'a>(
    samples: &'a [f32],
    taps: &'a Lowpass48k,
) -> impl Iterator<Item = f32> + 'a {
    samples.windows(taps.len()).step_by(3).map(move |frame| {
        let value = frame
            .iter()
            .zip(taps)
            .map(|(&x, h)| f64::from(x) * h)
            .sum::<f64>();
        value as f32
    })
}

fn downsample_48k(samples: &[f32]) -> Vec<f32> {
    // Center the filter so the excerpt needs no delay compensation.
    let mut padded = Vec::with_capacity(samples.len() + 2 * LOWPASS_DELAY);
    padded.resize(LOWPASS_DELAY, samples[0]);
    padded.extend_from_slice(samples);
    padded.resize(padded.len() + LOWPASS_DELAY, samples[samples.len() - 1]);
    decimate_48k(&padded, &lowpass_48k()).collect()
}

pub fn prepare_reference(path: &Path, window_ms: Option<(u32, u32)>) -> Result<Reference> {
    let mut reader = open(path, true)?;
    let rate = reader.spec().sample_rate;
    let (start, length) = match window_ms {
        Some((offset, duration)) => {
            let samples = |ms: u32| {
                ms.checked_mul(rate / 1000)
                    .context("reference interval overflow")
            };
            (samples(offset)?, samples(duration)?)
        }
        None => (0, reader.duration().min(30 * rate)),
    };
    ensure!(length >= 3 * rate, "at least 3 seconds required");
    ensure!(length <= 30 * rate, "reference interval exceeds 30 seconds");
    let end = start
        .checked_add(length)
        .context("reference interval overflow")?;
    ensure!(
        end <= reader.duration(),
        "reference interval extends past end of WAV"
    );

    // VoxLock ranks complete 10 ms frames. A nonzero trailing fraction
    // cannot make an otherwise silent enrollment usable.
    let frame = rate / 100;
    let usable_end = end - length % frame;
    let mut samples = Vec::with_capacity(length as usize);
    // Decode the suffix too, so a truncated file never passes validation.
    for (index, sample) in reader.samples::<i16>().enumerate() {
        let value = sample?;
        if (start as usize..usable_end as usize).contains(&index) {
            samples.push(normalize(value));
        }
    }
    if rate == 48_000 {
        samples = downsample_48k(&samples);
    }
    ensure!(
        samples.len() >= 3 * RATE as usize,
        "at least 3 seconds required"
    );
    ensure!(
        samples.iter().all(|x| (-1.0..=1.0).contains(x)),
        "invalid reference after conversion"
    );
    ensure!(
        samples.iter().any(|&x| x != 0.0),
        "silent reference in enrollment window"
    );
    Ok(Reference(samples))
}

pub fn read_input(path: &Path) -> Result<Vec<f32>> {
    let mut reader = open(path, false)?;
    // VoxLock flushes the original signal if it never fills its 256-sample pad.
    ensure!(reader.duration() > 256, "recording too short for VoxLock");
    let mut samples = Vec::new();
    for sample in reader.samples::<i16>() {
        samples.push(normalize(sample?));
    }
    Ok(samples)
}

pub fn check_destination(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => bail!("--output already exists"),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).context("cannot inspect --output"),
    }
}

fn write_pcm16(file: &mut File, samples: impl Iterator<Item = Result<i16>>) -> Result<()> {
    let mut writer = WavWriter::new(BufWriter::new(file), SPEC)?;
    for value in samples {
        writer.write_sample(value?)?;
    }
    writer.finalize()?;
    Ok(())
}

pub fn save_new(path: &Path, samples: &[f32]) -> Result<()> {
    // Keep incomplete files private and publish without replacing even a
    // symlink or a file created since check_destination().
    let mut temp = NamedTempFile::new_in(path.parent().context("missing output directory")?)?;
    let pcm = samples.iter().map(|value| {
        ensure!(value.is_finite(), "non-finite output sample");
        Ok((value * 32768.0).round() as i16)
    });
    write_pcm16(temp.as_file_mut(), pcm)?;
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpt_preserves_pcm_without_reopening_the_source() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("reference.wav");
        let samples = (0..48_016).map(|i| i as i16).collect::<Vec<_>>();
        write_pcm16(&mut File::create(&path)?, samples.iter().copied().map(Ok))?;
        let original = fs::read(&path)?;
        let reference = prepare_reference(&path, Some((1, 3000)))?;
        assert!(fs::read(&path)? == original);
        fs::remove_file(&path)?;
        assert!(reference
            .samples()
            .iter()
            .copied()
            .eq(samples[16..].iter().copied().map(normalize)));
        Ok(())
    }

    #[test]
    fn validates_only_selected_audio_but_decodes_the_entire_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("reference.wav");
        let mut values = vec![0; 64_000];
        values[48_000] = 1;
        write_pcm16(&mut File::create(&path)?, values.into_iter().map(Ok))?;
        assert_eq!(prepare_reference(&path, None)?.samples().len(), 64_000);
        assert!(prepare_reference(&path, Some((0, 3000))).is_err());
        assert_eq!(
            prepare_reference(&path, Some((1000, 3000)))?
                .samples()
                .len(),
            48_000
        );
        let file = File::options().write(true).open(&path)?;
        file.set_len(file.metadata()?.len() - 2)?;
        assert!(prepare_reference(&path, Some((1, 3000))).is_err());
        Ok(())
    }

    #[test]
    fn ignores_incomplete_frames_and_audio_after_thirty_seconds() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("reference.wav");
        for length in [48_001, 48_159, 480_160] {
            let mut values = vec![0; length];
            values[length - 1] = 1;
            write_pcm16(&mut File::create(&path)?, values.into_iter().map(Ok))?;
            assert!(prepare_reference(&path, None).is_err());
        }
        Ok(())
    }

    #[test]
    fn filters_above_nyquist_before_decimation() {
        let amplitude = |hz: f32| {
            let input: Vec<_> = (0..4800)
                .map(|n| 0.5 * (std::f32::consts::TAU * hz * n as f32 / 48000.0).sin())
                .collect();
            let out = downsample_48k(&input);
            assert_eq!(out.len(), 1600);
            out[32..1568].iter().map(|x| x.abs()).fold(0_f32, f32::max)
        };
        assert!((amplitude(1000.0) - 0.5).abs() < 0.001);
        assert!(amplitude(12000.0) < 0.001);
    }

    #[test]
    fn validates_48k_excerpt_before_and_after_conversion() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("reference.wav");
        let write = |n: usize, value: i16| -> Result<()> {
            let mut writer = WavWriter::create(
                &path,
                WavSpec {
                    sample_rate: 48_000,
                    ..SPEC
                },
            )?;
            for i in 0..n {
                writer.write_sample(if i < 48 { 0 } else { value })?;
            }
            writer.finalize()?;
            Ok(())
        };
        write(143_999, 100)?;
        assert!(prepare_reference(&path, None).is_err());
        write(144_048, 0)?;
        assert!(prepare_reference(&path, None).is_err());
        write(144_048, 100)?;
        assert!(read_input(&path).is_err());
        let reference = prepare_reference(&path, Some((1, 3000)))?;
        assert_eq!(reference.samples().len(), 48_000);
        assert!(reference.samples().iter().all(|&x| x == normalize(100)));
        write(144_048, i16::MAX)?;
        assert!(prepare_reference(&path, None).is_err()); // ringing at the step
        Ok(())
    }

    #[test]
    fn save_is_exclusive_even_after_preflight() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("out.wav");
        check_destination(&path)?;
        save_new(&path, &[-1.0, 0.0, 1.0])?;
        assert!(save_new(&path, &[0.0]).is_err());
        let decoded = open(&path, false)?
            .samples::<i16>()
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(decoded, [i16::MIN, 0, i16::MAX]);
        Ok(())
    }

    #[test]
    fn invalid_result_leaves_no_wav() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("out.wav");
        assert!(save_new(&path, &[0.1, f32::NAN]).is_err());
        assert_eq!(dir.path().read_dir()?.count(), 0);
        Ok(())
    }
}
