use crate::{BAD_WAV, CHANGED, ENGINE, MISSING, MODEL, Queue, READY, RESET, STOP};
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering::{AcqRel, Acquire, Release},
    thread,
    time::{Duration, Instant},
};
use voice_check::{separation, wav};

const BLOCK: usize = crate::MAX_HOPS * crate::HOP;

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

pub fn run(q: &Queue, factor: usize, dir: Option<PathBuf>, file: Option<PathBuf>) {
    while q.state.load(Acquire) != STOP {
        if q.state.load(Acquire) != RESET {
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        q.input.clear();
        q.output.clear();
        let result = stream(q, factor, dir.as_deref(), file.as_deref());
        if let Err((expected, error)) = result {
            let _ = q.state.compare_exchange(expected, error, AcqRel, Acquire);
        }
    }
}

fn stream(
    q: &Queue,
    factor: usize,
    dir: Option<&Path>,
    file: Option<&Path>,
) -> Result<(), (u8, u8)> {
    let file = file.ok_or((RESET, MISSING))?;
    let dir = dir.ok_or((RESET, MODEL))?;
    let enroll = dir.join("enroll.onnx");
    let chunk = dir.join("chunk_int8.onnx");
    let stamps = || [stamp(file), stamp(&enroll), stamp(&chunk)];
    let before = stamps();
    if before[0].is_none() {
        return Err((RESET, MISSING));
    }
    if before.iter().any(Option::is_none) {
        return Err((RESET, MODEL));
    }
    let reference = wav::prepare_reference(file, None).map_err(|_| (RESET, BAD_WAV))?;
    let mut engine = separation::create(&enroll, &chunk, &reference).map_err(|_| (RESET, MODEL))?;
    drop(reference);
    let mut input = vec![0.0; BLOCK * factor];
    let mut mono = vec![0.0; BLOCK];
    let mut output = Vec::with_capacity(BLOCK * 2);
    let mut host = Vec::with_capacity(BLOCK * 2 * factor);
    let taps = wav::lowpass_48k();
    let mut history = [0.0; 145];
    let mut prev = 0.0;
    let mut first = true;
    if stamps() != before {
        return Err((RESET, CHANGED));
    }
    if q.state
        .compare_exchange(RESET, READY, AcqRel, Acquire)
        .is_err()
    {
        return Ok(());
    }
    // Read after publishing READY. A concurrent setting change revokes
    // READY before the callback consumes any old result.
    let batch = q.hops.load(Acquire) * crate::HOP;
    let mut observed = Instant::now();
    let mut checked = observed;
    while q.state.load(Acquire) == READY {
        let now = Instant::now();
        if now.duration_since(observed) > Duration::from_millis(350) {
            return Err((READY, ENGINE));
        }
        observed = now;
        if now.duration_since(checked) >= Duration::from_millis(40) {
            if stamps() != before {
                return Err((READY, CHANGED));
            }
            checked = now;
        }
        let n = if first { crate::HOP } else { batch };
        if !q.input.pop(&mut input[..n * factor]) {
            thread::sleep(Duration::from_millis(2));
            continue;
        }
        if factor == 1 {
            mono[..n].copy_from_slice(&input[..n]);
        } else {
            for (x, frame) in mono[..n].iter_mut().zip(input.as_chunks::<3>().0) {
                history.copy_within(3.., 0);
                history[142..].copy_from_slice(frame);
                *x = history
                    .iter()
                    .zip(taps.iter())
                    .map(|(&s, h)| f64::from(s) * h)
                    .sum::<f64>() as f32;
            }
        }
        output.clear();
        engine
            .run(&mono[..n], &mut output)
            .map_err(|_| (READY, ENGINE))?;
        if first && !output.is_empty() {
            return Err((READY, ENGINE));
        }
        first = false;
        if stamps() != before {
            return Err((READY, CHANGED));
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
            return Err((READY, ENGINE));
        }
        q.heartbeat.fetch_add(1, Release);
    }
    // Never flush a live stream. Dropping the handle discards its tail.
    Ok(())
}
