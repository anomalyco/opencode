//! Sidecar process startup helpers: CLI/launch-mode negotiation, socket binding, profile temp
//! isolation, and Windows job-object / high-resolution timer scoping.

pub mod launch_mode;

pub(crate) use launch_mode::{LaunchMode, StartupArgs, handle_early_probe};

use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Sender;

#[cfg(windows)]
use uds_windows::{UnixListener, UnixStream};

use crate::wire::HostMsg;

/// Binds the private host IPC socket and emits `"listening\n"` on stdout so the host connects
/// immediately while CEF finishes initializing.
pub(crate) fn bind_socket(sock_path: &Path) -> UnixListener {
    if let Some(parent) = sock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let _ = std::fs::remove_file(sock_path);
    let listener = UnixListener::bind(sock_path).expect("bind browser-engine unix socket");
    let mut out = std::io::stdout();
    let _ = out.write_all(b"listening\n");
    let _ = out.flush();
    listener
}

/// Redirects `TMP`/`TEMP` into `<profile>/Temp` while still single-threaded so Chromium and its
/// helpers keep all temporary files inside the profile root.
#[allow(unsafe_code)]
pub(crate) fn prepare_profile_temp(profile: &crate::profile::Profile) {
    let temp = profile.root.join("Temp");
    let _ = std::fs::remove_dir_all(&temp);
    let _ = std::fs::create_dir_all(&temp);
    // SAFETY: called single-threaded before any worker or CEF thread is spawned.
    unsafe {
        std::env::set_var("TMP", &temp);
        std::env::set_var("TEMP", &temp);
    }
}

/// Puts the engine in a job that ends every process in it when the engine's last handle to it
/// goes, that is when the engine exits however it exits: CEF's renderers, GPU and utility
/// processes never outlive it.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn end_children_with_engine() {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::OnceLock;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    // A static `OnceLock` never drops, keeping the assigned job handle open until process exit
    // (closing it after assignment would terminate the engine); if configuration or assignment
    // fails, the local `OwnedHandle` drops and closes the unused handle once.
    static JOB: OnceLock<Option<OwnedHandle>> = OnceLock::new();
    let _ = JOB.get_or_init(|| {
        // SAFETY: null security attributes and null name create a new anonymous job object
        // owned exclusively by this process.
        let raw = unsafe { CreateJobObjectW(None, windows::core::PCWSTR::null()) }.ok()?;
        if raw.is_invalid() || raw.0.is_null() {
            return None;
        }
        // SAFETY: `CreateJobObjectW` returned a non-null, non-invalid kernel handle with sole
        // ownership transferred into `OwnedHandle`.
        let job = unsafe { OwnedHandle::from_raw_handle(raw.0) };
        let handle = HANDLE(job.as_raw_handle());
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `handle` is a live job object handle owned by `job` and `limits` is valid for
        // `size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()` bytes.
        let set = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if set.is_err() {
            return None;
        }
        // SAFETY: `handle` is the configured job object and `GetCurrentProcess()` returns the
        // pseudo-handle for this process.
        let assigned = unsafe { AssignProcessToJobObject(handle, GetCurrentProcess()) };
        assigned.is_ok().then_some(job)
    });
}

/// Explicit state machine scoping Windows' 1 ms timer period (`timeBeginPeriod(1)`) to active
/// interaction, frame retries, and short pump intervals so idle tabs / laptops do not burn 1 kHz
/// timer interrupts. On startup it opts this windowless sidecar out of Windows 11's
/// `PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION` so active 1 ms requests are honored.
#[cfg(windows)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum HighResTimerState {
    #[default]
    Inactive,
    Active,
}

#[cfg(windows)]
enum HighResTimerEffect {
    Begin,
    End,
}

