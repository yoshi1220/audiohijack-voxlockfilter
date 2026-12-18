use super::*;
use std::time::Instant;

fn render(s: &mut Session, x: &[f32]) -> (Status, Vec<f32>) {
    render_at(s, x, false, stream_time())
}

fn render_at(s: &mut Session, x: &[f32], raw: bool, now: StreamTime) -> (Status, Vec<f32>) {
    let mut left = vec![9.0; x.len()];
    let mut right = left.clone();
    let status = s.process_at(
        &mut AudioBuffer::from_slices_checked(&[x, x], &mut [&mut left, &mut right], x.len()),
        raw,
        now,
    );
    assert!(left == right);
    (status, left)
}

const STEREO: [[f32; 4]; 2] = [[0.2, -0.3, 0.0, 0.7], [-0.8, 0.5, 0.1, 0.0]];
const SILENT: [[f32; 4]; 2] = [[0.0; 4]; 2];

fn plugin_block(
    state: &mut VoiceFilter,
    params: &VoiceFilterParams,
    inputs: &[[f32; 4]],
) -> [[f32; 4]; 2] {
    let channels = inputs.iter().map(|ch| &ch[..]).collect::<Vec<_>>();
    let mut left = [9.0; 4];
    let mut right = [9.0; 4];
    let mut outputs = [&mut left[..], &mut right[..]];
    let mut block = AudioBuffer::from_slices_checked(&channels, &mut outputs, 4);
    let mut events = EventList::default();
    let transport = TransportInfo::default();
    let rate = if state.session.is_some() {
        48000.0
    } else {
        44100.0
    };
    let mut context = ProcessContext::new(&transport, rate, 4, &mut events);
    let mut process = || {
        VoiceFilter::process(
            state,
            params,
            &mut block,
            &EventList::default(),
            &mut context,
        )
    };
    #[cfg(feature = "rt-paranoid")]
    assert_eq!(truce::rt::audit(&mut process).1, 0);
    #[cfg(not(feature = "rt-paranoid"))]
    process();
    [left, right]
}

#[test]
fn raw_fallback_is_opt_in_and_uses_current_channels_even_on_failure() {
    let params = VoiceFilterParams::default();
    assert!(!params.raw_fallback.value());
    assert!(!VoiceFilter::supports_in_place());
    let mut state = VoiceFilter {
        session: Some(Session::new(3)),
    };
    let q = state.session.as_ref().unwrap().q.clone();
    assert!(q.output.push(&[0.9; 256]));
    for code in [
        RESET, MISSING, BAD_WAV, MODEL, ENGINE, STOP, RELOAD, OVERLOAD, RESYNC,
    ] {
        q.state.store(code, Release);
        assert_eq!(plugin_block(&mut state, &params, &STEREO), SILENT);
        q.state.store(code, Release);
        params.raw_fallback.set_value(true);
        assert_eq!(plugin_block(&mut state, &params, &STEREO), STEREO);
        assert!(matches!(
            (code, params.status.value()),
            (RESET | RELOAD, Status::RawPreparing)
                | (MISSING, Status::RawMissing)
                | (OVERLOAD | RESYNC, Status::RawOverload)
                | (BAD_WAV, Status::RawInvalid)
                | (MODEL, Status::RawModel)
                | (ENGINE | STOP, Status::RawError)
        ));
        params.raw_fallback.set_value(false);
        assert_eq!(plugin_block(&mut state, &params, &STEREO), SILENT);
        assert!(!q.input.pop(&mut [0.0]));
    }
}

#[test]
fn mono_input_and_output_use_one_sample_per_frame() {
    let mut s = Session::new(3);
    let mut output = [9.0; 4];
    let mut outputs = [&mut output[..]];
    let mut block = AudioBuffer::from_slices_checked(&[&STEREO[0]], &mut outputs, 4);
    s.process(&mut block, true);
    assert_eq!(block.output(0), STEREO[0]);
    s.q.state.store(READY, Release);
    s.waiting = 0;
    assert!(s.q.output.push(&[0.6; 4]));
    assert!(matches!(s.process(&mut block, true), Status::Active));
    assert_eq!(block.output(0), [0.6; 4]);
    let mut queued = [0.0; 4];
    assert!(s.q.input.pop(&mut queued));
    assert_eq!(queued, STEREO[0]);
    assert!(!s.q.input.pop(&mut [0.0]));
}

