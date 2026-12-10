//! Supervised microphone capture (`Audio:ListInputDevicesAsync` and `Audio:StartCaptureAsync`).
//!
//! Uses an explicit state machine (`CaptureState`, `CaptureEvent`, `CaptureEffect`,
//! `step_capture`), zero unsafe code, pure-Rust linear resampling + channel mixing + WAV/PCM16
//! encoding, throttled 20 Hz RMS level metering, and automatic teardown on stop/cancel/reload/Drop.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
#[path = "capture_platform.rs"]
mod platform;

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::collections::{HashMap, VecDeque};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use opencode_plugin_spec::AudioCaptureFormat;
#[cfg(not(target_arch = "wasm32"))]
use rune::Waker;
#[cfg(not(target_arch = "wasm32"))]
use rune::time::Instant;
#[cfg(not(target_arch = "wasm32"))]
use rune_psychoscript::{Completer, Data};

#[cfg(not(target_arch = "wasm32"))]
pub(super) use platform::{list_input_devices, start_platform_capture};

/// Maximum captured PCM payload (32 MiB = 16M i16 samples).
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_CAPTURE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum unconsumed capture buffers retained per window before oldest eviction.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PENDING_BUFFERS: usize = 8;
/// Maximum combined byte size of unconsumed capture buffers retained per window (64 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_PENDING_BUFFER_BYTES: usize = 64 * 1024 * 1024;

/// Bounded store of off-thread encoded capture buffers waiting for `StopAsync` retrieval.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(super) struct PendingBuffers {
    map: HashMap<u64, (String, Option<u64>, Vec<u8>)>,
    order: VecDeque<u64>,
    total_bytes: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl PendingBuffers {
    pub(super) fn insert(&mut self, token: u64, plugin: String, vm: Option<u64>, bytes: Vec<u8>) {
        let len = bytes.len();
        while !self.map.is_empty()
            && (self.map.len() >= MAX_PENDING_BUFFERS || self.total_bytes.saturating_add(len) > MAX_PENDING_BUFFER_BYTES)
        {
            let Some(oldest) = self.order.pop_front() else { break };
            if let Some((_, _, old)) = self.map.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(old.len());
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(len);
        self.map.insert(token, (plugin, vm, bytes));
        self.order.push_back(token);
    }

    pub(super) fn take(&mut self, plugin: &str, token: u64) -> Option<Vec<u8>> {
        if !self.map.get(&token).is_some_and(|(p, _, _)| p == plugin) {
            return None;
        }
        self.order.retain(|&id| id != token);
        let (_, _, bytes) = self.map.remove(&token)?;
        self.total_bytes = self.total_bytes.saturating_sub(bytes.len());
        Some(bytes)
    }

    pub(super) fn reap(&mut self, plugin: &str, keep_vm: Option<u64>) {
        let mut removed = 0usize;
        self.map.retain(|_, (p, vm, b)| {
            if p == plugin && *vm != keep_vm {
                removed = removed.saturating_add(b.len());
                false
            } else {
                true
            }
        });
        self.total_bytes = self.total_bytes.saturating_sub(removed);
        self.order.retain(|id| self.map.contains_key(id));
    }

    pub(super) fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}
#[cfg(not(target_arch = "wasm32"))]
const MAX_CAPTURE_SAMPLES: usize = MAX_CAPTURE_BYTES / 2;
/// Minimum interval between RMS level signal emissions (~20 Hz for VU meters).
#[cfg(not(target_arch = "wasm32"))]
const LEVEL_INTERVAL: Duration = Duration::from_millis(50);

/// Validated capture configuration from `AudioCaptureOptions`.
#[derive(Clone, Debug)]
pub struct CaptureConfig {
    pub device_id: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    pub format: AudioCaptureFormat,
    pub max_seconds: u32,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            device_id: None,
            sample_rate: 16_000,
            channels: 1,
            format: AudioCaptureFormat::Wav,
            max_seconds: 120,
        }
    }
}

