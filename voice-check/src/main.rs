//! Offline recording test only. This is not the meeting audio path.
use voice_check::{separation, wav};

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::Parser;

#[derive(Parser)]
#[command(
    version,
    about = "Isolate a speaker in a local recording with VoxLock INT8 (CPU)."
)]
struct Args {
    /// Verified VoxLock enroll.onnx
    #[arg(long)]
    enroll_model: PathBuf,
    /// Matching chunk_int8.onnx
    #[arg(long)]
    chunk_model: PathBuf,
    /// Directory for omitted WAV paths (default: ~/Music/Audio Hijack)
    #[arg(long)]
    audio_dir: Option<PathBuf>,
    /// Reference WAV (default: my_voice.wav, 16 or 48 kHz mono PCM16, at least 3 seconds)
    #[arg(long)]
    voice_sample: Option<PathBuf>,
    /// Start of the reference excerpt in milliseconds (default: 0)
    #[arg(long, requires = "voice_duration_ms")]
    voice_start_ms: Option<u32>,
    /// Use only this many milliseconds of the reference (3000 to 30000)
    #[arg(long, value_parser = clap::value_parser!(u32).range(3000..=30000))]
    voice_duration_ms: Option<u32>,
    /// Recording to process (default: test_mix.wav, 16 kHz mono PCM16)
    #[arg(long)]
    input: Option<PathBuf>,
    /// Number of 8 ms hops per inference call after the initial probe
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u8).range(1..=100))]
    batch_hops: u8,
    /// New WAV file, never overwritten (default: result.wav)
    #[arg(long)]
    output: Option<PathBuf>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let resolve = |explicit: Option<PathBuf>, name: &str| -> Result<PathBuf> {
        if let Some(path) = explicit {
            return Ok(path);
        }
        let directory = args.audio_dir.clone().or_else(|| {
            std::env::home_dir()
                .filter(|home| home.is_absolute())
                .map(|home| home.join("Music/Audio Hijack"))
        });
        Ok(directory
            .context("cannot locate home, specify --audio-dir")?
            .join(name))
    };
    let voice_sample = resolve(args.voice_sample, "my_voice.wav")?;
    let input = resolve(args.input, "test_mix.wav")?;
    let output = resolve(args.output, "result.wav")?;
    wav::check_destination(&output)?;
    let window = args
        .voice_duration_ms
        .map(|duration| (args.voice_start_ms.unwrap_or(0), duration));
    let reference =
        wav::prepare_reference(&voice_sample, window).context("invalid --voice-sample")?;
    let samples = wav::read_input(&input).context("invalid --input")?;
    let denoiser = separation::create(&args.enroll_model, &args.chunk_model, &reference)?;
    drop(reference);

    let start = Instant::now();
    let result = separation::process(denoiser, &samples, args.batch_hops)?;
    let elapsed = start.elapsed().as_secs_f64();
    wav::save_new(&output, &result).context("cannot save --output")?;

    let duration = samples.len() as f64 / f64::from(wav::RATE);
    println!("Processing time: {elapsed:.6} s");
    println!("Audio duration: {duration:.6} s");
    println!("RTF: {:.4}", elapsed / duration);
    Ok(())
}
