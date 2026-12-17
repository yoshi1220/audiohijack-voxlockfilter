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

fn open(path: &Path) -> Result<WavReader<BufReader<File>>> {
    ensure!(path.is_file(), "expected a WAV file");
    let reader = WavReader::open(path)?;
    ensure!(reader.spec() == SPEC, "expected 16 kHz mono PCM16 WAV");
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

pub fn prepare_reference(path: &Path, window_ms: Option<(u32, u32)>) -> Result<Reference> {
    let mut reader = open(path)?;
    let (start, length) = match window_ms {
        Some((offset, duration)) => {
            let samples = |ms: u32| {
                ms.checked_mul(RATE / 1000)
                    .context("reference interval overflow")
            };
            (samples(offset)?, samples(duration)?)
        }
        None => (0, reader.duration().min(30 * RATE)),
    };
    ensure!(length >= 3 * RATE, "at least 3 seconds required");
    ensure!(length <= 30 * RATE, "reference interval exceeds 30 seconds");
    let end = start
        .checked_add(length)
        .context("reference interval overflow")?;
    ensure!(
        end <= reader.duration(),
        "reference interval extends past end of WAV"
    );

    // VoxLock ranks complete 10 ms frames. A nonzero trailing fraction
    // cannot make an otherwise silent enrollment usable.
    let frame = RATE / 100;
    let usable_end = end - length % frame;
    let mut samples = Vec::with_capacity(length as usize);
    // Decode the suffix too, so a truncated file never passes validation.
    for (index, sample) in reader.samples::<i16>().enumerate() {
        let value = sample?;
        if (start as usize..usable_end as usize).contains(&index) {
            samples.push(normalize(value));
        }
    }
    ensure!(
        samples.iter().any(|&x| x != 0.0),
        "silent reference in enrollment window"
    );
    Ok(Reference(samples))
}

pub fn read_input(path: &Path) -> Result<Vec<f32>> {
    let mut reader = open(path)?;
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
    fn save_is_exclusive_even_after_preflight() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("out.wav");
        check_destination(&path)?;
        save_new(&path, &[-1.0, 0.0, 1.0])?;
        assert!(save_new(&path, &[0.0]).is_err());
        let decoded = open(&path)?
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
