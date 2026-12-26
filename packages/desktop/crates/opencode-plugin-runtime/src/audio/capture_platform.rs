//! Platform microphone capture backend powered by Rune's native audio input stack:
//! CoreAudio/AudioToolbox on macOS, WASAPI on Windows, and runtime-`dlopen` PulseAudio/PipeWire
//! (with ALSA fallback) on Linux.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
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

/// Single-bit condition variable for coalescing wakeup signals across capture threads.
#[derive(Default)]
struct WakeGate {
    pending: Mutex<bool>,
    cv: Condvar,
}

impl WakeGate {
    fn notify(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        *pending = true;
        drop(pending);
        self.cv.notify_all();
    }

    fn wait(&self, timeout: Option<Duration>) {
        let guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut guard = match timeout {
            Some(limit) => {
                self.cv.wait_timeout_while(guard, limit, |pending| !*pending).unwrap_or_else(|e| e.into_inner()).0
            }
            None => self.cv.wait_while(guard, |pending| !*pending).unwrap_or_else(|e| e.into_inner()),
        };
        *guard = false;
    }
}

struct StreamMonitor {
    wake: Arc<WakeGate>,
    stop_flag: Arc<AtomicBool>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    chunks_received: Arc<AtomicU64>,
    #[cfg(target_os = "macos")]
    started_at: Instant,
    #[cfg(target_os = "macos")]
    last_chunk_ms: Arc<AtomicU64>,
    #[cfg(target_os = "linux")]
    want_first_sample: Arc<AtomicBool>,
}

#[cfg(target_os = "linux")]
static START_WAITERS: Mutex<Vec<(u64, Arc<WakeGate>)>> = Mutex::new(Vec::new());

#[cfg(target_os = "linux")]
static NEXT_START_WAITER_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(target_os = "linux")]
struct StartWaiterGuard(u64);

#[cfg(target_os = "linux")]
impl StartWaiterGuard {
    fn register(wake: Arc<WakeGate>) -> Self {
        let id = NEXT_START_WAITER_ID.fetch_add(1, Ordering::Relaxed);
        START_WAITERS.lock().unwrap_or_else(|e| e.into_inner()).push((id, wake));
        Self(id)
    }
}

#[cfg(target_os = "linux")]
impl Drop for StartWaiterGuard {
    fn drop(&mut self) {
        START_WAITERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(id, _)| *id != self.0);
    }
}

