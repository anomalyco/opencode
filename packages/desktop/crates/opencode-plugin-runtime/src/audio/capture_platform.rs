//! Platform microphone capture backends: native `cpal` (CoreAudio on macOS, WASAPI on Windows)
//! and supervised stdout PCM pipe capture (`pw-record --raw`/`parec`/`arecord`) on Linux.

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

/// Lists available microphone input devices on macOS (CoreAudio) and Windows (WASAPI).
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::audio) fn list_input_devices() -> Vec<CaptureDeviceInfo> {
    use cpal::traits::{DeviceTrait as _, HostTrait as _};
    let host = cpal::default_host();
    let default_id = host.default_input_device().and_then(|d| d.id().ok()).map(|id| id.to_string());
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dev in devices {
        let Ok(id_val) = dev.id() else { continue };
        let id = id_val.to_string();
        let name = dev.to_string();
        let is_default = default_id.as_deref() == Some(id.as_str());
        out.push(CaptureDeviceInfo { id, name, is_default });
    }
    out
}

/// Opens a native `cpal` microphone capture stream on macOS (CoreAudio) or Windows (WASAPI)
/// on a dedicated OS thread (never tying up Rune's bounded task pool for long recordings).
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::audio) fn start_platform_capture(
    opts: CaptureConfig,
    cancel: Arc<AtomicBool>,
    waker: Option<Waker>,
) -> Result<ActiveCapture, String> {
    use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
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
            let host = cpal::default_host();
            let device = match &opts.device_id {
                Some(wanted) => wanted
                    .parse::<cpal::DeviceId>()
                    .ok()
                    .and_then(|did| host.device_by_id(&did))
                    .or_else(|| {
                        host.input_devices()
                            .ok()?
                            .find(|d| d.id().ok().is_some_and(|id| id.to_string() == *wanted))
                    }),
                None => host.default_input_device(),
            };
            let Some(device) = device else {
                ready_tx.send(Err("no audio input device available".to_owned())).ok();
                return;
            };
            let config = match device.default_input_config() {
                Ok(c) => c,
                Err(e) => {
                    ready_tx.send(Err(format!("audio input config: {e}"))).ok();
                    return;
                }
            };
            let (in_rate, in_channels, sample_format) = (config.sample_rate(), config.channels(), config.sample_format());
            let stream_config: cpal::StreamConfig = config.into();
            let mut sink = shared.make_sink(in_rate, in_channels, &opts, waker.clone());
            let (err_ended, err_stop, err_waker) = (shared.ended.clone(), shared.stop_flag.clone(), waker);
            let err_fn = move |err: cpal::Error| {
                // Only terminate recording on fatal stream/device errors; transient Xrun,
                // DeviceChanged (reroute), and RealtimeDenied leave the stream active.
                let fatal = !matches!(
                    err.kind(),
                    cpal::ErrorKind::Xrun | cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::RealtimeDenied
                );
                if fatal {
                    err_ended.store(true, Ordering::Release);
                    err_stop.store(true, Ordering::Release);
                    if let Some(w) = &err_waker {
                        w();
                    }
                }
            };
            let stream = match sample_format {
                cpal::SampleFormat::F32 => {
                    device.build_input_stream(stream_config, move |data: &[f32], _| sink.push_f32(data), err_fn, None)
                }
                cpal::SampleFormat::I16 => {
                    device.build_input_stream(stream_config, move |data: &[i16], _| sink.push_i16(data), err_fn, None)
                }
                cpal::SampleFormat::U16 => {
                    device.build_input_stream(stream_config, move |data: &[u16], _| sink.push_u16(data), err_fn, None)
                }
                other => {
                    ready_tx.send(Err(format!("unsupported sample format: {other:?}"))).ok();
                    return;
                }
            };
            let stream = match stream {
                Ok(s) => s,
                Err(e) => {
                    ready_tx.send(Err(format!("audio input stream: {e}"))).ok();
                    return;
                }
            };
            if cancel.load(Ordering::Acquire) {
                drop(stream);
                ready_tx.send(Err("capture cancelled".to_owned())).ok();
                return;
            }
            if let Err(e) = stream.play() {
                ready_tx.send(Err(format!("audio input play: {e}"))).ok();
                return;
            }
            ready_tx.send(Ok(())).ok();
            // Keep the stream alive on its creating thread until stop_flag or stop_rx signals exit.
            while !shared.stop_flag.load(Ordering::Acquire) {
                if stop_rx.recv_timeout(Duration::from_millis(50)).is_ok() {
                    break;
                }
            }
            drop(stream);
        },
    )
}

/// Lists Linux audio input devices via `pactl` or `arecord -L`, without linking `libasound`.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(in crate::audio) fn list_input_devices() -> Vec<CaptureDeviceInfo> {
    use std::process::Command;
    let default_src = Command::new("pactl")
        .args(["get-default-source"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());
    if let Ok(out) = Command::new("pactl").args(["list", "short", "sources"]).output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        let mut devices = Vec::new();
        for line in text.lines() {
            let mut cols = line.split('\t');
            let _idx = cols.next();
            let Some(id) = cols.next().map(str::trim).filter(|s| !s.is_empty()) else { continue };
            if id.ends_with(".monitor") {
                continue;
            }
            let is_default = default_src.as_deref() == Some(id);
            devices.push(CaptureDeviceInfo { id: id.to_owned(), name: id.to_owned(), is_default });
        }
        if !devices.is_empty() {
            return devices;
        }
    }
    if let Ok(out) = Command::new("arecord").arg("-L").output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        let mut devices = Vec::new();
        for line in text.lines() {
            if !line.starts_with(char::is_whitespace) && !line.is_empty() {
                let id = line.trim();
                devices.push(CaptureDeviceInfo {
                    id: id.to_owned(),
                    name: id.to_owned(),
                    is_default: id == "default",
                });
            }
        }
        return devices;
    }
    Vec::new()
}

