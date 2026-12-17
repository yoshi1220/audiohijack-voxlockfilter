//! A registered speaker or silence. The real-time path never forwards input.
mod ffi;
mod ring;
mod worker;
use ring::Ring;
use std::{
    sync::atomic::{
        AtomicU8, AtomicUsize,
        Ordering::{AcqRel, Acquire, Release},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use truce::prelude::*;
use truce_gui_types::layout::{GridLayout, dropdown, widgets};

const RESET: u8 = 0;
const READY: u8 = 1;
const MISSING: u8 = 2;
const BAD_WAV: u8 = 3;
const MODEL: u8 = 4;
const ENGINE: u8 = 5;
const CHANGED: u8 = 6;
const STOP: u8 = 7;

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
}

// The native model consumes 128 samples (8 ms) at a time.
const MIN_HOPS: usize = 10;
const MAX_HOPS: usize = 30;
const DEFAULT_HOPS: usize = 20;
const HOP: usize = 128;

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
}

struct Session {
    q: Arc<Queue>,
    worker: Option<JoinHandle<()>>,
    factor: usize,
    delay: usize,
    waiting: usize,
    last: Option<Instant>,
    retry: usize,
    input: Vec<f32>,
    output: Vec<f32>,
    channels: usize,
    beat: usize,
    last_progress: Instant,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.q.state.store(STOP, Release);
        if let Some(worker) = self.worker.take() {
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
            retry: 0,
            input: vec![0.0; 8192],
            output: vec![0.0; 8192],
            channels: 0,
            beat: 0,
            last_progress: Instant::now(),
        }
    }
    // Budget one input batch, one batch for inference, and 80 ms for
    // model lookahead and scheduling. The host rate is 16 or 48 kHz.
    fn delay_frames(factor: usize, hops: usize) -> usize {
        (2 * hops + 10) * HOP * factor
    }
    fn set_batch(&mut self, index: u32) {
        let hops = (MIN_HOPS + index as usize).min(MAX_HOPS);
        if self.q.hops.load(Acquire) == hops {
            return;
        }
        self.delay = Self::delay_frames(self.factor, hops);
        self.q.hops.store(hops, Release);
        self.restart(READY);
    }
    fn start(&mut self, factor: usize) {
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
    fn restart(&mut self, from: u8) {
        self.last = None;
        self.waiting = self.delay;
        self.retry = 0;
        let _ = self.q.state.compare_exchange(from, RESET, AcqRel, Acquire);
    }
    fn process(&mut self, b: &mut AudioBuffer) -> Status {
        let n = b.num_samples();
        let channels = b.num_input_channels();
        let valid = n <= self.input.len()
            && matches!(channels, 1 | 2)
            && b.num_output_channels() != 0
            && (0..channels).all(|c| b.input(c).len() == n);
        let state = self.q.state.load(Acquire);
        if state == READY && valid {
            self.input[..n].copy_from_slice(b.input(0));
            if channels == 2 {
                for (x, y) in self.input[..n].iter_mut().zip(b.input(1)) {
                    *x = 0.5 * *x + 0.5 * *y;
                }
            }
        }
        silence(b);
        if state != READY {
            self.last = None;
            self.waiting = self.delay;
            if state != RESET && state != STOP {
                self.retry = self.retry.saturating_add(n);
                if state == CHANGED || self.retry >= self.delay * 3 {
                    self.restart(state);
                }
            }
            return match state {
                RESET | CHANGED => Status::Preparing,
                MISSING => Status::Missing,
                BAD_WAV => Status::Invalid,
                MODEL => Status::Model,
                _ => Status::Error,
            };
        }
        let now = Instant::now();
        let beat = self.q.heartbeat.load(Acquire);
        if self.last.is_none() || beat != self.beat {
            self.last_progress = now;
            self.beat = beat;
        }
        if !valid
            || self.last.is_some_and(|last| {
                now.duration_since(last) > Duration::from_millis(220) || channels != self.channels
            })
            || self.input[..n].iter().any(|v| !v.is_finite())
            || now.duration_since(self.last_progress)
                > Duration::from_millis((self.delay / self.factor / 16) as u64)
            || !self.q.input.push(&self.input[..n])
        {
            self.restart(READY);
            return Status::Audio;
        }
        self.channels = channels;
        self.last = Some(now);
        let skip = self.waiting.min(n);
        self.waiting -= skip;
        if skip == n {
            return Status::Preparing;
        }
        let processed = &mut self.output[skip..n];
        if !self.q.output.pop(processed) || self.q.state.load(Acquire) != READY {
            self.restart(READY);
            return Status::Error;
        }
        for c in 0..b.num_output_channels() {
            b.output(c)[skip..].copy_from_slice(processed);
        }
        Status::Active
    }
}
fn silence(b: &mut AudioBuffer) {
    for c in 0..b.num_output_channels() {
        b.output(c).fill(0.0);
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
        session.start(factor);
        state.session = Some(session);
    }
    fn latency(state: &Self) -> u32 {
        state
            .session
            .as_ref()
            .map_or(0, |s| (s.delay + if s.factor == 3 { 72 } else { 0 }) as u32)
    }
    fn process(
        state: &mut Self,
        params: &Self::Params,
        b: &mut AudioBuffer,
        _: &EventList,
        _: &mut ProcessContext,
    ) -> ProcessStatus {
        let status = match state.session.as_mut() {
            Some(s) => {
                s.set_batch(params.batch.index());
                s.process(b)
            }
            None => {
                silence(b);
                Status::Rate
            }
        };
        params.status.set_value(status);
        ProcessStatus::Normal
    }
    fn editor(params: Arc<VoiceFilterParams>) -> Box<dyn Editor> {
        truce_gui::default_editor(
            params,
            GridLayout::build(vec![widgets(vec![
                dropdown(VoiceFilterParamsParamId::Batch, "Batch"),
                dropdown(VoiceFilterParamsParamId::Status, "Status"),
            ])]),
        )
    }
}
truce::plugin! {logic:VoiceFilter,params:VoiceFilterParams,}
truce::enable_rt_paranoid!();

#[cfg(test)]
mod tests;
