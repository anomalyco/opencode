//! Platform microphone capture backend powered by Rune's native audio input stack:
//! CoreAudio/AudioToolbox on macOS, WASAPI on Windows, and runtime-`dlopen` PulseAudio/PipeWire
//! (with ALSA fallback) on Linux.

#![forbid(unsafe_code)]

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rune::Waker;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use rune::time::Instant;

use super::{ActiveCapture, CaptureConfig, CaptureDeviceInfo, CaptureSink};

/// Bounded wait for Linux's asynchronous PulseAudio/ALSA reader thread to deliver its first PCM
/// chunk before reporting capture startup success (leaves headroom inside `spawn_with_timeout`'s
/// 5 s startup budget).
#[cfg(target_os = "linux")]
const LINUX_FIRST_SAMPLE_TIMEOUT: Duration = Duration::from_secs(4);

/// On macOS, if AudioQueue delivers no PCM callback for this duration, check once whether the
/// active input device is still present in CoreAudio enumeration.
#[cfg(target_os = "macos")]
const MACOS_DEVICE_CHECK_AFTER: Duration = Duration::from_millis(2_500);

/// Hard stall timeout on macOS if AudioQueue delivers zero callbacks continuously even while the
/// device remains enumerated.
#[cfg(target_os = "macos")]
const MACOS_HARD_STALL_TIMEOUT: Duration = Duration::from_secs(5);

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

/// Strips legacy `cpal::DeviceId` platform prefixes (`coreaudio:<uid>` on macOS, `wasapi:<id>` on
/// Windows) so persisted plugin microphone selections keep working after migrating to Rune.
fn legacy_stripped_device_id(id: &str) -> Option<&str> {
    #[cfg(target_os = "macos")]
    {
        id.strip_prefix("coreaudio:").filter(|s| !s.is_empty())
    }
    #[cfg(target_os = "windows")]
    {
        id.strip_prefix("wasapi:").filter(|s| !s.is_empty())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = id;
        None
    }
}

fn open_input_stream(
    opts: &CaptureConfig,
    sink: Arc<Mutex<CaptureSink>>,
    #[cfg(any(target_os = "macos", target_os = "linux"))] chunks_received: Arc<AtomicU64>,
) -> Result<rune::AudioInputStream, rune::AudioInputError> {
    // Samples are consumed in-callback by `CaptureSink`, so keep Rune's internal ring small.
    let ring_samples = usize::from(opts.channels.max(1)).saturating_mul(256);
    let build_config = |device_id: Option<&str>| {
        let sink = Arc::clone(&sink);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let chunks = Arc::clone(&chunks_received);
        let mut config = rune::AudioInputConfig::new(opts.sample_rate, opts.channels)
            .buffer_capacity_samples(ring_samples)
            .on_samples(move |data: &[f32]| {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                if !data.is_empty() {
                    chunks.fetch_add(1, Ordering::Release);
                }
                sink.lock().unwrap_or_else(|e| e.into_inner()).push_f32(data);
            });
        if let Some(id) = device_id {
            config = config.device_id(id);
        }
        config
    };

    let requested = opts.device_id.as_deref();
    match rune::AudioInputStream::open(build_config(requested)) {
        Ok(stream) => Ok(stream),
        Err(rune::AudioInputError::DeviceNotFound(err)) => {
            if let Some(stripped) = requested.and_then(legacy_stripped_device_id) {
                rune::AudioInputStream::open(build_config(Some(stripped)))
            } else {
                Err(rune::AudioInputError::DeviceNotFound(err))
            }
        }
        Err(err) => Err(err),
    }
}

/// Explicit watchdog state machine for macOS AudioQueue capture progress.
///
/// Pinned `rune-media` (`audio/input/macos.rs`) does not transition to `DeviceLost` when a
/// microphone disconnects, so AudioQueue simply stops invoking its callback. Because CoreAudio
/// delivers buffers continuously (~50 Hz) even for silence while a device is alive, stalled
/// callback progress detects unplugged or wedged devices without busy-spinning.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
enum MacWatchdogState {
    Active { last_chunks: u64, last_progress: Instant },
    StalledChecked { last_chunks: u64, stalled_since: Instant },
    Lost,
}

#[cfg(target_os = "macos")]
enum MacWatchdogEvent {
    Tick { now: Instant, chunks: u64 },
    DevicePresent(bool),
}

#[cfg(target_os = "macos")]
enum MacWatchdogEffect {
    None,
    CheckDevice,
    Terminate,
}