/// Captures microphone PCM16 audio on Linux via `pw-record --raw`, `parec`, or `arecord` stdout pipes.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(in crate::audio) fn start_platform_capture(
    opts: CaptureConfig,
    cancel: Arc<AtomicBool>,
    waker: Option<Waker>,
) -> Result<ActiveCapture, String> {
    use std::io::Read as _;
    use std::process::{Child, Command, Stdio};
    if cancel.load(Ordering::Acquire) {
        return Err("capture cancelled".to_owned());
    }
    if let Some(d) = opts.device_id.as_deref()
        && (d.starts_with('-') || d.chars().any(char::is_control))
    {
        return Err("invalid audio input device id".to_owned());
    }
    let sr = opts.sample_rate.to_string();
    let ch = opts.channels.to_string();
    let dev = opts.device_id.as_deref();
    let mut candidates: Vec<(&str, Vec<String>)> = Vec::new();
    // `--raw` forces raw little-endian s16 PCM instead of PipeWire's default AU container.
    let mut pw = vec![
        "--raw".into(),
        "--format".into(),
        "s16".into(),
        "--rate".into(),
        sr.clone(),
        "--channels".into(),
        ch.clone(),
    ];
    if let Some(d) = dev {
        pw.extend(["--target".into(), d.to_owned()]);
    }
    pw.push("-".into());
    candidates.push(("pw-record", pw));
    let mut pa = vec!["--format=s16le".into(), format!("--rate={sr}"), format!("--channels={ch}")];
    if let Some(d) = dev {
        pa.push(format!("--device={d}"));
    }
    candidates.push(("parec", pa));
    let mut ar = vec![
        "-q".into(),
        "-f".into(),
        "S16_LE".into(),
        "-r".into(),
        sr,
        "-c".into(),
        ch,
        "-t".into(),
        "raw".into(),
    ];
    if let Some(d) = dev {
        ar.extend(["-D".into(), d.to_owned()]);
    }
    ar.push("-".into());
    candidates.push(("arecord", ar));

    let shared_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    let w_child = shared_child.clone();
    CaptureShared::spawn_with_timeout(
        "plugin-audio-capture-linux",
        "failed to spawn Linux audio capture thread",
        move || {
            // Reap the subprocess off the UI thread so stopping never stalls 120 Hz frames.
            std::thread::Builder::new()
                .name("plugin-audio-capture-stop".into())
                .spawn(move || kill_child(&shared_child))
                .ok();
        },
        move |shared, ready_tx| {
            let mut sink = shared.make_sink(opts.sample_rate, opts.channels, &opts, waker.clone());
            let mut ready_sent = false;
            let mut raw = [0_u8; 4096];
            let mut floats = Vec::with_capacity(2048);
            for (bin, args) in candidates {
                if shared.stop_flag.load(Ordering::Acquire) || cancel.load(Ordering::Acquire) {
                    break;
                }
                let mut cmd = Command::new(bin);
                cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
                let Ok(mut child) = cmd.spawn() else { continue };
                let Some(mut stdout) = child.stdout.take() else {
                    child.kill().ok();
                    child.wait().ok();
                    continue;
                };
                *w_child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
                let frame_bytes = 2 * usize::from(opts.channels.max(1));
                let mut carry: Vec<u8> = Vec::with_capacity(frame_bytes);
                let mut total_bytes = 0usize;
                while !shared.stop_flag.load(Ordering::Acquire) {
                    match stdout.read(&mut raw) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            total_bytes += n;
                            if !ready_sent {
                                ready_sent = true;
                                ready_tx.send(Ok(())).ok();
                            }
                            floats.clear();
                            let mut offset = 0usize;
                            if !carry.is_empty() {
                                let take = (frame_bytes - carry.len()).min(n);
                                carry.extend_from_slice(&raw[..take]);
                                offset = take;
                                if carry.len() == frame_bytes {
                                    push_pcm16_le_samples(&carry, &mut floats);
                                    carry.clear();
                                }
                            }
                            let rem = n - offset;
                            let aligned = rem - (rem % frame_bytes);
                            push_pcm16_le_samples(&raw[offset..offset + aligned], &mut floats);
                            if aligned < rem {
                                carry.extend_from_slice(&raw[offset + aligned..n]);
                            }
                            if !floats.is_empty() {
                                sink.push_f32(&floats);
                            }
                        }
                    }
                }
                kill_child(&w_child);
                // If this backend produced audio or was explicitly stopped, do not fall through.
                if total_bytes > 0 || shared.stop_flag.load(Ordering::Acquire) {
                    break;
                }
            }
            if !ready_sent {
                ready_tx
                    .send(Err("no Linux audio capture tool available (pw-record/parec/arecord)".to_owned()))
                    .ok();
            }
            shared.ended.store(true, Ordering::Release);
            if let Some(w) = &waker {
                w();
            }
        },
    )
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn push_pcm16_le_samples(bytes: &[u8], out: &mut Vec<f32>) {
    for pair in bytes.chunks_exact(2) {
        out.push(f32::from(i16::from_le_bytes([pair[0], pair[1]])) / 32768.0);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn kill_child(slot: &Mutex<Option<std::process::Child>>) {
    let taken = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut c) = taken {
        c.kill().ok();
        c.wait().ok();
    }
}
