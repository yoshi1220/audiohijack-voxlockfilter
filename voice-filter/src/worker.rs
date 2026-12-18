use crate::{
    BAD_WAV, ENGINE, MISSING, MODEL, OVERLOAD, Queue, READY, RELOAD, RESET, RESYNC, STOP,
    input_budget, stream_elapsed, stream_time,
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
const CHECK_INTERVAL: Duration = Duration::from_millis(40);

#[derive(Clone, Copy, PartialEq)]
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
        self.delay = if failure == OVERLOAD {
            // A single late batch should restart immediately. Limit repeated
            // runs of the model when the machine cannot keep up.
            if self.failure == Some(OVERLOAD) {
                (self.delay * 2).clamp(Duration::from_millis(250), Duration::from_secs(2))
            } else {
                Duration::ZERO
            }
        } else if self.failure == Some(failure) {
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
                q.transition(failure, if failure == OVERLOAD { RESYNC } else { RELOAD });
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
                thread::park_timeout(Duration::from_millis(20));
                continue;
            }
        }
        q.input.clear();
        q.output.clear();
        let files = Sources::snapshot([&file, &enroll, &chunk]);
        match files.open(previous.take()) {
            Ok(engine) => {
                if let Some(engine) = stream(q, factor, &files, engine, &mut retry) {
                    previous = Some(Loaded {
                        stamps: files.before,
                        engine,
                    });
                    if q.state.load(Acquire) == RESET {
                        retry = Retry::default();
                        continue;
                    }
                }
            }
            Err(error) => {
                q.transition(RESET, error);
            }
        }
        let state = q.state.load(Acquire);
        if matches!(state, MISSING | BAD_WAV | MODEL | ENGINE | OVERLOAD) {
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

// Never skip the initial padding, the tail of speech or even a very quiet
// nonzero sample. Freeze the recurrent state only once both sides are silent.
#[derive(Default)]
struct Silence {
    samples: usize,
}

impl Silence {
    fn skip(&mut self, mono: &[f32], previous: &[f32]) -> bool {
        if mono.iter().any(|&x| x != 0.0) {
            self.samples = 0;
            return false;
        }
        let settled = self.samples >= wav::RATE as usize;
        self.samples = self.samples.saturating_add(mono.len());
        settled && previous.len() == mono.len() && previous.iter().all(|&x| x == 0.0)
    }
}

// Sleep until the missing frames are expected, without needing a wakeup
// syscall in the callback. Keep checking the files even if input stops.
fn input_wait(missing: usize, factor: usize, since_check: Duration) -> Duration {
    let micros = missing as u64 * 1_000_000 / (u64::from(wav::RATE) * factor as u64);
    Duration::from_micros(micros)
        .clamp(Duration::from_millis(2), Duration::from_millis(20))
        .min(CHECK_INTERVAL.saturating_sub(since_check))
}

fn within_budget(q: &Queue, elapsed: Duration, limit: Duration) -> bool {
    if elapsed > limit {
        q.transition(READY, OVERLOAD);
        return false;
    }
    q.state.load(Acquire) == READY
}

// A valid but late inference can reuse the verified model weights only
// after re-enrollment. An actual inference error still drops the handle.
fn stream(
    q: &Queue,
    factor: usize,
    files: &Sources<'_>,
    mut engine: separation::Registered,
    retry: &mut Retry,
) -> Option<separation::Registered> {
    let mut input = InputBlock::new(factor);
    let mut output = Vec::with_capacity(BLOCK * 2);
    let mut host = Vec::with_capacity(BLOCK * 2 * factor);
    let mut prev = 0.0;
    let mut first = true;
    let mut silence = Silence::default();
    let mut processed = 0;
    if files.revoke_if_changed(q, RESET) || !q.transition(RESET, READY) {
        return None;
    }
    let _ready = ReadyGuard(q);
    // Read after publishing READY. A concurrent setting change revokes
    // READY before the callback consumes any old result.
    let hops = q.hops.load(Acquire);
    let batch = hops * crate::HOP;
    let budget = Duration::from_millis((input_budget(hops) / 16) as u64);
    let mut observed = stream_time();
    let mut checked = observed;
    loop {
        let now = stream_time();
        if !within_budget(q, stream_elapsed(now, observed), WORKER_TIMEOUT) {
            break;
        }
        observed = now;
        if stream_elapsed(now, checked) >= CHECK_INTERVAL {
            if files.revoke_if_changed(q, READY) {
                return None;
            }
            checked = now;
        }
        let n = if first { crate::HOP } else { batch };
        let queued = q.input.queued();
        let missing = (n * factor).saturating_sub(queued);
        if missing > 0 {
            // An empty queue has no partial batch to finish.
            let wait_for = if queued == 0 { batch * factor } else { missing };
            thread::park_timeout(input_wait(wait_for, factor, stream_elapsed(now, checked)));
            continue;
        }
        let mono = input.read(&q.input, n)?;
        // A file check or scheduling pause may already have used the budget.
        if !within_budget(q, stream_elapsed(stream_time(), observed), budget) {
            break;
        }
        if !silence.skip(mono, &output) {
            output.clear();
            if engine.run(mono, &mut output).is_err() || (first && !output.is_empty()) {
                return None;
            }
        }
        first = false;
        // Discard a late result before publishing it or updating the heartbeat.
        if files.revoke_if_changed(q, READY) {
            return None;
        }
        checked = stream_time();
        if !within_budget(q, stream_elapsed(checked, observed), budget) {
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
            q.transition(READY, OVERLOAD);
            break;
        }
        q.heartbeat.fetch_add(1, Release);
        if retry.failure.is_some() {
            processed += output.len();
            if processed >= 2 * wav::RATE as usize {
                *retry = Retry::default();
            }
        }
    }
    // Never flush a live stream. Re-enrollment also discards its tail.
    matches!(q.state.load(Acquire), RESET | OVERLOAD).then_some(engine)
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
    for ms in [0, 250, 500, 1000, 2000, 2000] {
        assert_eq!(retry.next_delay(OVERLOAD), Duration::from_millis(ms));
    }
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
fn deadline_revokes_ready_without_overriding_a_reset_or_shutdown() {
    let q = Queue::new();
    let limit = Duration::from_millis(216);
    q.state.store(READY, Release);
    assert!(within_budget(&q, limit, limit));
    assert!(!within_budget(&q, limit + Duration::from_nanos(1), limit));
    assert_eq!(q.state.load(Acquire), OVERLOAD);
    for state in [RESET, STOP, RELOAD, OVERLOAD, RESYNC] {
        q.state.store(state, Release);
        assert!(!within_budget(&q, Duration::ZERO, limit));
        assert!(!within_budget(&q, Duration::MAX, limit));
        assert_eq!(q.state.load(Acquire), state);
    }
}

#[test]
fn only_sustained_exact_silence_with_a_full_silent_output_skips_inference() {
    let mut silence = Silence::default();
    let zero = [0.0; 1600];
    for _ in 0..10 {
        assert!(!silence.skip(&zero, &zero));
    }
    assert!(!silence.skip(&zero, &zero[1..]));
    let mut quiet = zero;
    quiet[1599] = f32::MIN_POSITIVE;
    assert!(!silence.skip(&zero, &quiet));
    assert!(silence.skip(&zero, &zero));
    assert!(silence.skip(&zero, &zero));
    assert!(!silence.skip(&quiet, &zero));
    assert!(!silence.skip(&zero, &zero));
}

#[test]
fn input_wait_is_bounded_by_the_next_file_check() {
    for factor in [1, 3] {
        let wait = |n, ms| input_wait(n * factor, factor, Duration::from_millis(ms));
        assert_eq!(wait(1, 0), Duration::from_millis(2));
        assert_eq!(wait(160, 0), Duration::from_millis(10));
        assert_eq!(wait(BLOCK, 0), Duration::from_millis(20));
        assert_eq!(wait(BLOCK, 39), Duration::from_millis(1));
    }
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