#[test]
fn raw_fallback_covers_only_unavailable_frames_and_keeps_inference_running() {
    let params = VoiceFilterParams::default();
    params.raw_fallback.set_value(true);
    let mut s = Session::new(3);
    s.waiting = 6;
    let q = s.q.clone();
    q.state.store(READY, Release);
    assert!(q.output.push(&[0.6; 6]));
    let mut state = VoiceFilter { session: Some(s) };
    assert_eq!(plugin_block(&mut state, &params, &STEREO), STEREO);
    assert_eq!(
        plugin_block(&mut state, &params, &STEREO),
        [[0.2, -0.3, 0.6, 0.6], [-0.8, 0.5, 0.6, 0.6]]
    );
    assert_eq!(plugin_block(&mut state, &params, &STEREO), [[0.6; 4]; 2]);
    assert!(matches!(params.status.value(), Status::Active));
    let mut queued = [0.; 12];
    assert!(q.input.pop(&mut queued));
    for (i, sample) in queued.iter().enumerate() {
        assert_eq!(*sample, (STEREO[0][i % 4] + STEREO[1][i % 4]) * 0.5);
    }
    assert!(!q.input.pop(&mut [0.0]));
    // Underflow, then reinitialization. Never repeat the previous result.
    assert_eq!(plugin_block(&mut state, &params, &STEREO), STEREO);
    assert!(matches!(params.status.value(), Status::RawOverload));
    assert_eq!(q.state.load(Acquire), OVERLOAD);
    assert_eq!(
        plugin_block(&mut state, &params, &STEREO[..1]),
        [STEREO[0]; 2]
    );
    q.state.store(READY, Release);
    params.batch.set_index(0);
    assert_eq!(plugin_block(&mut state, &params, &STEREO), STEREO);
    assert_eq!(q.state.load(Acquire), RESET);
    assert!(matches!(params.status.value(), Status::RawPreparing));
}

#[test]
fn raw_fallback_handles_unsupported_rates_but_rejects_invalid_audio() {
    let params = VoiceFilterParams::default();
    let mut state = VoiceFilter::default();
    VoiceFilter::reset(&mut state, &params, &AudioConfig::new(44100.0, 4));
    assert_eq!(plugin_block(&mut state, &params, &STEREO), SILENT);
    assert!(matches!(params.status.value(), Status::Rate));
    params.raw_fallback.set_value(true);
    assert_eq!(plugin_block(&mut state, &params, &STEREO), STEREO);
    assert!(matches!(params.status.value(), Status::RawRate));
    assert_eq!(plugin_block(&mut state, &params, &[]), SILENT);
    for sample in [f32::INFINITY, f32::NAN] {
        let mut invalid = STEREO;
        invalid[1][3] = sample;
        assert_eq!(plugin_block(&mut state, &params, &invalid), SILENT);
        assert!(matches!(params.status.value(), Status::Audio));
    }
}

#[test]
fn mute_blocks_pre_enrollment_and_stale_output() {
    let mut s = Session::new(3);
    for code in [RESET, MISSING, BAD_WAV, MODEL, ENGINE, RELOAD, STOP] {
        s.q.state.store(code, Release);
        assert!(s.q.output.push(&[0.9; 256]));
        assert!(render(&mut s, &[0.5; 256]).1.iter().all(|&x| x == 0.0));
        assert!(!s.q.input.pop(&mut [0.0]));
    }
}