#[cfg(target_os = "macos")]
fn step_macos_watchdog(state: &mut MacWatchdogState, event: MacWatchdogEvent) -> MacWatchdogEffect {
    match (*state, event) {
        (MacWatchdogState::Lost, _) => MacWatchdogEffect::Terminate,
        (MacWatchdogState::Active { last_chunks, last_progress }, MacWatchdogEvent::Tick { now, chunks }) => {
            if chunks != last_chunks {
                *state = MacWatchdogState::Active { last_chunks: chunks, last_progress: now };
                MacWatchdogEffect::None
            } else if now.saturating_duration_since(last_progress) >= MACOS_DEVICE_CHECK_AFTER {
                *state = MacWatchdogState::StalledChecked { last_chunks, stalled_since: last_progress };
                MacWatchdogEffect::CheckDevice
            } else {
                MacWatchdogEffect::None
            }
        }
        (
            MacWatchdogState::StalledChecked { last_chunks, stalled_since },
            MacWatchdogEvent::Tick { now, chunks },
        ) => {
            if chunks != last_chunks {
                *state = MacWatchdogState::Active { last_chunks: chunks, last_progress: now };
                MacWatchdogEffect::None
            } else if now.saturating_duration_since(stalled_since) >= MACOS_HARD_STALL_TIMEOUT {
                *state = MacWatchdogState::Lost;
                MacWatchdogEffect::Terminate
            } else {
                MacWatchdogEffect::None
            }
        }
        (MacWatchdogState::StalledChecked { .. }, MacWatchdogEvent::DevicePresent(false)) => {
            *state = MacWatchdogState::Lost;
            MacWatchdogEffect::Terminate
        }
        (MacWatchdogState::StalledChecked { .. } | MacWatchdogState::Active { .. }, MacWatchdogEvent::DevicePresent(_)) => {
            MacWatchdogEffect::None
        }
    }
}

#[cfg(target_os = "macos")]
fn is_macos_device_present(resolved_id: Option<&str>) -> bool {
    let devices = rune::list_audio_input_devices();
    match resolved_id {
        Some(id) => devices.iter().any(|dev| dev.id == id),
        None => !devices.is_empty(),
    }
}

/// Waits for Linux's asynchronous capture worker to deliver its first PCM chunk (or fail early)
/// before reporting startup readiness, matching the prior stdout-pipe readiness guarantee.
#[cfg(target_os = "linux")]
fn wait_for_linux_first_sample(
    stream: &rune::AudioInputStream,
    chunks_received: &AtomicU64,
    cancel: &AtomicBool,
    stop_flag: &AtomicBool,
    stop_rx: &mpsc::Receiver<()>,
) -> Result<(), String> {
    let started_at = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) || stop_flag.load(Ordering::Acquire) {
            return Err("capture cancelled".to_owned());
        }
        if chunks_received.load(Ordering::Acquire) > 0 {
            return Ok(());
        }
        if !stream.is_running() {
            return Err(match stream.state() {
                rune::AudioInputState::DeviceLost(reason) => format!("audio input stream: {reason}"),
                _ => "audio input stream stopped before producing audio".to_owned(),
            });
        }
        if Instant::now().saturating_duration_since(started_at) >= LINUX_FIRST_SAMPLE_TIMEOUT {
            return Err("audio capture timed out waiting for first samples".to_owned());
        }
        if stop_rx.recv_timeout(Duration::from_millis(20)).is_ok() {
            return Err("capture cancelled".to_owned());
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
            let sink = Arc::new(Mutex::new(shared.make_sink(opts.sample_rate, opts.channels, &opts, waker.clone())));
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            let chunks_received = Arc::new(AtomicU64::new(0));
            let stream = match open_input_stream(
                &opts,
                sink,
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                Arc::clone(&chunks_received),
            ) {
                Ok(s) => s,
                Err(e) => {
                    ready_tx.send(Err(format!("audio input stream: {e}"))).ok();
                    return;
                }
            };
            #[cfg(target_os = "linux")]
            if let Err(e) = wait_for_linux_first_sample(
                &stream,
                &chunks_received,
                &cancel,
                &shared.stop_flag,
                &stop_rx,
            ) {
                stream.stop();
                drop(stream);
                ready_tx.send(Err(e)).ok();
                return;
            }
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
            #[cfg(target_os = "macos")]
            let resolved_device_id = stream.device_id();
            #[cfg(target_os = "macos")]
            let mut watchdog = MacWatchdogState::Active {
                last_chunks: chunks_received.load(Ordering::Acquire),
                last_progress: Instant::now(),
            };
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
                #[cfg(target_os = "macos")]
                {
                    let mut eff = step_macos_watchdog(
                        &mut watchdog,
                        MacWatchdogEvent::Tick {
                            now: Instant::now(),
                            chunks: chunks_received.load(Ordering::Acquire),
                        },
                    );
                    if matches!(eff, MacWatchdogEffect::CheckDevice) {
                        let present = is_macos_device_present(resolved_device_id.as_deref());
                        eff = step_macos_watchdog(&mut watchdog, MacWatchdogEvent::DevicePresent(present));
                    }
                    if matches!(eff, MacWatchdogEffect::Terminate) {
                        shared.ended.store(true, Ordering::Release);
                        shared.stop_flag.store(true, Ordering::Release);
                        if let Some(w) = &waker {
                            w();
                        }
                        break;
                    }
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
