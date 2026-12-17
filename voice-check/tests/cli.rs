use std::fs;
use std::path::Path;
use std::process::Command;

use hound::{SampleFormat, WavSpec, WavWriter};
use tempfile::{tempdir, TempDir};

fn wav(path: &Path, rate: u32, length: usize, amplitude: i16) {
    let spec = WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    let mut writer = WavWriter::create(path, spec).unwrap();
    for i in 0..length {
        writer
            .write_sample(if i % 2 == 0 { amplitude } else { -amplitude })
            .unwrap();
    }
    writer.finalize().unwrap();
}

fn fixture() -> TempDir {
    let dir = tempdir().unwrap();
    wav(&dir.path().join("reference.wav"), 16000, 48000, 100);
    wav(&dir.path().join("input.wav"), 16000, 16001, 100);
    dir
}

fn cli(dir: &Path, models: &Path, output: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_voice-check"));
    cmd.current_dir(dir)
        .arg("--enroll-model")
        .arg(models.join("enroll.onnx"))
        .arg("--chunk-model")
        .arg(models.join("chunk_int8.onnx"))
        .args([
            "--voice-sample",
            "reference.wav",
            "--input",
            "input.wav",
            "--output",
            output,
        ]);
    cmd
}

fn reject(dir: &Path, output: &str, message: &str) {
    let snapshot = || {
        let mut files = std::collections::BTreeMap::new();
        for entry in dir.read_dir().unwrap() {
            let entry = entry.unwrap();
            files.insert(entry.file_name(), fs::read(entry.path()).unwrap());
        }
        files
    };
    let before = snapshot();
    let result = cli(dir, dir, output).output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains(message), "{error}");
    assert!(
        snapshot() == before,
        "changed an original or created a file"
    );
}

#[test]
fn requires_arguments() {
    let result = Command::new(env!("CARGO_BIN_EXE_voice-check"))
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    for name in [
        "--voice-sample",
        "--enroll-model",
        "--chunk-model",
        "--input",
        "--output",
    ] {
        assert!(String::from_utf8_lossy(&result.stderr).contains(name));
    }
}

#[test]
fn rejects_missing_and_altered_models() {
    let dir = fixture();
    reject(dir.path(), "new.wav", "model file missing");
    fs::write(dir.path().join("enroll.onnx"), b"invalid").unwrap();
    reject(dir.path(), "new.wav", "unexpected model size");
}

#[test]
fn rejects_short_or_silent_reference() {
    let dir = fixture();
    let path = dir.path().join("reference.wav");
    for len in [32000, 47999] {
        wav(&path, 16000, len, 100);
        reject(dir.path(), "new.wav", "3 seconds");
    }
    wav(&path, 16000, 48000, 0);
    reject(dir.path(), "new.wav", "silent reference");
}

#[test]
fn rejects_invalid_batch_sizes() {
    let dir = fixture();
    for size in ["0", "101"] {
        let result = cli(dir.path(), dir.path(), "new.wav")
            .args(["--batch-hops", size])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&result.stderr).contains("--batch-hops"));
        assert!(!dir.path().join("new.wav").exists());
    }
}

#[test]
fn rejects_invalid_reference_intervals_before_inference() {
    let dir = fixture();
    let start = "--voice-start-ms";
    let duration = "--voice-duration-ms";
    for (args, code, message) in [
        (vec![start, "1"], 2, duration),
        (vec![duration, "2999"], 2, duration),
        (vec![duration, "30001"], 2, duration),
        (vec![start, "1", duration, "3000"], 1, "past end"),
        (vec![start, "4294967295", duration, "3000"], 1, "overflow"),
        (vec![start, "268435455", duration, "3000"], 1, "overflow"),
    ] {
        let result = cli(dir.path(), dir.path(), "new.wav")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(code));
        assert!(String::from_utf8_lossy(&result.stderr).contains(message));
        assert!(!dir.path().join("new.wav").exists());
    }
}

#[test]
fn rejects_broken_and_truncated_files() {
    let dir = fixture();
    let path = dir.path().join("input.wav");
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(50)
        .unwrap();
    reject(dir.path(), "new.wav", "invalid --input");
    fs::write(dir.path().join("reference.wav"), b"invalid").unwrap();
    reject(dir.path(), "new.wav", "invalid --voice-sample");
}

#[test]
fn rejects_wrong_rate_and_inputs_too_short_to_separate() {
    let dir = fixture();
    let path = dir.path().join("input.wav");
    wav(&path, 48000, 48000, 100);
    reject(dir.path(), "new.wav", "16 kHz");
    for len in [0, 256] {
        wav(&path, 16000, len, 100);
        reject(dir.path(), "new.wav", "too short");
    }
}

#[test]
fn never_overwrites_existing_files() {
    let dir = fixture();
    fs::write(dir.path().join("result.wav"), b"existing").unwrap();
    for path in ["result.wav", "input.wav", "reference.wav"] {
        reject(dir.path(), path, "already exists");
    }
}

#[test]
#[ignore = "requires the verified VoxLock INT8 model pair in VOXLOCK_MODEL_DIR"]
fn real_models_preserve_partial_final_block() {
    let dir = fixture();
    let models = fs::canonicalize(std::env::var_os("VOXLOCK_MODEL_DIR").unwrap()).unwrap();
    let result = cli(dir.path(), &models, "result.wav").output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("RTF:"));
    let mut output = hound::WavReader::open(dir.path().join("result.wav")).unwrap();
    assert_eq!(output.duration(), 16001);
    assert_eq!(output.spec().sample_rate, 16000);
    assert!(output
        .samples::<i16>()
        .any(|s| s.unwrap().abs_diff(0) != 100));
    let single = cli(dir.path(), &models, "single.wav")
        .args(["--batch-hops", "1"])
        .output()
        .unwrap();
    assert!(single.status.success());
    assert_eq!(
        hound::WavReader::open(dir.path().join("single.wav"))
            .unwrap()
            .duration(),
        16001
    );
    // A full-length excerpt must give the same output as the original.
    let clipped = cli(dir.path(), &models, "clipped.wav")
        .args(["--voice-duration-ms", "3000"])
        .output()
        .unwrap();
    assert!(clipped.status.success());
    assert!(
        fs::read(dir.path().join("result.wav")).unwrap()
            == fs::read(dir.path().join("clipped.wav")).unwrap()
    );
}

#[test]
#[ignore = "requires the verified VoxLock INT8 model pair in VOXLOCK_MODEL_DIR"]
fn enrolls_from_memory_without_logging_the_reference_path() {
    let dir = fixture();
    let models = fs::canonicalize(std::env::var_os("VOXLOCK_MODEL_DIR").unwrap()).unwrap();
    wav(&dir.path().join("reference.wav"), 16000, 64000, 100);
    wav(&dir.path().join("input.wav"), 16000, 257, 100);
    let result = cli(dir.path(), &models, "result.wav").output().unwrap();
    assert!(result.status.success());
    for bytes in [&result.stdout, &result.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("reference.wav"));
    }
    let mut output = hound::WavReader::open(dir.path().join("result.wav")).unwrap();
    assert_eq!(output.duration(), 257);
    assert!(output
        .samples::<i16>()
        .any(|s| s.unwrap().abs_diff(0) != 100));
}