#[test]
fn stalled_worker_and_full_input_discard_queued_audio() {
    for index in [0, 10, 20] {
        for (stall, raw) in [(true, false), (false, false), (true, true), (false, true)] {
            let mut s = Session::new(3);
            s.set_batch(index);
            s.q.state.store(READY, Release);
            s.waiting = 0;
            s.channels = 2;
            assert!(s.q.output.push(&[0.9; 256]));
            if stall {
                s.last_progress = stream_time() - Duration::from_secs(1);
            } else {
                while s.q.input.push(&[0.1; 256]) {}
            }
            s.last = Some(stream_time());
            let params = VoiceFilterParams::default();
            params.batch.set_index(index);
            params.raw_fallback.set_value(raw);
            let q = s.q.clone();
            let mut state = VoiceFilter { session: Some(s) };
            let expected = if raw { STEREO } else { SILENT };
            assert_eq!(plugin_block(&mut state, &params, &STEREO), expected);
            assert!(matches!(
                (raw, params.status.value()),
                (true, Status::RawOverload) | (false, Status::Overload)
            ));
            assert_eq!(q.state.load(Acquire), OVERLOAD);
            assert_eq!(plugin_block(&mut state, &params, &STEREO), expected);
        }
    }
}

#[test]
fn split_host_block_keeps_ready_output_until_a_full_batch_is_overdue() {
    for parts in [&[4_096][..], &[3_840, 256], &[3_584, 256, 256], &[256; 16]] {
        for raw in [false, true] {
            let mut s = Session::new(3);
            s.q.state.store(READY, Release);
            s.waiting = 0;
            // After 13 x 4096 frames, the worker has taken one hop and six
            // 160 ms batches. The remaining input cannot fill a batch yet.
            assert!(s.q.input.push(&[0.0; 6_784]));
            assert!(s.q.output.push(&[0.25; 11_264]));
            let start = stream_time();
            for (i, &n) in parts.iter().enumerate() {
                let now = start + Duration::from_micros(100 * i as u64);
                let (status, out) = render_at(&mut s, &vec![0.5; n], raw, now);
                assert!(matches!(status, Status::Active));
                assert!(out.iter().all(|v| *v == 0.25));
            }
            assert_eq!(s.q.state.load(Acquire), READY);
            assert_eq!(s.q.input.queued(), 10_880);
            assert_eq!(s.q.output.queued(), 7_168);

            // With no worker progress, the next paced block must revoke both queues.
            let next = start + Duration::from_micros(85_333);
            let (_, out) = render_at(&mut s, &[0.5; 256], raw, next);
            assert_eq!(out, [if raw { 0.5 } else { 0.0 }; 256]);
            assert_eq!(s.q.state.load(Acquire), OVERLOAD);
        }
    }
}

#[test]
fn consecutive_slices_cannot_extend_the_time_or_frame_limit() {
    for (second, elapsed_us) in [(256, 2_000), (4_096, 1_500)] {
        let mut s = Session::new(3);
        s.q.state.store(READY, Release);
        assert!(s.q.input.push(&[0.0; 6_784]));
        let start = stream_time();
        for (n, us) in [(4_096, 0), (second, 1_000)] {
            let now = start + Duration::from_micros(us);
            let (status, _) = render_at(&mut s, &vec![0.5; n], false, now);
            assert!(matches!(status, Status::Preparing));
        }
        let now = start + Duration::from_micros(elapsed_us);
        let (status, _) = render_at(&mut s, &[0.5], false, now);
        assert!(matches!(status, Status::Overload));
    }
}

#[test]
fn split_16khz_block_uses_the_whole_duration_for_gap_detection() {
    let mut s = Session::new(1);
    s.q.state.store(READY, Release);
    let start = stream_time();
    for frames in [3_840, 256] {
        let (status, _) = render_at(&mut s, &vec![0.1; frames], false, start);
        assert!(matches!(status, Status::Preparing));
    }
    assert!(!s.callback_timed_out(start + Duration::from_millis(256)));
    assert!(s.callback_timed_out(start + Duration::from_millis(300)));
}

