//! Platform microphone capture backend powered by Rune's native audio input stack:
//! CoreAudio/AudioToolbox on macOS, WASAPI on Windows, and runtime-`dlopen` PulseAudio/PipeWire
//! (with ALSA fallback) on Linux.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rune::Waker;

use super::{ActiveCapture, CaptureConfig, CaptureDeviceInfo, CaptureSink};

#[derive(Clone, Default)]
struct CaptureShared {
    samples: Arc<Mutex<Vec<i16>>>,
    level_bits: Arc<AtomicU32>,
    level_dirty: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
}

impl CaptureShared {
    fn make_sink(
        &self,
        in_rate: u32,
        in_channels: u16,
        opts: &CaptureConfig,
        waker: Option<Waker>,
    ) -> CaptureSink {
        CaptureSink::new(
            in_rate,
            in_channels,
            opts,
            self.samples.clone(),
            self.level_bits.clone(),
            self.level_dirty.clone(),
            self.ended.clone(),
            self.stop_flag.clone(),
            waker,
        )
    }

    fn spawn_with_timeout(
        name: &str,
        spawn_err: &str,
        on_stop: impl FnOnce() + Send + 'static,
        worker: impl FnOnce(Self, mpsc::Sender<Result<(), String>>) + Send + 'static,
    ) -> Result<ActiveCapture, String> {
        let shared = Self::default();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let w_shared = shared.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || worker(w_shared, ready_tx))
            .map_err(|_| spawn_err.to_owned())?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(ActiveCapture {
                stop_flag: shared.stop_flag,
                on_stop: Mutex::new(Some(Box::new(on_stop))),
                samples: shared.samples,
                level_bits: shared.level_bits,
                level_dirty: shared.level_dirty,
                ended: shared.ended,
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                shared.stop_flag.store(true, Ordering::Release);
                on_stop();
                Err("audio capture initialization timed out".to_owned())
            }
        }
    }
}

/// Lists available microphone input devices across macOS (CoreAudio), Windows (WASAPI),
/// and Linux (PulseAudio/PipeWire with ALSA fallback) via Rune.
pub(in crate::audio) fn list_input_devices() -> Vec<CaptureDeviceInfo> {
    rune::list_audio_input_devices()
        .into_iter()
        .map(|dev| CaptureDeviceInfo { id: dev.id, name: dev.name, is_default: dev.is_default })
        .collect()
}

/// Opens a native Rune microphone capture stream on a dedicated OS thread so initialization and
/// teardown never block the UI thread or tie up Rune's bounded task pool for long recordings.
pub(in crate::audio) fn start_platform_capture(
    opts: CaptureConfig,
    cancel: Arc<AtomicBool>,
    waker: Option<Waker>,
) -> Result<ActiveCapture, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("capture cancelled".to_owned());
    }
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    CaptureShared::spawn_with_timeout(
        "plugin-audio-capture",
        "failed to spawn audio capture thread",
        move || {
            stop_tx.send(()).ok();
        },
        move |shared, ready_tx| {
            let sink = Mutex::new(shared.make_sink(opts.sample_rate, opts.channels, &opts, waker.clone()));
            // Samples are consumed in-callback by `CaptureSink`, so keep Rune's internal ring small.
            let ring_samples = usize::from(opts.channels.max(1)).saturating_mul(256);
            let mut config = rune::AudioInputConfig::new(opts.sample_rate, opts.channels)
                .buffer_capacity_samples(ring_samples)
                .on_samples(move |data: &[f32]| {
                    sink.lock().unwrap_or_else(|e| e.into_inner()).push_f32(data);
                });
            if let Some(device_id) = opts.device_id.as_deref() {
                config = config.device_id(device_id);
            }
            let stream = match rune::AudioInputStream::open(config) {
                Ok(s) => s,
                Err(e) => {
                    ready_tx.send(Err(format!("audio input stream: {e}"))).ok();
                    return;
                }
            };
            if cancel.load(Ordering::Acquire) || shared.stop_flag.load(Ordering::Acquire) {
                stream.stop();
                drop(stream);
                ready_tx.send(Err("capture cancelled".to_owned())).ok();
                return;
            }
            if ready_tx.send(Ok(())).is_err() {
                stream.stop();
                drop(stream);
                return;
            }
            // Keep the stream alive off the UI thread until stopped or the input device is lost.
            while !shared.stop_flag.load(Ordering::Acquire) {
                if !stream.is_running() {
                    shared.ended.store(true, Ordering::Release);
                    shared.stop_flag.store(true, Ordering::Release);
                    if let Some(w) = &waker {
                        w();
                    }
                    break;
                }
                if stop_rx.recv_timeout(Duration::from_millis(50)).is_ok() {
                    break;
                }
            }
            stream.stop();
            drop(stream);
        },
    )
}
