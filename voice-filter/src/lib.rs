//! Separate a registered speaker. Unavailable frames are silent unless the
//! user explicitly enables the raw microphone fallback.
mod ffi;
mod ring;
mod worker;
use ffi::{StreamTime, stream_elapsed, stream_time};
use ring::Ring;
use std::{
    sync::atomic::{
        AtomicU8, AtomicUsize,
        Ordering::{AcqRel, Acquire, Release},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use truce::prelude::*;
use truce_gui_types::layout::{GridLayout, dropdown, toggle, widgets};
use voice_check::{separation::HOP, wav};

const RESET: u8 = 0;
const READY: u8 = 1;
const MISSING: u8 = 2;
const BAD_WAV: u8 = 3;
const MODEL: u8 = 4;
const ENGINE: u8 = 5;
// The worker requests a reload on a file change or after a retry delay.
// Only the audio thread may acknowledge it by transitioning to RESET.
const RELOAD: u8 = 6;
const STOP: u8 = 7;
// Either endpoint may revoke READY. After the retry delay the worker asks
// the callback to hand back both queues, preserving the overload reason.
const OVERLOAD: u8 = 8;
const RESYNC: u8 = 9;

#[derive(ParamEnum)]
pub enum Status {
    #[name = "Not enrolled"]
    Missing,
    #[name = "Preparing"]
    Preparing,
    #[name = "Separating"]
    Active,
    #[name = "Muted: WAV"]
    Invalid,
    #[name = "Muted: model"]
    Model,
    #[name = "Muted: engine"]
    Error,
    #[name = "Muted: rate"]
    Rate,
    #[name = "Muted: audio"]
    Audio,
    #[name = "Raw: no WAV"]
    RawMissing,
    #[name = "Raw: preparing"]
    RawPreparing,
    #[name = "Raw: WAV"]
    RawInvalid,
    #[name = "Raw: model"]
    RawModel,
    #[name = "Raw: engine"]
    RawError,
    #[name = "Raw: rate"]
    RawRate,
    #[name = "Raw: audio"]
    RawAudio,
    #[name = "Muted: overload"]
    Overload,
    #[name = "Raw: overload"]
    RawOverload,
}

// The native model consumes 128 samples (8 ms) at a time.
const MIN_HOPS: usize = 10;
const MAX_HOPS: usize = 30;
const DEFAULT_HOPS: usize = 20;
const MAX_BLOCK_FRAMES: usize = 8192;
const CALLBACK_TIMEOUT: Duration = Duration::from_millis(220);
// Truce can render one host block in several synchronous calls. Bound
// grouping by the shortest worker poll and by the maximum block size.
const SUB_BLOCK_WINDOW: Duration = Duration::from_millis(2);
const RESERVE_HOPS: usize = 10;
const LOOKAHEAD_HOPS: usize = 3;

// Leave one batch for computation and 24 ms for VoxLock lookahead.
// A complete batch can therefore wait at most another 56 ms in the FIFO.
fn input_budget(hops: usize) -> usize {
    (hops + RESERVE_HOPS - LOOKAHEAD_HOPS) * HOP
}

#[derive(ParamEnum)]
pub enum Batch {
    #[name = "80 ms"]
    Ms80,
    #[name = "88 ms"]
    Ms88,
    #[name = "96 ms"]
    Ms96,
    #[name = "104 ms"]
    Ms104,
    #[name = "112 ms"]
    Ms112,
    #[name = "120 ms"]
    Ms120,
    #[name = "128 ms"]
    Ms128,
    #[name = "136 ms"]
    Ms136,
    #[name = "144 ms"]
    Ms144,
    #[name = "152 ms"]
    Ms152,
    #[name = "160 ms"]
    Ms160,
    #[name = "168 ms"]
    Ms168,
    #[name = "176 ms"]
    Ms176,
    #[name = "184 ms"]
    Ms184,
    #[name = "192 ms"]
    Ms192,
    #[name = "200 ms"]
    Ms200,
    #[name = "208 ms"]
    Ms208,
    #[name = "216 ms"]
    Ms216,
    #[name = "224 ms"]
    Ms224,
    #[name = "232 ms"]
    Ms232,
    #[name = "240 ms"]
    Ms240,
}

#[derive(Params)]
pub struct VoiceFilterParams {
    #[param(name = "Status", flags = "readonly", chunk = false)]
    pub status: EnumParam<Status>,
    #[param(name = "Batch", default = 10)]
    pub batch: EnumParam<Batch>,
    #[param(name = "Raw Fallback", default = false)]
    pub raw_fallback: BoolParam,
}

struct Queue {
    input: Ring,
    output: Ring,
    state: AtomicU8,
    heartbeat: AtomicUsize,
    hops: AtomicUsize,
}
impl Queue {
    fn new() -> Self {
        Self {
            input: Ring::new(),
            output: Ring::new(),
            state: AtomicU8::new(RESET),
            heartbeat: AtomicUsize::new(0),
            hops: AtomicUsize::new(DEFAULT_HOPS),
        }
    }

    // Neither side may undo a concurrent reset or shutdown.
    fn transition(&self, from: u8, to: u8) -> bool {
        self.state
            .compare_exchange(from, to, AcqRel, Acquire)
            .is_ok()
    }
}

struct Session {
    q: Arc<Queue>,
    worker: Option<JoinHandle<()>>,
    factor: usize,
    delay: usize,
    waiting: usize,
    last: Option<StreamTime>,
    last_frames: usize,
    input: Vec<f32>,
    output: Vec<f32>,
    channels: usize,
    beat: usize,
    last_progress: StreamTime,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.q.state.store(STOP, Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}
impl Session {
    fn new(factor: usize) -> Self {
        let delay = Self::delay_frames(factor, DEFAULT_HOPS);
        Self {
            q: Arc::new(Queue::new()),
            worker: None,
            factor,
            delay,
            waiting: delay,
            last: None,
            last_frames: 0,
            input: vec![0.0; MAX_BLOCK_FRAMES],
            output: vec![0.0; MAX_BLOCK_FRAMES],
            channels: 0,
            beat: 0,
            last_progress: stream_time(),
        }
    }
    // Budget one input batch, one batch for inference, and 80 ms for
    // model lookahead and scheduling. The host rate is 16 or 48 kHz.
    fn delay_frames(factor: usize, hops: usize) -> usize {
        (2 * hops + RESERVE_HOPS) * HOP * factor
    }
    fn set_batch(&mut self, index: u32) {
        let hops = (MIN_HOPS + index as usize).min(MAX_HOPS);
        if self.q.hops.load(Acquire) == hops {
            return;
        }
        self.delay = Self::delay_frames(self.factor, hops);
        self.q.hops.store(hops, Release);
        self.restart();
    }
    fn start(&mut self) {
        let factor = self.factor;
        let q = self.q.clone();
        self.worker = thread::Builder::new()
            .name("VoxLock".into())
            .spawn(move || {
                #[cfg(target_os = "macos")]
                ffi::prioritize_inference();
                let dir = ffi::models();
                let voice = std::env::home_dir()
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join("Music/Audio Hijack/my_voice.wav"));
                if std::panic::catch_unwind(|| worker::run(&q, factor, dir, voice)).is_err() {
                    q.state.store(STOP, Release);
                }
            })
            .ok();
        if self.worker.is_none() {
            self.q.state.store(STOP, Release);
        }
    }
    fn restart(&mut self) {
        self.last = None;
        self.waiting = self.delay;
        self.q.transition(READY, RESET);
    }

    fn overload(&mut self) -> Status {
        self.last = None;
        self.waiting = self.delay;
        self.q.transition(READY, OVERLOAD);
        Status::Overload
    }

    fn ensure_ready(&mut self) -> Result<(), Status> {
        let state = self.q.state.load(Acquire);
        if state == READY {
            return Ok(());
        }
        self.last = None;
        self.waiting = self.delay;
        Err(match state {
            RELOAD => {
                self.q.transition(RELOAD, RESET);
                Status::Preparing
            }
            RESET => Status::Preparing,
            MISSING => Status::Missing,
            BAD_WAV => Status::Invalid,
            MODEL => Status::Model,
            OVERLOAD => Status::Overload,
            RESYNC => {
                self.q.transition(RESYNC, RESET);
                Status::Overload
            }
            _ => Status::Error,
        })
    }

    fn process(&mut self, b: &mut AudioBuffer, raw: bool) -> Status {
        self.process_at(b, raw, stream_time())
    }

    fn process_at(&mut self, b: &mut AudioBuffer, raw: bool, now: StreamTime) -> Status {
        let samples = match self.separate(b, now) {
            Ok(samples) => samples,
            Err(reason) => return write_output(b, Err(reason), raw),
        };
        let status = write_output(b, Ok(samples), raw);
        // A file change or engine failure may race the copy to the host.
        if let Err(reason) = self.ensure_ready() {
            return write_output(b, Err(reason), raw);
        }
        status
    }

    fn callback_timed_out(&self, now: StreamTime) -> bool {
        self.last.is_some_and(|last| {
            let elapsed = stream_elapsed(now, last);
            if elapsed <= CALLBACK_TIMEOUT {
                return false;
            }
            // At 16 kHz a single 4096-frame block already takes 256 ms.
            // Allow scheduling jitter without loosening the normal timeout.
            let block = Duration::from_micros(
                self.last_frames as u64 * 1_000_000 / (u64::from(wav::RATE) * self.factor as u64),
            );
            elapsed > block + Duration::from_millis(20)
        })
    }

    fn copy_mono(&mut self, b: &AudioBuffer) -> bool {
        let n = b.num_samples();
        let channels = b.num_input_channels();
        if n > self.input.len()
            || !matches!(channels, 1 | 2)
            || b.num_output_channels() == 0
            || (0..channels).any(|c| b.input(c).len() != n)
        {
            return false;
        }
        let mono = &mut self.input[..n];
        if channels == 1 {
            mono.copy_from_slice(b.input(0));
        } else {
            for ((x, left), right) in mono.iter_mut().zip(b.input(0)).zip(b.input(1)) {
                *x = 0.5 * *left + 0.5 * *right;
            }
        }
        mono.iter().all(|v| v.is_finite())
    }

    // Only a suffix may be ready when the startup delay ends mid-block.
    fn separate(&mut self, b: &AudioBuffer, now: StreamTime) -> Result<&[f32], Status> {
        let n = b.num_samples();
        let channels = b.num_input_channels();
        self.ensure_ready()?;
        let beat = self.q.heartbeat.load(Acquire);
        if self.last.is_none() || beat != self.beat {
            self.last_progress = now;
            self.beat = beat;
        }
        if self.callback_timed_out(now)
            || (self.last.is_some() && channels != self.channels)
            || !self.copy_mono(b)
        {
            self.restart();
            return Err(Status::Audio);
        }
        // Anchor the window to the first slice so successive calls cannot
        // extend it. Count the whole block when checking the next gap.
        if self
            .last
            .is_none_or(|start| stream_elapsed(now, start) >= SUB_BLOCK_WINDOW)
            || self.last_frames + n > MAX_BLOCK_FRAMES
        {
            self.last = Some(now);
            self.last_frames = 0;
        }
        // A partial batch completed within this block has had no chance
        // to drain yet. A batch already queued before the block gets no grace.
        let hops = self.q.hops.load(Acquire);
        let queued = self.q.input.queued();
        let overdue = queued > input_budget(hops) * self.factor
            && queued.saturating_sub(self.last_frames) >= hops * HOP * self.factor;
        if overdue
            || stream_elapsed(now, self.last_progress)
                > Duration::from_millis((self.delay / self.factor / 16) as u64)
            || !self.q.input.push(&self.input[..n])
        {
            return Err(self.overload());
        }
        self.channels = channels;
        self.last_frames += n;
        let skip = self.waiting.min(n);
        self.waiting -= skip;
        if skip == n {
            return Err(Status::Preparing);
        }
        if !self.q.output.pop(&mut self.output[skip..n]) {
            return Err(self.overload());
        }
        self.ensure_ready()?;
        Ok(&self.output[skip..n])
    }
}

fn write_output(b: &mut AudioBuffer, separated: Result<&[f32], Status>, raw: bool) -> Status {
    let (processed, status) = match separated {
        Ok(samples) => (samples, Status::Active),
        Err(reason) => (&[][..], reason),
    };
    let skip = b.num_samples() - processed.len();
    let pass = raw && skip != 0;
    let channels = b.num_input_channels();
    // Truce snapshots aliased inputs (supports_in_place defaults to false).
    // Always use the current, unmixed channels, never queued audio.
    if pass
        && (!matches!(channels, 1 | 2)
            || !(0..channels).all(|c| {
                let input = b.input(c);
                input.len() >= skip && input[..skip].iter().all(|x| x.is_finite())
            }))
    {
        for c in 0..b.num_output_channels() {
            b.output(c).fill(0.0);
        }
        return Status::Audio;
    }
    for c in 0..b.num_output_channels() {
        if pass && c < 2 {
            let (input, output) = b.io_pair(c.min(channels - 1), c);
            output[..skip].copy_from_slice(&input[..skip]);
        } else {
            b.output(c)[..skip].fill(0.0);
        }
        b.output(c)[skip..].copy_from_slice(processed);
    }
    if !pass {
        return status;
    }
    match status {
        Status::Preparing | Status::Active => Status::RawPreparing,
        Status::Missing => Status::RawMissing,
        Status::Invalid => Status::RawInvalid,
        Status::Model => Status::RawModel,
        Status::Error => Status::RawError,
        Status::Rate => Status::RawRate,
        Status::Audio => Status::RawAudio,
        Status::Overload => Status::RawOverload,
        other => other,
    }
}

#[derive(Default)]
pub struct VoiceFilter {
    session: Option<Session>,
}
impl PluginLogic for VoiceFilter {
    type Params = VoiceFilterParams;
    type DspState = Self;
    fn reset(state: &mut Self, params: &Self::Params, config: &AudioConfig) {
        state.session = None;
        let factor = match config.sample_rate {
            48000.0 => 3,
            16000.0 => 1,
            _ => {
                return;
            }
        };
        let mut session = Session::new(factor);
        session.set_batch(params.batch.index());
        session.start();
        state.session = Some(session);
    }
    fn latency(state: &Self) -> u32 {
        state.session.as_ref().map_or(0, |s| {
            (s.delay + if s.factor == 3 { wav::LOWPASS_DELAY } else { 0 }) as u32
        })
    }
    fn process(
        state: &mut Self,
        params: &Self::Params,
        b: &mut AudioBuffer,
        _: &EventList,
        _: &mut ProcessContext,
    ) -> ProcessStatus {
        let raw = params.raw_fallback.value();
        let status = match state.session.as_mut() {
            Some(s) => {
                s.set_batch(params.batch.index());
                s.process(b, raw)
            }
            None => write_output(b, Err(Status::Rate), raw),
        };
        params.status.set_value(status);
        ProcessStatus::Normal
    }
    fn editor(params: Arc<VoiceFilterParams>) -> Box<dyn Editor> {
        truce_gui::default_editor(
            params,
            GridLayout::build(vec![widgets(vec![
                dropdown(VoiceFilterParamsParamId::Batch, "Batch"),
                toggle(VoiceFilterParamsParamId::RawFallback, "Raw Fallback"),
                dropdown(VoiceFilterParamsParamId::Status, "Status"),
            ])]),
        )
    }
}
truce::plugin! {logic:VoiceFilter,params:VoiceFilterParams,}
truce::enable_rt_paranoid!();

#[cfg(test)]
mod tests;