/// Wakes any Linux capture worker waiting for its first sample after `CancelStart`.
#[cfg(target_os = "linux")]
pub(super) fn notify_start_cancelled() {
    let waiters: Vec<Arc<WakeGate>> = START_WAITERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(_, wake)| Arc::clone(wake))
        .collect();
    for wake in waiters {
        wake.notify();
    }
}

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
    monitor: &StreamMonitor,
) -> Result<rune::AudioInputStream, rune::AudioInputError> {
    // Samples are consumed in-callback by `CaptureSink`, so keep Rune's internal ring small.
    let ring_samples = usize::from(opts.channels.max(1)).saturating_mul(256);
    let build_config = |device_id: Option<&str>| {
        let sink = Arc::clone(&sink);
        let stop_flag = Arc::clone(&monitor.stop_flag);
        let sample_wake = Arc::clone(&monitor.wake);
        let state_wake = Arc::clone(&monitor.wake);
        // `SharedInput::push_captured` invokes `on_samples` immediately before `waker`, whereas
        // `mark_device_lost` / `stop_internal` invoke `waker` alone. Counting in-flight sample
        // callbacks suppresses steady-state sample wakes while waking immediately on state changes.
        let pending_sample_wakes = Arc::new(AtomicU64::new(0));
        let wake_pending = Arc::clone(&pending_sample_wakes);
        let stop_notified = AtomicBool::new(false);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let chunks = Arc::clone(&monitor.chunks_received);
        #[cfg(target_os = "macos")]
        let started_at = monitor.started_at;
        #[cfg(target_os = "macos")]
        let last_chunk_ms = Arc::clone(&monitor.last_chunk_ms);
        #[cfg(target_os = "linux")]
        let want_first_sample = Arc::clone(&monitor.want_first_sample);
        let stream_waker: Waker = Arc::new(move || {
            if wake_pending.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).is_err() {
                state_wake.notify();
            }
        });
        let mut config = rune::AudioInputConfig::new(opts.sample_rate, opts.channels)
            .buffer_capacity_samples(ring_samples)
            .waker(stream_waker)
            .on_samples(move |data: &[f32]| {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                if !data.is_empty() {
                    #[cfg(target_os = "macos")]
                    {
                        let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                        last_chunk_ms.store(elapsed_ms, Ordering::Release);
                    }
                    chunks.fetch_add(1, Ordering::Release);
                    #[cfg(target_os = "linux")]
                    if want_first_sample.load(Ordering::Relaxed) && want_first_sample.swap(false, Ordering::AcqRel) {
                        sample_wake.notify();
                    }
                }
                pending_sample_wakes.fetch_add(1, Ordering::AcqRel);
                sink.lock().unwrap_or_else(|e| e.into_inner()).push_f32(data);
                if stop_flag.load(Ordering::Acquire) && !stop_notified.swap(true, Ordering::AcqRel) {
                    sample_wake.notify();
                }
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
    Tick { now: Instant, chunks: u64, progress_at: Instant },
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
        (
            MacWatchdogState::Active { last_chunks, last_progress },
            MacWatchdogEvent::Tick { now, chunks, progress_at },
        ) => {
            let (next_chunks, next_progress) =
                if chunks != last_chunks { (chunks, progress_at) } else { (last_chunks, last_progress) };
            if now.saturating_duration_since(next_progress) >= MACOS_DEVICE_CHECK_AFTER {
                *state = MacWatchdogState::StalledChecked { last_chunks: next_chunks, stalled_since: next_progress };
                MacWatchdogEffect::CheckDevice
            } else {
                *state = MacWatchdogState::Active { last_chunks: next_chunks, last_progress: next_progress };
                MacWatchdogEffect::None
            }
        }
        (
            MacWatchdogState::StalledChecked { last_chunks, stalled_since },
            MacWatchdogEvent::Tick { now, chunks, progress_at },
        ) => {
            if chunks != last_chunks {
                if now.saturating_duration_since(progress_at) >= MACOS_DEVICE_CHECK_AFTER {
                    *state = MacWatchdogState::StalledChecked { last_chunks: chunks, stalled_since: progress_at };
                    MacWatchdogEffect::CheckDevice
                } else {
                    *state = MacWatchdogState::Active { last_chunks: chunks, last_progress: progress_at };
                    MacWatchdogEffect::None
                }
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
fn macos_last_progress(started_at: Instant, last_chunk_ms: &AtomicU64, now: Instant) -> Instant {
    let offset = Duration::from_millis(last_chunk_ms.load(Ordering::Acquire));
    started_at.checked_add(offset).map_or(now, |t| t.min(now))
}

#[cfg(target_os = "macos")]
fn macos_watchdog_timeout(state: MacWatchdogState, now: Instant) -> Duration {
    match state {
        MacWatchdogState::Active { last_progress, .. } => {
            MACOS_DEVICE_CHECK_AFTER.saturating_sub(now.saturating_duration_since(last_progress))
        }
        MacWatchdogState::StalledChecked { stalled_since, .. } => {
            MACOS_HARD_STALL_TIMEOUT.saturating_sub(now.saturating_duration_since(stalled_since))
        }
        MacWatchdogState::Lost => Duration::ZERO,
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
    monitor: &StreamMonitor,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let _guard = StartWaiterGuard::register(Arc::clone(&monitor.wake));
    let started_at = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) || monitor.stop_flag.load(Ordering::Acquire) {
            return Err("capture cancelled".to_owned());
        }
        if monitor.chunks_received.load(Ordering::Acquire) > 0 {
            return Ok(());
        }
        if !stream.is_running() {
            return Err(match stream.state() {
                rune::AudioInputState::DeviceLost(reason) => format!("audio input stream: {reason}"),
                _ => "audio input stream stopped before producing audio".to_owned(),
            });
        }
        let remaining =
            LINUX_FIRST_SAMPLE_TIMEOUT.saturating_sub(Instant::now().saturating_duration_since(started_at));
        if remaining.is_zero() {
            return Err("audio capture timed out waiting for first samples".to_owned());
        }
        monitor.wake.wait(Some(remaining));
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
    let wake = Arc::new(WakeGate::default());
    let stop_wake = Arc::clone(&wake);
    CaptureShared::spawn_with_timeout(
        "plugin-audio-capture",
        "failed to spawn audio capture thread",
        move || {
            stop_wake.notify();
        },
        move |shared, ready_tx| {
            let sink = Arc::new(Mutex::new(shared.make_sink(opts.sample_rate, opts.channels, &opts, waker.clone())));
            let monitor = StreamMonitor {
                wake,
                stop_flag: Arc::clone(&shared.stop_flag),
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                chunks_received: Arc::new(AtomicU64::new(0)),
                #[cfg(target_os = "macos")]
                started_at: Instant::now(),
                #[cfg(target_os = "macos")]
                last_chunk_ms: Arc::new(AtomicU64::new(0)),
                #[cfg(target_os = "linux")]
                want_first_sample: Arc::new(AtomicBool::new(true)),
            };
            let stream = match open_input_stream(&opts, sink, &monitor) {
                Ok(s) => s,
                Err(e) => {
                    ready_tx.send(Err(format!("audio input stream: {e}"))).ok();
                    return;
                }
            };
            #[cfg(target_os = "linux")]
            if let Err(e) = wait_for_linux_first_sample(&stream, &monitor, &cancel) {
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
                last_chunks: monitor.chunks_received.load(Ordering::Acquire),
                last_progress: Instant::now(),
            };
            // Block off the UI thread until stopped, the input device is lost, or the next
            // macOS AudioQueue stall-watchdog deadline arrives.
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
                let wait_limit = {
                    let now = Instant::now();
                    let chunks = monitor.chunks_received.load(Ordering::Acquire);
                    let progress_at = match watchdog {
                        MacWatchdogState::Active { last_chunks, last_progress: since }
                        | MacWatchdogState::StalledChecked { last_chunks, stalled_since: since }
                            if chunks != last_chunks =>
                        {
                            macos_last_progress(monitor.started_at, &monitor.last_chunk_ms, now).max(since)
                        }
                        _ => now,
                    };
                    let mut eff = step_macos_watchdog(
                        &mut watchdog,
                        MacWatchdogEvent::Tick { now, chunks, progress_at },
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
                    Some(macos_watchdog_timeout(watchdog, Instant::now()))
                };
                #[cfg(not(target_os = "macos"))]
                let wait_limit = None;
                monitor.wake.wait(wait_limit);
            }
            stream.stop();
            drop(stream);
        },
    )
}
