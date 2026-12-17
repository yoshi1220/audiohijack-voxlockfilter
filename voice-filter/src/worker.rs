use crate::{
    BAD_WAV, ENGINE, MISSING, MODEL, Queue, READY, RELOAD, RESET, STOP, stream_elapsed, stream_time,
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering::{Acquire, Release},
    thread,
    time::{Duration, Instant},
};
use voice_check::{separation, wav};

const BLOCK: usize = crate::MAX_HOPS * crate::HOP;
const WORKER_TIMEOUT: Duration = Duration::from_millis(350);

#[derive(PartialEq)]
struct Stamp(u64, u64, i64, i64);
fn stamp(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = path.symlink_metadata().ok()?;
    if !m.is_file() {
        return None;
    }
    Some(Stamp(m.ino(), m.len(), m.ctime(), m.ctime_nsec()))
}

struct Sources<'a> {
    paths: [&'a Path; 3],
    before: [Option<Stamp>; 3],
}

struct Loaded {
    stamps: [Option<Stamp>; 3],
    engine: separation::Registered,
}

impl<'a> Sources<'a> {
    fn snapshot(paths: [&'a Path; 3]) -> Self {
        Self {
            paths,
            before: paths.map(stamp),
        }
    }

    fn open(&self, previous: Option<Loaded>) -> Result<separation::Registered, u8> {
        let [voice, enroll, chunk] = self.paths;
        if self.before[0].is_none() {
            return Err(MISSING);
        }
        if self.before.iter().any(Option::is_none) {
            return Err(MODEL);
        }
        let previous = previous.filter(|loaded| loaded.stamps == self.before);
        let reference = wav::prepare_reference(voice, None).map_err(|_| BAD_WAV)?;
        match previous {
            Some(loaded) => loaded.engine.reenroll(&reference),
            None => separation::create(enroll, chunk, &reference),
        }
        .map_err(|_| MODEL)
    }

    fn revoke_if_changed(&self, q: &Queue, from: u8) -> bool {
        if self
            .paths
            .iter()
            .zip(&self.before)
            .any(|(p, old)| stamp(p) != *old)
        {
            q.transition(from, RELOAD);
            return true;
        }
        false
    }
}

#[derive(Default)]
struct Retry {
    failure: Option<u8>,
    delay: Duration,
}

impl Retry {
    fn next_delay(&mut self, failure: u8) -> Duration {
        self.delay = if self.failure == Some(failure) {
            (self.delay * 2).min(Duration::from_secs(16))
        } else {
            Duration::from_secs(1)
        };
        self.failure = Some(failure);
        self.delay
    }

    fn wait(&mut self, q: &Queue, failure: u8, files: &Sources<'_>) {
        let deadline = Instant::now() + self.next_delay(failure);
        while q.state.load(Acquire) == failure {
            // Recheck cheap metadata even when full verification is backed off.
            if files.revoke_if_changed(q, failure) {
                *self = Self::default();
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                // Wait for the callback to hand the queues back before retrying.
                q.transition(failure, RELOAD);
                return;
            }
            thread::park_timeout(remaining.min(Duration::from_millis(100)));
        }
    }
}

pub fn run(q: &Queue, factor: usize, dir: Option<PathBuf>, file: Option<PathBuf>) {
    let Some(file) = file else {
        q.transition(RESET, MISSING);
        return;
    };
    let Some(dir) = dir else {
        q.transition(RESET, MODEL);
        return;
    };
    let enroll = dir.join("enroll.onnx");
    let chunk = dir.join("chunk_int8.onnx");
    let mut retry = Retry::default();
    let mut previous = None;
    loop {
        match q.state.load(Acquire) {
            STOP => return,
            RESET => {}
            _ => {
                thread::park_timeout(Duration::from_millis(5));
                continue;
            }
        }
        q.input.clear();
        q.output.clear();
        let files = Sources::snapshot([&file, &enroll, &chunk]);
        match files.open(previous.take()) {
            Ok(engine) => {
                retry = Retry::default();
                if let Some(engine) = stream(q, factor, &files, engine) {
                    previous = Some(Loaded {
                        stamps: files.before,
                        engine,
                    });
                    continue;
                }
            }
            Err(error) => {
                q.transition(RESET, error);
            }
        }
        let state = q.state.load(Acquire);
        if matches!(state, MISSING | BAD_WAV | MODEL | ENGINE) {
            retry.wait(q, state, &files);
        }
    }
}

// Drop this local before the engine argument, including on unwind.
struct ReadyGuard<'a>(&'a Queue);

impl Drop for ReadyGuard<'_> {
    fn drop(&mut self) {
        self.0.transition(READY, ENGINE);
    }
}

struct InputBlock {
    samples: Vec<f32>,
    mono: Vec<f32>,
    taps: wav::Lowpass48k,
    factor: usize,
}

