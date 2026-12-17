mod ffi;
pub use ffi::Registered;

use std::fmt::Write as _;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::wav::Reference;

/// Input samples per VoxLock hop at 16 kHz.
pub const HOP: usize = 128;

// sherpa-onnx-voxlock-int8.tar.bz2, verified 2026-12-17.
const ENROLL: &str = "5d06048c156bb8cd422d29848e6d38fb26a7b39f6f7fd92eccf2a6ed1ce003c6";
const CHUNK: &str = "df61a9d0062b0adbcf1182302b1eb8b815f15ac47ea4923e8e164c1aff64121d";

// The native API opens paths itself. Hash and stage the same bytes, so a
// replacement of either original after verification cannot change inference.
fn verified_copy(path: &Path, expected: &str, size: u64) -> Result<NamedTempFile> {
    ensure!(path.is_file(), "model file missing");
    let mut file = File::open(path)?;
    ensure!(file.metadata()?.len() == size, "unexpected model size");
    let mut copy = tempfile::Builder::new().suffix(".onnx").tempfile()?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 65536];
    let mut remaining = size;
    while remaining > 0 {
        let n = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..n])?;
        digest.update(&buffer[..n]);
        copy.write_all(&buffer[..n])?;
        remaining -= n as u64;
    }
    let mut actual = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(actual, "{byte:02x}")?;
    }
    ensure!(actual == expected, "model SHA-256 mismatch");
    Ok(copy)
}

pub fn create(enroll: &Path, chunk: &Path, reference: &Reference) -> Result<ffi::Registered> {
    let enroll = verified_copy(enroll, ENROLL, 12_476_014).context("invalid --enroll-model")?;
    let chunk = verified_copy(chunk, CHUNK, 66_608_910).context("invalid --chunk-model")?;
    ffi::Registered::create(enroll.path(), chunk.path(), reference)
}

pub fn process(mut denoiser: ffi::Registered, input: &[f32], batch_hops: u8) -> Result<Vec<f32>> {
    ensure!(input.len() > 2 * HOP, "recording too short for VoxLock");
    ensure!((1..=100).contains(&batch_hops), "invalid batch size");
    let mut output = Vec::new();
    output
        .try_reserve_exact(input.len())
        .context("recording too large")?;
    let (first, rest) = input.split_at(HOP);
    denoiser.run(first, &mut output)?;
    ensure!(output.is_empty(), "VoxLock did not buffer the first frame");
    for block in rest.chunks(usize::from(batch_hops) * HOP) {
        denoiser.run(block, &mut output)?;
    }
    // Only for completed offline recordings. Never flush into a meeting.
    denoiser.finish(&mut output)?;
    ensure!(output.len() == input.len(), "incomplete VoxLock output");
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn checks_model_bytes_and_isolates_them_from_source_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("model");
        fs::write(&path, b"abc")?;
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let copy = verified_copy(&path, digest, 3)?;
        fs::write(&path, b"xyz")?;
        assert!(verified_copy(&path, digest, 3).is_err());
        assert_eq!(fs::read(copy.path())?, b"abc");
        Ok(())
    }
}
