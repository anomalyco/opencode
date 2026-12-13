//! Mix, resample, and meter audio on the native capture callback thread.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::Waker;
use rune::time::Instant;

use super::CaptureConfig;

/// Minimum interval between RMS level signal emissions (~20 Hz for VU meters).
const LEVEL_INTERVAL: Duration = Duration::from_millis(50);

/// Stateful channel mixer, click-free linear resampler, and throttled RMS meter owned directly by
/// the audio callback thread (zero mutex on sink, reusable scratch buffers).
pub(in crate::audio) struct CaptureSink {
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

impl CaptureSink {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::audio) fn new(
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
    pub(in crate::audio) fn push_i16(&mut self, data: &[i16]) {
        self.f32_scratch.clear();
        self.f32_scratch.extend(data.iter().map(|&s| f32::from(s) / 32768.0));
        let buf = std::mem::take(&mut self.f32_scratch);
        self.push_f32(&buf);
        self.f32_scratch = buf;
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub(in crate::audio) fn push_u16(&mut self, data: &[u16]) {
        self.f32_scratch.clear();
        self.f32_scratch.extend(data.iter().map(|&s| (f32::from(s) - 32768.0) / 32768.0));
        let buf = std::mem::take(&mut self.f32_scratch);
        self.push_f32(&buf);
        self.f32_scratch = buf;
    }

    pub(in crate::audio) fn push_f32(&mut self, interleaved: &[f32]) {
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

fn f32_to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
}