impl InputBlock {
    fn new(factor: usize) -> Self {
        let taps = wav::lowpass_48k();
        Self {
            samples: if factor == 1 {
                Vec::new()
            } else {
                vec![0.0; BLOCK * factor + taps.len() - factor]
            },
            mono: vec![0.0; BLOCK],
            taps,
            factor,
        }
    }

    fn read(&mut self, input: &crate::Ring, n: usize) -> Option<&[f32]> {
        if self.factor == 1 {
            return input.pop(&mut self.mono[..n]).then_some(&self.mono[..n]);
        }
        // Keep the history once per block. The first window ends at the
        // third new sample, exactly as in the sample-by-sample filter.
        let history = self.taps.len() - self.factor;
        let frames = n * self.factor;
        let block = &mut self.samples[..history + frames];
        if !input.pop(&mut block[history..]) {
            return None;
        }
        for (x, value) in self.mono[..n]
            .iter_mut()
            .zip(wav::decimate_48k(block, &self.taps))
        {
            *x = value;
        }
        block.copy_within(frames.., 0);
        Some(&self.mono[..n])
    }
}

// Only a callback-requested reset can reuse the verified models. A late
// result or a failed inference disqualifies them even if a reset raced it.
fn stream(
    q: &Queue,
    factor: usize,
    files: &Sources<'_>,
    mut engine: separation::Registered,
) -> Option<separation::Registered> {
    let mut input = InputBlock::new(factor);
    let mut output = Vec::with_capacity(BLOCK * 2);
    let mut host = Vec::with_capacity(BLOCK * 2 * factor);
    let mut prev = 0.0;
    let mut first = true;
    if files.revoke_if_changed(q, RESET) || !q.transition(RESET, READY) {
        return None;
    }
    let _ready = ReadyGuard(q);
    // Read after publishing READY. A concurrent setting change revokes
    // READY before the callback consumes any old result.
    let batch = q.hops.load(Acquire) * crate::HOP;
    let mut observed = stream_time();
    let mut checked = observed;
    while q.state.load(Acquire) == READY {
        let now = stream_time();
        if stream_elapsed(now, observed) > WORKER_TIMEOUT {
            return None;
        }
        observed = now;
        if stream_elapsed(now, checked) >= Duration::from_millis(40) {
            if files.revoke_if_changed(q, READY) {
                return None;
            }
            checked = now;
        }
        let n = if first { crate::HOP } else { batch };
        let Some(mono) = input.read(&q.input, n) else {
            thread::sleep(Duration::from_millis(2));
            continue;
        };
        output.clear();
        if engine.run(mono, &mut output).is_err() || (first && !output.is_empty()) {
            return None;
        }
        first = false;
        // Discard a late result before publishing it or updating the heartbeat.
        if files.revoke_if_changed(q, READY)
            || stream_elapsed(stream_time(), observed) > WORKER_TIMEOUT
        {
            return None;
        }
        if q.state.load(Acquire) != READY {
            break;
        }
        host.clear();
        for sample in &output {
            let x = sample.clamp(-1.0, 1.0);
            if factor == 3 {
                host.push((2.0 * prev + x) / 3.0);
                host.push((prev + 2.0 * x) / 3.0);
            }
            host.push(x);
            prev = x;
        }
        if !q.output.push(&host) {
            return None;
        }
        q.heartbeat.fetch_add(1, Release);
    }
    // Never flush a live stream. Re-enrollment also discards its tail.
    (q.state.load(Acquire) == RESET).then_some(engine)
}

#[test]
#[ignore = "verified models in VOXLOCK_MODEL_DIR"]
fn reset_cannot_reuse_models_after_a_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let voice = dir.path().join("voice.wav");
    wav::save_new(&voice, &vec![0.2; 48000]).unwrap();
    let models = PathBuf::from(std::env::var_os("VOXLOCK_MODEL_DIR").unwrap());
    let enroll = dir.path().join("enroll.onnx");
    std::fs::copy(models.join("enroll.onnx"), &enroll).unwrap();
    let chunk = models.join("chunk_int8.onnx");
    let paths = [voice.as_path(), &enroll, &chunk];
    let files = Sources::snapshot(paths);
    let loaded = Loaded {
        engine: files.open(None).unwrap(),
        stamps: files.before,
    };
    // Replace a model between the reset and the next snapshot. Keep its
    // size unchanged so only full verification can reject the new file.
    let replacement = dir.path().join("replacement");
    std::fs::File::create(&replacement)
        .unwrap()
        .set_len(enroll.metadata().unwrap().len())
        .unwrap();
    std::fs::rename(replacement, enroll.as_path()).unwrap();
    assert!(matches!(
        Sources::snapshot(paths).open(Some(loaded)),
        Err(MODEL)
    ));
}