impl CaptureConfig {
    pub fn from_spec(spec: opencode_plugin_spec::AudioCaptureOptions) -> Self {
        let device_id = spec.device_id.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let sample_rate = spec.sample_rate.unwrap_or(16_000).clamp(8_000, 48_000) as u32;
        let channels = spec.channels.unwrap_or(1).clamp(1, 2) as u16;
        let format = spec.format.unwrap_or(AudioCaptureFormat::Wav);
        let max_seconds = spec.max_seconds.unwrap_or(120).clamp(1, 600) as u32;
        Self { device_id, sample_rate, channels, format, max_seconds }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn max_samples(&self) -> usize {
        (self.sample_rate as usize)
            .saturating_mul(self.channels as usize)
            .saturating_mul(self.max_seconds as usize)
            .min(MAX_CAPTURE_SAMPLES)
    }
}

/// One microphone input device returned by `Audio:ListInputDevicesAsync`.
#[derive(Clone, Debug)]
pub struct CaptureDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// One live normalized RMS level update delivered to `AudioCaptureHandle.Level`.
#[derive(Clone, Debug)]
pub struct CaptureLevel {
    pub plugin: String,
    pub vm: Option<u64>,
    pub capture_id: u64,
    pub level: f64,
}

/// Shared state between the audio capture callback/worker and the UI thread.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct ActiveCapture {
    pub(super) stop_flag: Arc<AtomicBool>,
    pub(super) on_stop: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub(super) samples: Arc<Mutex<Vec<i16>>>,
    pub(super) level_bits: Arc<AtomicU32>,
    pub(super) level_dirty: Arc<AtomicBool>,
    pub(super) ended: Arc<AtomicBool>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ActiveCapture {
    pub(super) fn stop_hardware(&self) {
        self.stop_flag.store(true, Ordering::Release);
        let on_stop = self.on_stop.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(stop) = on_stop {
            stop();
        }
    }

    pub(super) fn take_samples(&self) -> Vec<i16> {
        self.stop_hardware();
        std::mem::take(&mut *self.samples.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub(super) fn take_level(&self) -> Option<f64> {
        if self.level_dirty.swap(false, Ordering::AcqRel) {
            let rms = f32::from_bits(self.level_bits.load(Ordering::Acquire));
            if rms.is_finite() {
                return Some(f64::from(rms.clamp(0.0, 1.0)));
            }
        }
        None
    }

    pub(super) fn is_ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ActiveCapture {
    fn drop(&mut self) {
        self.stop_hardware();
    }
}

/// Explicit state machine for microphone capture.
#[derive(Default)]
pub(super) enum CaptureState {
    #[default]
    Idle,
    #[cfg(not(target_arch = "wasm32"))]
    Starting {
        id: u64,
        plugin: String,
        vm: Option<u64>,
        opts: CaptureConfig,
        cancel: Arc<AtomicBool>,
        started_done: Option<Completer>,
    },
    #[cfg(not(target_arch = "wasm32"))]
    Capturing {
        id: u64,
        plugin: String,
        vm: Option<u64>,
        opts: CaptureConfig,
        session: ActiveCapture,
    },
    /// Hardware stream reached `maxSeconds` or disconnected; recorded samples stay buffered until
    /// `StopAsync`, `Cancel`, reload, or dispose.
    #[cfg(not(target_arch = "wasm32"))]
    Stopped {
        id: u64,
        plugin: String,
        vm: Option<u64>,
        opts: CaptureConfig,
        samples: Vec<i16>,
    },
}

#[cfg(not(target_arch = "wasm32"))]
impl CaptureState {
    fn owner_plugin(&self) -> Option<&str> {
        match self {
            Self::Starting { plugin, .. } | Self::Capturing { plugin, .. } | Self::Stopped { plugin, .. } => {
                Some(plugin.as_str())
            }
            Self::Idle => None,
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) enum CaptureEvent {
    #[cfg(not(target_arch = "wasm32"))]
    BeginStart {
        id: u64,
        plugin: String,
        vm: Option<u64>,
        opts: CaptureConfig,
        cancel: Arc<AtomicBool>,
        started_done: Completer,
    },
    #[cfg(not(target_arch = "wasm32"))]
    Started { id: u64, session: Result<ActiveCapture, String> },
    #[cfg(not(target_arch = "wasm32"))]
    AutoStopped { id: u64 },
    #[cfg(not(target_arch = "wasm32"))]
    StopOwned { plugin: String, capture_id: u64 },
    CancelOwned { plugin: String, capture_id: u64 },
    StopPlugin { plugin: String, keep_vm: Option<u64> },
    StopAll,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) enum CaptureEffect {
    None,
    #[cfg(not(target_arch = "wasm32"))]
    RejectStart(Completer),
    #[cfg(not(target_arch = "wasm32"))]
    CancelStart { cancel: Arc<AtomicBool>, started_done: Option<Completer> },
    #[cfg(not(target_arch = "wasm32"))]
    DropSession(ActiveCapture),
    #[cfg(not(target_arch = "wasm32"))]
    CompleteStart { done: Option<Completer>, capture_id: Option<u64> },
    #[cfg(not(target_arch = "wasm32"))]
    Encode { samples: Vec<i16>, opts: CaptureConfig },
}

pub(super) fn step_capture(state: &mut CaptureState, event: CaptureEvent) -> CaptureEffect {
    match (std::mem::take(state), event) {
        #[cfg(not(target_arch = "wasm32"))]
        (prev, CaptureEvent::BeginStart { id, plugin, vm, opts, cancel, started_done }) => {
            // Never allow one plugin to hijack or cancel another plugin's active capture.
            if prev.owner_plugin().is_some_and(|owner| owner != plugin) {
                *state = prev;
                return CaptureEffect::RejectStart(started_done);
            }
            *state = CaptureState::Starting { id, plugin, vm, opts, cancel, started_done: Some(started_done) };
            cancel_previous(prev)
        }
        #[cfg(not(target_arch = "wasm32"))]
        (
            CaptureState::Starting { id, plugin, vm, opts, started_done, .. },
            CaptureEvent::Started { id: landed, session },
        ) if id == landed => match session {
            Ok(session) => {
                *state = CaptureState::Capturing { id, plugin, vm, opts, session };
                CaptureEffect::CompleteStart { done: started_done, capture_id: Some(id) }
            }
            Err(_) => {
                *state = CaptureState::Idle;
                CaptureEffect::CompleteStart { done: started_done, capture_id: None }
            }
        },
        #[cfg(not(target_arch = "wasm32"))]
        (CaptureState::Capturing { id, plugin, vm, opts, session }, CaptureEvent::AutoStopped { id: target })
            if id == target =>
        {
            let samples = session.take_samples();
            *state = CaptureState::Stopped { id, plugin, vm, opts, samples };
            CaptureEffect::None
        }
        #[cfg(not(target_arch = "wasm32"))]
        (CaptureState::Capturing { id, plugin, vm, opts, session }, CaptureEvent::StopOwned { plugin: target, capture_id }) => {
            if plugin == target && id == capture_id {
                let samples = session.take_samples();
                *state = CaptureState::Idle;
                CaptureEffect::Encode { samples, opts }
            } else {
                *state = CaptureState::Capturing { id, plugin, vm, opts, session };
                CaptureEffect::None
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        (CaptureState::Stopped { id, plugin, vm, opts, samples }, CaptureEvent::StopOwned { plugin: target, capture_id }) => {
            if plugin == target && id == capture_id {
                *state = CaptureState::Idle;
                CaptureEffect::Encode { samples, opts }
            } else {
                *state = CaptureState::Stopped { id, plugin, vm, opts, samples };
                CaptureEffect::None
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        (
            CaptureState::Starting { id, plugin, vm, opts, cancel, started_done },
            CaptureEvent::CancelOwned { plugin: target, capture_id },
        ) => {
            if plugin == target && id == capture_id {
                *state = CaptureState::Idle;
                CaptureEffect::CancelStart { cancel, started_done }
            } else {
                *state = CaptureState::Starting { id, plugin, vm, opts, cancel, started_done };
                CaptureEffect::None
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        (
            CaptureState::Capturing { id, plugin, vm, opts, session },
            CaptureEvent::CancelOwned { plugin: target, capture_id },
        ) => {
            if plugin == target && id == capture_id {
                *state = CaptureState::Idle;
                CaptureEffect::DropSession(session)
            } else {
                *state = CaptureState::Capturing { id, plugin, vm, opts, session };
                CaptureEffect::None
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        (
            CaptureState::Stopped { id, plugin, vm, opts, samples },
            CaptureEvent::CancelOwned { plugin: target, capture_id },
        ) => {
            if plugin == target && id == capture_id {
                *state = CaptureState::Idle;
            } else {
                *state = CaptureState::Stopped { id, plugin, vm, opts, samples };
            }
            CaptureEffect::None
        }
        #[cfg(not(target_arch = "wasm32"))]
        (prev, CaptureEvent::StopPlugin { plugin: target, keep_vm }) => {
            let owned = match &prev {
                CaptureState::Starting { plugin, vm, .. }
                | CaptureState::Capturing { plugin, vm, .. }
                | CaptureState::Stopped { plugin, vm, .. } => *plugin == target && *vm != keep_vm,
                CaptureState::Idle => false,
            };
            if owned {
                *state = CaptureState::Idle;
                cancel_previous(prev)
            } else {
                *state = prev;
                CaptureEffect::None
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        (prev, CaptureEvent::StopAll) => {
            *state = CaptureState::Idle;
            cancel_previous(prev)
        }
        (prev, _) => {
            *state = prev;
            CaptureEffect::None
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cancel_previous(prev: CaptureState) -> CaptureEffect {
    match prev {
        CaptureState::Starting { cancel, started_done, .. } => {
            CaptureEffect::CancelStart { cancel, started_done }
        }
        CaptureState::Capturing { session, .. } => CaptureEffect::DropSession(session),
        CaptureState::Stopped { .. } | CaptureState::Idle => CaptureEffect::None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn run_capture_effect(effect: CaptureEffect) {
    match effect {
        CaptureEffect::None | CaptureEffect::Encode { .. } => {}
        CaptureEffect::RejectStart(done) => done.complete(Data::Nil),
        CaptureEffect::CancelStart { cancel, started_done } => {
            cancel.store(true, Ordering::Release);
            if let Some(done) = started_done {
                done.complete(Data::Nil);
            }
        }
        CaptureEffect::DropSession(session) => {
            session.stop_hardware();
        }
        CaptureEffect::CompleteStart { done, capture_id } => {
            if let Some(done) = done {
                done.complete(capture_id.map_or(Data::Nil, |id| Data::Integer(id as i64)));
            }
        }
    }
}

/// Encodes `i16` PCM samples into either a standard 44-byte RIFF/WAVE container or raw PCM16 LE.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn encode_capture(samples: &[i16], opts: &CaptureConfig) -> Vec<u8> {
    match opts.format {
        AudioCaptureFormat::Wav => encode_wav(samples, opts.sample_rate, opts.channels),
        AudioCaptureFormat::Pcm16 => encode_pcm16(samples),
    }
}

/// Wraps raw little-endian 16-bit signed PCM bytes into a standard 44-byte RIFF/WAVE header.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn pcm16_bytes_to_wav(raw_pcm: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let valid_len = raw_pcm.len() & !1;
    let data_bytes = valid_len.min(u32::MAX as usize - 36) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    write_wav_header(&mut out, sample_rate, channels, data_bytes);
    out.extend_from_slice(&raw_pcm[..data_bytes as usize]);
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn encode_wav(samples: &[i16], sample_rate: u32, channels: u16) -> Vec<u8> {
    let data_bytes = (samples.len().saturating_mul(2)).min(u32::MAX as usize - 36) as u32;
    let sample_count = (data_bytes / 2) as usize;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    write_wav_header(&mut out, sample_rate, channels, data_bytes);
    for &s in &samples[..sample_count] {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn encode_pcm16(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len().saturating_mul(2));
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn write_wav_header(out: &mut Vec<u8>, sample_rate: u32, channels: u16, data_bytes: u32) {
    let byte_rate = sample_rate.saturating_mul(u32::from(channels)).saturating_mul(2);
    let block_align = channels.saturating_mul(2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&data_bytes.saturating_add(36).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
}

/// Stateful channel mixer, click-free linear resampler, and throttled RMS meter owned directly by
/// the audio callback thread (zero mutex on sink, reusable scratch buffers).
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct CaptureSink {
    in_rate: u32,
    in_channels: usize,
    out_rate: u32,
    out_channels: usize,
    max_samples: usize,
    phase: f64,
    prev_frame: [f32; 2],
    has_prev: bool,
    last_level_at: Option<Instant>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    f32_scratch: Vec<f32>,
    out_scratch: Vec<i16>,
    samples: Arc<Mutex<Vec<i16>>>,
    level_bits: Arc<AtomicU32>,
    level_dirty: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    waker: Option<Waker>,
}

#[cfg(not(target_arch = "wasm32"))]
impl CaptureSink {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        in_rate: u32,
        in_channels: u16,
        opts: &CaptureConfig,
        samples: Arc<Mutex<Vec<i16>>>,
        level_bits: Arc<AtomicU32>,
        level_dirty: Arc<AtomicBool>,
        ended: Arc<AtomicBool>,
        stop_flag: Arc<AtomicBool>,
        waker: Option<Waker>,
    ) -> Self {
        Self {
            in_rate: in_rate.max(1),
            in_channels: usize::from(in_channels.max(1)),
            out_rate: opts.sample_rate.max(1),
            out_channels: usize::from(opts.channels.clamp(1, 2)),
            max_samples: opts.max_samples(),
            phase: 0.0,
            prev_frame: [0.0; 2],
            has_prev: false,
            last_level_at: None,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            f32_scratch: Vec::with_capacity(4096),
            out_scratch: Vec::with_capacity(4096),
            samples,
            level_bits,
            level_dirty,
            ended,
            stop_flag,
            waker,
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub(super) fn push_i16(&mut self, data: &[i16]) {
        self.f32_scratch.clear();
        self.f32_scratch.extend(data.iter().map(|&s| f32::from(s) / 32768.0));
        let buf = std::mem::take(&mut self.f32_scratch);
        self.push_f32(&buf);
        self.f32_scratch = buf;
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub(super) fn push_u16(&mut self, data: &[u16]) {
        self.f32_scratch.clear();
        self.f32_scratch.extend(data.iter().map(|&s| (f32::from(s) - 32768.0) / 32768.0));
        let buf = std::mem::take(&mut self.f32_scratch);
        self.push_f32(&buf);
        self.f32_scratch = buf;
    }

    pub(super) fn push_f32(&mut self, interleaved: &[f32]) {
        if self.stop_flag.load(Ordering::Acquire) || self.ended.load(Ordering::Acquire) || interleaved.is_empty() {
            return;
        }
        let frames = interleaved.len() / self.in_channels;
        if frames == 0 {
            return;
        }
        let mut sum_sq = 0.0_f64;
        for &s in interleaved {
            let v = f64::from(s.clamp(-1.0, 1.0));
            sum_sq += v * v;
        }
        let rms = (sum_sq / interleaved.len() as f64).sqrt().clamp(0.0, 1.0) as f32;

        self.out_scratch.clear();
        let step = f64::from(self.in_rate) / f64::from(self.out_rate);
        let in_ch = self.in_channels;
        let out_ch = self.out_channels;
        let frame_at = |idx: usize| -> [f32; 2] {
            let base = idx * in_ch;
            if out_ch == 1 {
                let mut acc = 0.0_f32;
                for c in 0..in_ch {
                    acc += interleaved[base + c];
                }
                let mono = (acc / in_ch as f32).clamp(-1.0, 1.0);
                [mono, mono]
            } else if in_ch == 1 {
                let v = interleaved[base].clamp(-1.0, 1.0);
                [v, v]
            } else {
                [interleaved[base].clamp(-1.0, 1.0), interleaved[base + 1].clamp(-1.0, 1.0)]
            }
        };

        if self.in_rate == self.out_rate {
            for i in 0..frames {
                let f = frame_at(i);
                for &sample in f.iter().take(out_ch) {
                    self.out_scratch.push(f32_to_i16(sample));
                }
            }
        } else {
            // Interpolate continuously across chunk boundaries: phase in [-1, 0) blends
            // prev_frame -> frame_at(0), then phase in [0, frames - 1) blends i -> i + 1.
            // Stopping strictly before `frames - 1` leaves phase in [frames - 1, frames), which
            // shifts by `-frames` into [-1, 0) for the next chunk with zero clicks.
            let limit = if frames > 1 { (frames - 1) as f64 } else { 0.0 };
            while self.phase < limit {
                let (a, b, frac) = if self.phase < 0.0 {
                    let a = if self.has_prev { self.prev_frame } else { frame_at(0) };
                    let b = frame_at(0);
                    (a, b, (self.phase + 1.0) as f32)
                } else {
                    let idx = self.phase.floor() as usize;
                    let frac = (self.phase - idx as f64) as f32;
                    (frame_at(idx), frame_at((idx + 1).min(frames - 1)), frac)
                };
                for c in 0..out_ch {
                    let v = a[c] + (b[c] - a[c]) * frac;
                    self.out_scratch.push(f32_to_i16(v));
                }
                self.phase += step;
            }
            if frames == 1 && !self.has_prev && self.phase == 0.0 {
                let f = frame_at(0);
                for &sample in f.iter().take(out_ch) {
                    self.out_scratch.push(f32_to_i16(sample));
                }
                self.phase += step;
            }
            self.phase -= frames as f64;
            self.prev_frame = frame_at(frames - 1);
            self.has_prev = true;
        }

        let mut hit_cap = false;
        {
            let mut buf = self.samples.lock().unwrap_or_else(|e| e.into_inner());
            let room = self.max_samples.saturating_sub(buf.len());
            if self.out_scratch.len() >= room {
                buf.extend_from_slice(&self.out_scratch[..room]);
                hit_cap = true;
            } else {
                buf.extend_from_slice(&self.out_scratch);
            }
        }
        if hit_cap {
            self.ended.store(true, Ordering::Release);
            self.stop_flag.store(true, Ordering::Release);
            if let Some(w) = &self.waker {
                w();
            }
            return;
        }
        let now = Instant::now();
        let due = self.last_level_at.is_none_or(|prev| now.saturating_duration_since(prev) >= LEVEL_INTERVAL);
        if due {
            self.last_level_at = Some(now);
            self.level_bits.store(rms.to_bits(), Ordering::Release);
            self.level_dirty.store(true, Ordering::Release);
            if let Some(w) = &self.waker {
                w();
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn f32_to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
}