#[test]
fn backlog_limit_revokes_both_queues_even_while_inference_is_progressing() {
    for factor in [1, 3] {
        for index in 0..=20 {
            for raw in [false, true] {
                let mut s = Session::new(factor);
                let params = VoiceFilterParams::default();
                params.batch.set_index(index);
                params.raw_fallback.set_value(raw);
                s.set_batch(index);
                let q = s.q.clone();
                q.state.store(READY, Release);
                let frames = (80 + index as usize * 8 + 56) * 16 * factor;
                assert!(q.input.push(&vec![0.3; frames]));
                assert!(q.output.push(&[0.9; 8]));
                s.waiting = 0;
                let mut state = VoiceFilter { session: Some(s) };
                assert_eq!(plugin_block(&mut state, &params, &STEREO), [[0.9; 4]; 2]);
                assert_eq!(q.input.queued(), frames + 4);
                q.heartbeat.fetch_add(1, Release);
                let expected = if raw { STEREO } else { SILENT };
                for _ in 0..2 {
                    assert_eq!(plugin_block(&mut state, &params, &STEREO), expected);
                    assert_eq!(q.state.load(Acquire), OVERLOAD);
                    assert_eq!(q.input.queued(), frames + 4);
                    assert_eq!(q.output.queued(), 4);
                }
                let s = state.session.as_ref().unwrap();
                assert_eq!(s.waiting, s.delay);
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn unreadable_reference_mutes_both_channels() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let voice = dir.path().join("voice.wav");
    voice_check::wav::save_new(&voice, &vec![0.2; 48000]).unwrap();
    // The worker checks for both files before opening the reference.
    for model in ["enroll.onnx", "chunk_int8.onnx"] {
        fs::write(dir.path().join(model), []).unwrap();
    }
    fs::set_permissions(&voice, fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(
        fs::File::open(&voice).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let mut s = Session::new(3);
    let q = s.q.clone();
    let models = dir.path().to_owned();
    s.worker = Some(thread::spawn(move || {
        worker::run(&q, 3, Some(models), Some(voice))
    }));
    await_state(&s, BAD_WAV);
    let (status, out) = render(&mut s, &[0.5; 256]);
    assert!(matches!(status, Status::Invalid));
    assert_eq!(out, [0.0; 256]);
    assert!(!s.q.input.pop(&mut [0.0]));
}

#[test]
fn long_blocks_use_the_previous_frame_count_to_detect_gaps() {
    for (factor, frames, elapsed_ms, uninterrupted) in [
        (1, 4096, 256, true),
        (1, 4096, 500, false),
        (1, 256, 250, false),
        (3, 256, 230, false),
        (3, 4096, 86, true),
    ] {
        let mut s = Session::new(factor);
        s.q.state.store(READY, Release);
        render(&mut s, &vec![0.1; frames]);
        assert!(s.q.input.pop(&mut vec![0.; frames]));
        s.last = Some(stream_time() - Duration::from_millis(elapsed_ms));
        s.waiting = 0;
        assert!(s.q.output.push(&[0.4; 256]));
        s.q.heartbeat.fetch_add(1, Release);
        let (_, out) = render(&mut s, &[0.2; 256]);
        let expected = if uninterrupted { 0.4 } else { 0.0 };
        assert!(out.iter().all(|&sample| sample == expected));
        assert_eq!(
            s.q.state.load(Acquire),
            if uninterrupted { READY } else { RESET }
        );
    }
}

#[test]
fn discontinuous_clock_discards_queued_audio_even_with_a_fresh_heartbeat() {
    let mut s = Session::new(3);
    s.q.state.store(READY, Release);
    s.channels = 2;
    s.last = Some(stream_time() + Duration::from_secs(10));
    s.q.heartbeat.fetch_add(1, Release);
    s.waiting = 0;
    assert!(s.q.output.push(&[0.4; 256]));
    let (status, out) = render(&mut s, &[0.2; 256]);
    assert!(matches!(status, Status::Audio));
    assert!(out == [0.0; 256]);
    assert_eq!(s.q.state.load(Acquire), RESET);
    assert_eq!(s.waiting, s.delay);
}

#[test]
fn timing_and_faults() {
    let mut s = Session::new(3);
    s.q.state.store(READY, Release);
    assert!(s.q.output.push(&[0.1; 5]));
    for n in [8192, 8192, 2815] {
        assert!(render(&mut s, &vec![0.8; n]).1.iter().all(|&v| v == 0.0));
        assert!(s.q.input.pop(&mut vec![0.; n]));
    }
    assert_eq!(render(&mut s, &[0.8; 6]).1, [0., 0.1, 0.1, 0.1, 0.1, 0.1]);
    assert_eq!(render(&mut s, &[0.8; 2]).1, [0.; 2]);
    assert_eq!(s.q.state.load(Acquire), OVERLOAD);
    for sample in [f32::NAN, f32::INFINITY] {
        s.q.state.store(READY, Release);
        assert_eq!(render(&mut s, &[sample]).1, [0.]);
        assert_eq!(s.q.state.load(Acquire), RESET);
    }
    s.q.state.store(READY, Release);
    s.last = Some(stream_time() - Duration::from_secs(1));
    assert_eq!(render(&mut s, &[0.5]).1, [0.]);
    assert_eq!(s.q.state.load(Acquire), RESET);
}

#[cfg(all(feature = "au", feature = "rt-paranoid"))]
#[test]
fn rt_safe() {
    // Truce's generic smoke test assumes nonzero output at startup.
    let mut s = Session::new(3);
    let x = [0.75; 256];
    for state in [RESET, READY, READY] {
        if s.q.state.load(Acquire) == READY {
            s.waiting = 0;
            assert!(s.q.output.push(&[0.25; 256]));
        }
        s.q.state.store(state, Release);
        let mut out = [1.0; 256];
        let mut outputs = [out.as_mut_slice()];
        let inputs = [x.as_slice()];
        let mut buffer = AudioBuffer::from_slices_checked(&inputs, &mut outputs, 256);
        let (status, n) = truce::rt::audit(|| s.process(&mut buffer, false));
        assert_eq!(n, 0);
        assert_eq!(
            out,
            if matches!(status, Status::Active) {
                [0.25; 256]
            } else {
                [0.; 256]
            }
        );
    }
}

fn has_signal(samples: &[f32]) -> bool {
    samples.iter().any(|&v| v.abs() > 0.001)
}

#[test]
#[ignore = "verified models and test WAVs outside Git, run optimized"]
fn paced_stream() {
    use std::path::PathBuf;
    let dir = PathBuf::from(std::env::var_os("VOXLOCK_MODEL_DIR").unwrap());
    let voice = PathBuf::from(std::env::var_os("REFERENCE_WAV").unwrap());
    let samples =
        voice_check::wav::read_input(&PathBuf::from(std::env::var_os("MIX_WAV").unwrap())).unwrap();
    let mut s = Session::new(3);
    let index = std::env::var("BATCH_INDEX").map_or(10, |v| v.parse().unwrap());
    s.set_batch(index);
    let q = s.q.clone();
    s.worker = Some(thread::spawn(move || {
        #[cfg(target_os = "macos")]
        ffi::prioritize_inference();
        worker::run(&q, 3, Some(dir), Some(voice))
    }));
    await_state(&s, READY);
    if let Ok(value) = std::env::var("VOXLOCK_SOAK_SECONDS") {
        return soak(&mut s, &samples, value.parse().unwrap());
    }
    let mut input: Vec<f32> = samples.iter().flat_map(|v| [*v; 3]).collect();
    input.resize(input.len() + s.delay, 0.0);
    let mut result = Vec::with_capacity(input.len());
    let start = Instant::now();
    let mut pos = 0;
    for n in [256, 255, 257, 512, 128, 128].into_iter().cycle() {
        let end = input.len().min(pos + n);
        let (status, out) = render(&mut s, &input[pos..end]);
        if !matches!(status, Status::Active) {
            assert!(out.iter().all(|&v| v == 0.0));
        }
        assert!(
            matches!(status, Status::Preparing | Status::Active),
            "interrupted at {pos}, state {}, heartbeat {}",
            s.q.state.load(Acquire),
            s.q.heartbeat.load(Acquire)
        );
        result.extend(out);
        pos = end;
        if pos == input.len() {
            break;
        }
        thread::sleep(
            Duration::from_secs_f64(pos as f64 / 48000.0).saturating_sub(start.elapsed()),
        );
    }
    assert!(result[..s.delay].iter().all(|&v| v == 0.0));
    assert!(has_signal(&result));
    let score = |lag: usize| {
        result[lag..]
            .iter()
            .zip(&input)
            .step_by(8)
            .map(|(x, y)| f64::from(*x) * f64::from(*y))
            .sum::<f64>()
    };
    let peak = (s.delay - 120..s.delay + 240)
        .max_by(|&a, &b| score(a).total_cmp(&score(b)))
        .unwrap();
    println!("Estimated delay: {peak} frames");
    assert!(peak.abs_diff(s.delay + 72) <= 3);
}

// Status::Active also covers a worker that only publishes zeros. Check
// each replay of the test recording, even across host block boundaries.
#[derive(Default)]
struct SoakSignal {
    offset: usize,
    heard_in_loop: bool,
    heard_any: bool,
    silent_loops: usize,
}

impl SoakSignal {
    fn observe(&mut self, mut output: &[f32], loop_frames: usize) {
        assert!(self.offset < loop_frames);
        while !output.is_empty() {
            let n = output.len().min(loop_frames - self.offset);
            self.heard_in_loop |= has_signal(&output[..n]);
            self.heard_any |= self.heard_in_loop;
            self.offset += n;
            if self.offset == loop_frames {
                self.silent_loops += usize::from(!self.heard_in_loop);
                self.offset = 0;
                self.heard_in_loop = false;
            }
            output = &output[n..];
        }
    }

    fn passed(&self) -> bool {
        // A short run must still produce sound. A final partial replay
        // can legitimately end before the speaker begins.
        self.heard_any && self.silent_loops == 0
    }
}

#[test]
fn soak_rejects_silent_replays_without_requiring_sound_in_every_block() {
    let mut signal = SoakSignal::default();
    signal.observe(&[0., 0., 0.001], 5);
    assert!(!signal.passed());
    signal.observe(&[-0.1], 5);
    assert!(signal.passed());
    // Complete the first replay, then cross another boundary. The sound
    // in the third replay must not mask a completely silent second one.
    signal.observe(&[0.; 4], 5);
    assert!(signal.passed());
    signal.observe(&[0., 0., 0.1], 5);
    assert!(!signal.passed());
    assert_eq!(signal.silent_loops, 1);
}

// Reuse the input recording without storing a growing stream of results.
// Keep driving the callback through failures and report aggregate counts only.
fn soak(s: &mut Session, samples: &[f32], seconds: u32) {
    const BLOCK: usize = 256;
    const RATE: usize = 48_000;
    assert!(seconds > 0);
    let blocks = (seconds as usize * RATE).div_ceil(BLOCK);
    let mut left = [0.; BLOCK];
    let mut right = left;
    let mut started = false;
    let mut gap = 0;
    let mut longest = 0;
    let mut interruptions = 0;
    let mut overloads = 0;
    let mut missing = 0;
    let mut peak_queue = 0;
    let mut signal = SoakSignal::default();
    let latency = s.delay + wav::LOWPASS_DELAY;
    let loop_frames = samples.len() * 3;
    let start = Instant::now();
    for i in 0..blocks {
        let input: [f32; BLOCK] =
            std::array::from_fn(|j| samples[((i * BLOCK + j) / 3) % samples.len()]);
        let status = s.process(
            &mut AudioBuffer::from_slices_checked(
                &[&input, &input],
                &mut [&mut left, &mut right],
                BLOCK,
            ),
            false,
        );
        assert!(left == right && left.iter().all(|v| v.is_finite()));
        let skip = latency.saturating_sub(i * BLOCK).min(BLOCK);
        signal.observe(&left[skip..], loop_frames);
        peak_queue = peak_queue.max(s.q.input.queued());
        if matches!(status, Status::Active) {
            started = true;
            gap = 0;
        } else {
            assert!(left.iter().all(|&v| v == 0.0));
            if started {
                if gap == 0 {
                    interruptions += 1;
                    overloads += usize::from(matches!(status, Status::Overload));
                }
                gap += BLOCK;
                missing += BLOCK;
                longest = longest.max(gap);
            }
        }
        let frames = (i + 1) * BLOCK;
        if frames.is_multiple_of(RATE * 60) || i + 1 == blocks {
            println!(
                "{}s interruptions={interruptions} overloads={overloads} unavailable_ms={} longest_ms={} peak_input_frames={peak_queue} silent_loops={}",
                frames / RATE,
                missing / 48,
                longest / 48,
                signal.silent_loops
            );
        }
        thread::sleep(
            Duration::from_secs_f64(frames as f64 / RATE as f64).saturating_sub(start.elapsed()),
        );
    }
    assert!(
        started && interruptions == 0,
        "stream unavailable or interrupted"
    );
    assert!(signal.passed(), "no audible output or a silent replay");
}

fn await_state(s: &Session, expected: u8) {
    let start = Instant::now();
    while s.q.state.load(Acquire) != expected {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "state {}",
            s.q.state.load(Acquire)
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn unchanged_invalid_files_still_retry_after_the_delay() {
    let dir = tempfile::tempdir().unwrap();
    let models = dir.path().to_owned();
    let voice = models.join("absent.wav");
    let mut s = Session::new(3);
    let q = s.q.clone();
    s.worker = Some(thread::spawn(move || {
        worker::run(&q, 3, Some(models), Some(voice))
    }));
    await_state(&s, MISSING);
    assert_eq!(render(&mut s, &[0.5; 256]).1, [0.0; 256]);
    await_state(&s, RELOAD);
    assert_eq!(render(&mut s, &[0.5; 256]).1, [0.0; 256]);
    await_state(&s, MISSING);
    assert!(!s.q.input.pop(&mut [0.0]));
}

#[test]
#[ignore = "verified models in VOXLOCK_MODEL_DIR"]
fn gaps_and_overloads_start_fresh_streams_without_replaying_the_tail() {
    let models = std::path::PathBuf::from(std::env::var_os("VOXLOCK_MODEL_DIR").unwrap());
    let dir = tempfile::tempdir().unwrap();
    let voice = dir.path().join("voice.wav");
    voice_check::wav::save_new(&voice, &vec![0.2; 48000]).unwrap();
    let mut s = Session::new(3);
    let q = s.q.clone();
    s.worker = Some(thread::spawn(move || {
        worker::run(&q, 3, Some(models), Some(voice))
    }));
    let input: Vec<_> = (0..8192).map(|i| (i as f32 * 0.04).sin() * 0.3).collect();
    let mut first = None;
    for overload in [false, true, true, false] {
        await_state(&s, READY);
        assert_eq!(s.waiting, s.delay);
        assert!(!s.q.output.pop(&mut [0.0]));
        let beat = s.q.heartbeat.load(Acquire);
        // One hop, one batch and a partial batch left in the input queue.
        assert!(render(&mut s, &input).1.iter().all(|&v| v == 0.0));
        let start = Instant::now();
        while s.q.heartbeat.load(Acquire).wrapping_sub(beat) < 2 {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(2));
        }
        let mut block = [0.0; 256];
        assert!(s.q.output.pop(&mut block));
        assert!(block.iter().any(|&sample| sample != 0.0));
        assert!(first.get_or_insert(block) == &block);
        // Leave the rest queued. Simulate either a stalled worker or a
        // callback gap and wait for the actual worker to restart.
        if overload {
            s.beat = s.q.heartbeat.load(Acquire);
            s.last = Some(stream_time());
            s.last_progress = stream_time() - Duration::from_secs(1);
        } else {
            s.last = Some(stream_time() - Duration::from_secs(1));
        }
        let (status, out) = render(&mut s, &[0.1; 256]);
        assert!(out == [0.0; 256]);
        if overload {
            assert!(matches!(status, Status::Overload));
            await_state(&s, RESYNC);
            assert_eq!(render(&mut s, &[0.1; 256]).1, [0.; 256]);
        } else {
            assert!(matches!(status, Status::Audio));
        }
    }
    await_state(&s, READY);
    assert_eq!(s.q.input.queued(), 0);
    assert!(!s.q.output.pop(&mut [0.0]));
}

#[test]
#[ignore = "verified models in VOXLOCK_MODEL_DIR"]
fn failed_registration_and_replacement_stay_muted() {
    use voice_check::wav::save_new;
    let models = std::path::PathBuf::from(std::env::var_os("VOXLOCK_MODEL_DIR").unwrap());
    let dir = tempfile::tempdir().unwrap();
    let voice = dir.path().join("voice.wav");
    let target = voice.clone();
    let mut s = Session::new(3);
    let q = s.q.clone();
    s.worker = Some(thread::spawn(move || {
        worker::run(&q, 3, Some(models), Some(target))
    }));
    await_state(&s, MISSING);
    assert_eq!(render(&mut s, &[0.5; 256]).1, [0.0; 256]);
    save_new(&voice, &vec![0.2; 48000]).unwrap();
    await_state(&s, RELOAD);
    assert_eq!(render(&mut s, &[0.5; 256]).1, [0.0; 256]);
    await_state(&s, READY);
    assert!(s.q.output.push(&[0.9; 256]));
    s.waiting = 0;
    std::fs::write(&voice, b"corrupt").unwrap();
    await_state(&s, RELOAD);
    assert_eq!(render(&mut s, &[0.5; 256]).1, [0.0; 256]);
    await_state(&s, BAD_WAV);
    for (length, amplitude) in [(32000, 0.2), (48000, 0.0)] {
        std::fs::remove_file(&voice).unwrap();
        save_new(&voice, &vec![amplitude; length]).unwrap();
        await_state(&s, RELOAD);
        assert_eq!(render(&mut s, &[0.5; 256]).1, [0.0; 256]);
        await_state(&s, BAD_WAV);
        assert_eq!(render(&mut s, &[0.5; 256]).1, [0.0; 256]);
        assert!(!s.q.output.pop(&mut [0.0]));
    }
    // A repaired WAV must restart the stream without a manual reset.
    std::fs::remove_file(&voice).unwrap();
    save_new(&voice, &vec![0.2; 48000]).unwrap();
    await_state(&s, RELOAD);
    assert_eq!(render(&mut s, &[0.5; 256]).1, [0.0; 256]);
    await_state(&s, READY);
    assert_eq!(s.waiting, s.delay);
    assert!(!s.q.output.pop(&mut [0.0]));
}

#[test]
fn batch_selection_restarts_only_when_changed() {
    let params = VoiceFilterParams::default();
    assert_eq!(params.batch.index(), 10);
    let mut s = Session::new(3);
    s.q.state.store(READY, Release);
    s.waiting = 0;
    s.set_batch(params.batch.index());
    assert_eq!(s.waiting, 0);
    assert_eq!(s.q.state.load(Acquire), READY);
    for index in (0..=20).chain([u32::MAX]) {
        s.q.state.store(READY, Release);
        let before = s.q.hops.load(Acquire);
        s.set_batch(index);
        let hops = 10 + index.min(20) as usize;
        assert_eq!(s.q.hops.load(Acquire), hops);
        assert_eq!(s.delay, (2 * hops + 10) * 384);
        if hops != before {
            assert_eq!(s.q.state.load(Acquire), RESET);
            assert_eq!(s.waiting, s.delay);
            assert_eq!(render(&mut s, &[0.7; 256]).1, [0.; 256]);
        }
    }
}