#[test]
fn repeated_failures_back_off_until_a_file_changes() {
    let mut retry = Retry::default();
    for seconds in [1, 2, 4, 8, 16, 16] {
        assert_eq!(retry.next_delay(MODEL), Duration::from_secs(seconds));
    }
    assert_eq!(retry.next_delay(BAD_WAV), Duration::from_secs(1));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("voice.wav");
    let files = Sources::snapshot([&file; 3]);
    std::fs::write(&file, b"replacement").unwrap();
    let q = Queue::new();
    q.state.store(BAD_WAV, Release);
    retry.wait(&q, BAD_WAV, &files);
    assert_eq!(q.state.load(Acquire), RELOAD);
    assert_eq!(retry.next_delay(BAD_WAV), Duration::from_secs(1));
}

#[test]
fn engine_failure_revokes_output_but_preserves_concurrent_shutdown_or_reset() {
    let mut s = crate::Session::new(3);
    for state in [READY, STOP, RESET, RELOAD] {
        s.q.state.store(READY, Release);
        let guard = ReadyGuard(&s.q);
        s.q.state.store(state, Release);
        drop(guard);
        assert_eq!(
            s.q.state.load(Acquire),
            if state == READY { ENGINE } else { state }
        );
    }
    s.q.state.store(READY, Release);
    s.waiting = 0;
    assert!(s.q.output.push(&[0.9; 4]));
    drop(ReadyGuard(&s.q));
    let mut output = [0.9; 4];
    for raw in [false, true] {
        let mut outputs = [&mut output[..]];
        let mut b = crate::AudioBuffer::from_slices_checked(&[&[0.2; 4]], &mut outputs, 4);
        s.process(&mut b, raw);
        assert_eq!(output, [if raw { 0.2 } else { 0.0 }; 4]);
    }
}

#[test]
fn input_blocks_preserve_filter_history_and_phase_across_short_reads() {
    let sizes = [crate::HOP, 1, 17, BLOCK, 37];
    let n = sizes.iter().sum::<usize>();
    for factor in [1, 3] {
        let mut block = InputBlock::new(factor);
        let input = crate::Ring::new();
        let samples: Vec<_> = (0..n * factor).map(|i| (i as f32 * 0.04).sin()).collect();
        let mut pos = 0;
        let mut out = Vec::new();
        for count in sizes {
            let end = pos + count * factor;
            assert!(input.push(&samples[pos..end - 1]));
            assert!(block.read(&input, count).is_none());
            assert!(input.push(&samples[end - 1..end]));
            out.extend_from_slice(block.read(&input, count).unwrap());
            pos = end;
        }
        if factor == 1 {
            assert!(out == samples);
            continue;
        }
        // Independent reference: advance the filter by one output at a time.
        let taps = wav::lowpass_48k();
        let mut history = [0.0; 145];
        for (dst, frame) in out.iter().zip(samples.as_chunks::<3>().0) {
            history.copy_within(3.., 0);
            history[142..].copy_from_slice(frame);
            let expected = history
                .iter()
                .zip(&taps)
                .map(|(&x, h)| f64::from(x) * h)
                .sum::<f64>() as f32;
            assert_eq!(dst.to_bits(), expected.to_bits());
        }
    }
}

#[test]
fn change_revokes_queued_audio_before_worker_cleanup() {
    use crate::{AudioBuffer, Session};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("reference.wav");
    std::fs::write(&file, b"initial").unwrap();
    let files = Sources::snapshot([file.as_path(); 3]);
    let mut s = Session::new(3);
    s.q.state.store(READY, Release);
    assert!(!files.revoke_if_changed(&s.q, READY));
    std::fs::write(&file, b"replaced").unwrap();

    for raw in [false, true] {
        s.q.state.store(READY, Release);
        s.waiting = 0;
        assert!(s.q.output.push(&[0.9; 256]));
        assert!(files.revoke_if_changed(&s.q, READY));
        // No worker loop, handle destruction or queue clearing in between.
        assert_eq!(s.q.state.load(Acquire), RELOAD);
        let mut left = [1.; 256];
        let mut right = left;
        s.process(
            &mut AudioBuffer::from_slices_checked(
                &[&[0.2; 256], &[-0.3; 256]],
                &mut [&mut left, &mut right],
                256,
            ),
            raw,
        );
        assert_eq!(left, [if raw { 0.2 } else { 0. }; 256]);
        assert_eq!(right, [if raw { -0.3 } else { 0. }; 256]);
        assert_eq!(s.q.state.load(Acquire), RESET);
    }
    for state in [RESET, STOP] {
        s.q.state.store(state, Release);
        assert!(files.revoke_if_changed(&s.q, READY));
        assert_eq!(s.q.state.load(Acquire), state);
    }
}