#[cfg(windows)]
impl HighResTimerState {
    fn step(&mut self, want_active: bool) -> Option<HighResTimerEffect> {
        match (*self, want_active) {
            (Self::Inactive, true) => {
                *self = Self::Active;
                Some(HighResTimerEffect::Begin)
            }
            (Self::Active, false) => {
                *self = Self::Inactive;
                Some(HighResTimerEffect::End)
            }
            _ => None,
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) struct HighResTimer(HighResTimerState);

#[cfg(windows)]
#[allow(unsafe_code)]
impl HighResTimer {
    pub(crate) fn new() -> Self {
        use windows::Win32::System::Threading::{
            GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
            ProcessPowerThrottling, SetProcessInformation,
        };
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        // SAFETY: plain Win32 call on this process handle and an owned `state` struct.
        unsafe {
            let _ = SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                (&raw const state).cast(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            );
        }
        Self(HighResTimerState::Inactive)
    }

    pub(crate) fn sync(&mut self, want_active: bool) {
        match self.0.step(want_active) {
            Some(HighResTimerEffect::Begin) => {
                // SAFETY: paired with `timeEndPeriod(1)` on transition to `Inactive` or `Drop`.
                if unsafe { windows::Win32::Media::timeBeginPeriod(1) } != 0 {
                    self.0 = HighResTimerState::Inactive;
                }
            }
            Some(HighResTimerEffect::End) => {
                // SAFETY: paired with the prior `timeBeginPeriod(1)` that entered `Active`.
                unsafe {
                    let _ = windows::Win32::Media::timeEndPeriod(1);
                }
            }
            None => {}
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
impl Drop for HighResTimer {
    fn drop(&mut self) {
        self.sync(false);
    }
}

/// Accepts the app's connections on a thread of its own (the last one is the app) and starts
/// reading each at once, so its first messages wait in the queue while CEF starts.
pub(crate) fn accept_connections(
    listener: UnixListener,
    events: Sender<crate::Event>,
    previews: Arc<crate::preview::PreviewRegistry>,
) {
    std::thread::Builder::new()
        .name("engine-sock-accept".into())
        .spawn(move || {
            for (id, stream) in (1u64..).zip(listener.incoming()) {
                let Ok(stream) = stream else { continue };
                let Ok(writer) = stream.try_clone() else { continue };
                if events.send(crate::Event::Connected { id, writer }).is_err() {
                    break;
                }
                read_messages(id, stream, events.clone(), Arc::clone(&previews));
            }
        })
        .expect("spawn engine-sock-accept");
}

/// Reads connection `id`'s messages on a thread of its own until it closes.
/// Routes preview data frames (`PreviewResponse{Head,Chunk,End}`) directly into `previews` so
/// streaming preview bytes NEVER enter the lossless control `events` channel.
fn read_messages(
    id: u64,
    stream: UnixStream,
    events: Sender<crate::Event>,
    previews: Arc<crate::preview::PreviewRegistry>,
) {
    let _ = std::thread::Builder::new().name("engine-sock-rx".into()).spawn(move || {
        // Hard cap on one NDJSON command line from the host (32 MiB accommodates large cookie
        // import batches and base64 preview chunks while stopping unbounded allocation).
        const MAX_WIRE_LINE_BYTES: usize = 32 * 1024 * 1024;
        let mut reader = BufReader::new(stream);
        let mut buf: Vec<u8> = Vec::new();
        'outer: loop {
            buf.clear();
            let mut oversized = false;
            loop {
                let Ok(avail) = reader.fill_buf() else { break 'outer };
                if avail.is_empty() {
                    if buf.is_empty() {
                        break 'outer;
                    }
                    break;
                }
                if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
                    if !oversized && buf.len() + pos <= MAX_WIRE_LINE_BYTES {
                        buf.extend_from_slice(&avail[..pos]);
                    } else {
                        oversized = true;
                    }
                    reader.consume(pos + 1);
                    break;
                }
                let n = avail.len();
                if !oversized && buf.len() + n <= MAX_WIRE_LINE_BYTES {
                    buf.extend_from_slice(avail);
                } else {
                    oversized = true;
                    buf.clear();
                }
                reader.consume(n);
            }
            if oversized || buf.is_empty() {
                continue;
            }
            let Ok(line) = std::str::from_utf8(&buf) else { continue };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<HostMsg>(line) else { continue };
            match msg {
                HostMsg::PreviewResponseHead { req_id, ok, status, mime, content_length, content_range } => {
                    previews.deliver_head(req_id, ok, status, &mime, content_length, content_range);
                }
                HostMsg::PreviewResponseChunk { req_id, data_b64 } => {
                    previews.deliver_chunk(req_id, &data_b64);
                }
                HostMsg::PreviewResponseEnd { req_id, ok } => {
                    previews.deliver_end(req_id, ok);
                }
                other => {
                    if events.send(crate::Event::Host(Box::new(other))).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = events.send(crate::Event::Disconnected { id });
    });
}
