//! The native handle stays on the calling thread. Only a successful explicit
//! enrollment exposes a stream to the processing loop.
use std::ffi::CString;
use std::path::Path;
use std::ptr::NonNull;

use anyhow::{ensure, Context, Result};
use sherpa_onnx_sys as sys;

use crate::wav::{Reference, RATE};

const HZ: i32 = RATE as i32;

// Missing from sherpa-onnx-sys 2.0.4. Signature checked against
// sherpa-onnx/c-api/c-api.h at v2.0.4.
unsafe extern "C" {
    fn SherpaOnnxOnlineSpeechDenoiserSetVoiceSample(
        handle: *const sys::OnlineSpeechDenoiser,
        pcm: *const f32,
        count: i32,
        rate: i32,
    ) -> i32;
}

struct Handle(NonNull<sys::OnlineSpeechDenoiser>);

impl Handle {
    fn enroll(self, pcm: &[f32]) -> Result<Registered> {
        let count = i32::try_from(pcm.len())?;
        // SAFETY: normalized mono samples remain alive until SetVoiceSample
        // has copied them. Failure consumes even a previously enrolled handle.
        let status = unsafe {
            SherpaOnnxOnlineSpeechDenoiserSetVoiceSample(self.0.as_ptr(), pcm.as_ptr(), count, HZ)
        };
        ensure!(status == 0, "VoxLock rejected the reference");
        Ok(Registered { handle: self })
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: sole owner of a non-null handle from Create.
        unsafe { sys::SherpaOnnxDestroyOnlineSpeechDenoiser(self.0.as_ptr()) }
    }
}

pub struct Registered {
    handle: Handle,
}

impl Registered {
    pub(super) fn create(enroll: &Path, chunk: &Path, reference: &Reference) -> Result<Self> {
        let path = |p: &Path| -> Result<CString> {
            Ok(CString::new(
                p.to_str().context("model path must be UTF-8")?,
            )?)
        };
        let enroll = path(enroll)?;
        let chunk = path(chunk)?;
        // SAFETY: the repr(C) config contains only numeric fields and raw
        // pointers. Zero initializes all unused model options as required.
        let mut config: sys::OnlineSpeechDenoiserConfig = unsafe { std::mem::zeroed() };
        config.model.num_threads = 1;
        config.model.provider = c"cpu".as_ptr();
        config.model.voxlock.enroll_model = enroll.as_ptr();
        config.model.voxlock.chunk_model = chunk.as_ptr();

        // SAFETY: Create copies the strings while both CStrings are alive.
        let raw = unsafe { sys::SherpaOnnxCreateOnlineSpeechDenoiser(&config) };
        let handle = Handle(NonNull::new(raw.cast_mut()).context("VoxLock initialization failed")?);
        // SAFETY: the live handle is private and used synchronously.
        let (rate, shift) = unsafe {
            (
                sys::SherpaOnnxOnlineSpeechDenoiserGetSampleRate(raw),
                sys::SherpaOnnxOnlineSpeechDenoiserGetFrameShiftInSamples(raw),
            )
        };
        ensure!(
            rate == HZ && shift == super::HOP as i32,
            "unexpected VoxLock format"
        );
        handle.enroll(reference.samples())
    }

    /// VoxLock rebuilds the stream and clears its history on successful
    /// SetVoiceSample. Consume the old stream even if enrollment fails.
    pub fn reenroll(self, reference: &Reference) -> Result<Self> {
        self.handle.enroll(reference.samples())
    }

    pub fn run(&mut self, input: &[f32], output: &mut Vec<f32>) -> Result<()> {
        let count = i32::try_from(input.len())?;
        // SAFETY: the handle has exclusive access and input spans count floats.
        let audio = unsafe {
            sys::SherpaOnnxOnlineSpeechDenoiserRun(
                self.handle.0.as_ptr(),
                input.as_ptr(),
                count,
                HZ,
            )
        };
        Audio(audio).append_to(output)
    }

    pub(super) fn finish(self, output: &mut Vec<f32>) -> Result<()> {
        // SAFETY: consuming the registered handle prevents use after flush.
        let audio = unsafe { sys::SherpaOnnxOnlineSpeechDenoiserFlush(self.handle.0.as_ptr()) };
        Audio(audio).append_to(output)
    }
}

struct Audio(*const sys::DenoisedAudio);

impl Audio {
    fn append_to(self, output: &mut Vec<f32>) -> Result<()> {
        // SAFETY: Run/Flush return null while buffering or an owned result
        // valid until DestroyDenoisedAudio, called by Drop on every exit.
        let Some(audio) = (unsafe { self.0.as_ref() }) else {
            return Ok(());
        };
        ensure!(
            audio.sample_rate == HZ && audio.n > 0 && !audio.samples.is_null(),
            "invalid VoxLock output"
        );
        let n = usize::try_from(audio.n)?;
        ensure!(
            n <= output.capacity() - output.len(),
            "excess VoxLock output"
        );
        // SAFETY: the native result owns n initialized floats. Copy before drop.
        let samples = unsafe { std::slice::from_raw_parts(audio.samples, n) };
        ensure!(
            samples.iter().all(|v| v.is_finite()),
            "non-finite VoxLock output"
        );
        output.extend_from_slice(samples);
        Ok(())
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: sole owner of this non-null result from Run or Flush.
            unsafe { sys::SherpaOnnxDestroyDenoisedAudio(self.0) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{separation, wav};

    #[test]
    #[ignore = "requires the verified VoxLock INT8 model pair in VOXLOCK_MODEL_DIR"]
    fn rejected_reenrollment_consumes_the_previous_handle() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("reference.wav");
        wav::save_new(&path, &vec![0.1; 3 * RATE as usize])?;
        let reference = wav::prepare_reference(&path, None)?;
        let models = std::path::PathBuf::from(std::env::var_os("VOXLOCK_MODEL_DIR").unwrap());
        let registered = separation::create(
            &models.join("enroll.onnx"),
            &models.join("chunk_int8.onnx"),
            &reference,
        )?;
        // Exercise native failure directly. The normal WAV reader rejects
        // this length before any call to the library.
        let short = &reference.samples()[..2 * RATE as usize];
        assert!(registered.handle.enroll(short).is_err());
        Ok(())
    }
}
