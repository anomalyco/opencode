//! Sidecar process startup helpers: CLI/launch-mode negotiation, socket binding, profile temp
//! isolation, and Windows job-object / high-resolution timer scoping.

pub mod launch_mode;

pub(crate) use launch_mode::{LaunchMode, StartupArgs, handle_early_probe};

#[cfg(not(unix))]
use std::io::{BufRead, BufReader};
use std::io::Write;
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
    #[cfg(unix)]
    let queued_grant_fds = crate::cpu_transport::QueuedGrantFds::new();
    std::thread::Builder::new()
        .name("engine-sock-accept".into())
        .spawn(move || {
            for (id, stream) in (1u64..).zip(listener.incoming()) {
                let Ok(stream) = stream else { continue };
                let Ok(writer) = stream.try_clone() else { continue };
                if events.send(crate::Event::Connected { id, writer }).is_err() {
                    break;
                }
                read_messages(
                    id,
                    stream,
                    events.clone(),
                    Arc::clone(&previews),
                    #[cfg(unix)]
                    Arc::clone(&queued_grant_fds),
                );
            }
        })
        .expect("spawn engine-sock-accept");
}

/// Bounded (`<= 32 MiB`) Unix NDJSON line reader that captures `SCM_RIGHTS` descriptors attached
/// to `HostMsg::CpuShmGrant` lines without leaking any descriptor on errors or oversized lines.
#[cfg(unix)]
struct UnixFdLineReader {
    stream: UnixStream,
    buf: Vec<u8>,
    start: usize,
    scanned: usize,
    base: u64,
    fds: std::collections::VecDeque<(std::ops::Range<u64>, Vec<std::os::fd::OwnedFd>)>,
}

#[cfg(unix)]
impl UnixFdLineReader {
    const READ_CHUNK: usize = 64 * 1024;
    const MAX_WIRE_LINE_BYTES: usize = 32 * 1024 * 1024;
    /// Hard cap on total accumulated unread `SCM_RIGHTS` descriptors awaiting a line.
    const MAX_PENDING_FDS: usize = 8;

    fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            buf: Vec::new(),
            start: 0,
            scanned: 0,
            base: 0,
            fds: std::collections::VecDeque::new(),
        }
    }

    fn read_line(&mut self) -> std::io::Result<Option<(&[u8], u64)>> {
        loop {
            let mut oversized = false;
            let end = loop {
                if let Some(pos) = self.buf[self.scanned..].iter().position(|&b| b == b'\n') {
                    let end = self.scanned + pos + 1;
                    if end - self.start > Self::MAX_WIRE_LINE_BYTES {
                        oversized = true;
                    }
                    break end;
                }
                self.scanned = self.buf.len();
                if self.start > 0 {
                    if self.start == self.buf.len() {
                        self.buf.clear();
                        if self.buf.capacity() > 256 * 1024 {
                            self.buf.shrink_to(Self::READ_CHUNK);
                        }
                    } else {
                        self.buf.drain(..self.start);
                    }
                    self.base = self.base.saturating_add(self.start as u64);
                    self.scanned -= self.start;
                    self.start = 0;
                }
                if self.buf.len() > Self::MAX_WIRE_LINE_BYTES {
                    oversized = true;
                    let drop_len = self.buf.len();
                    self.buf.clear();
                    self.base = self.base.saturating_add(drop_len as u64);
                    self.scanned = 0;
                    while self.fds.front().is_some_and(|(range, _)| range.end <= self.base) {
                        self.fds.pop_front();
                    }
                }
                if self.recv()? == 0 {
                    if self.start == self.buf.len() {
                        return Ok(None);
                    }
                    break self.buf.len();
                }
            };
            let at = self.base.saturating_add(self.start as u64);
            while self.fds.front().is_some_and(|(range, _)| range.end <= at) {
                self.fds.pop_front();
            }
            let start = self.start;
            self.start = end;
            self.scanned = end;
            if oversized {
                continue;
            }
            return Ok(Some((&self.buf[start..end], at)));
        }
    }

    fn take_fds(&mut self, at: u64) -> Vec<std::os::fd::OwnedFd> {
        match self.fds.iter().position(|(range, _)| range.contains(&at)) {
            Some(i) => self.fds.remove(i).map(|(_, fds)| fds).unwrap_or_default(),
            None => Vec::new(),
        }
    }

    #[allow(unsafe_code)]
    fn recv(&mut self) -> std::io::Result<usize> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        self.buf.reserve(Self::READ_CHUNK);
        let len = self.buf.len();
        let at = self.base.saturating_add(len as u64);
        let spare = self.buf.capacity() - len;
        // SAFETY: `len` is within `self.buf`'s allocation; `spare` bytes follow it.
        let mut iov = libc::iovec {
            iov_base: unsafe { self.buf.as_mut_ptr().add(len) }.cast(),
            iov_len: spare,
        };
        // SAFETY: `CMSG_SPACE` is a pure size calculation.
        let space = unsafe { libc::CMSG_SPACE((Self::MAX_PENDING_FDS * std::mem::size_of::<i32>()) as u32) } as usize;
        let mut ctrl = vec![0u64; space.div_ceil(8)];
        // SAFETY: zeroed `msghdr` is valid before setting its pointers.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        #[cfg(target_os = "linux")]
        let flags = libc::MSG_CMSG_CLOEXEC;
        #[cfg(not(target_os = "linux"))]
        let flags = 0;
        let n = loop {
            msg.msg_control = ctrl.as_mut_ptr().cast();
            msg.msg_controllen = space as _;
            msg.msg_flags = 0;
            // SAFETY: `iov` and `ctrl` are valid writable buffers outliving `recvmsg`.
            let n = unsafe { libc::recvmsg(self.stream.as_raw_fd(), &mut msg, flags) };
            if n >= 0 {
                break (n as usize).min(spare);
            }
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e);
            }
        };
        // SAFETY: `recvmsg` initialized `n <= spare` bytes starting at `len`.
        unsafe { self.buf.set_len(len + n) };
        let mut received = Vec::new();
        // SAFETY: traverses kernel-filled `cmsghdr` entries inside `ctrl`; wraps every valid fd
        // immediately in `OwnedFd` so no descriptor can leak on truncation or drop.
        unsafe {
            let mut hdr = libc::CMSG_FIRSTHDR(&msg);
            while !hdr.is_null() {
                if (*hdr).cmsg_level == libc::SOL_SOCKET && (*hdr).cmsg_type == libc::SCM_RIGHTS {
                    let data = libc::CMSG_DATA(hdr).cast::<i32>();
                    let count = ((*hdr).cmsg_len as usize)
                        .saturating_sub(libc::CMSG_LEN(0) as usize)
                        / std::mem::size_of::<i32>();
                    for i in 0..count {
                        let raw_fd = data.add(i).read_unaligned();
                        if raw_fd >= 0 {
                            #[cfg(not(target_os = "linux"))]
                            {
                                let _ = libc::fcntl(raw_fd, libc::F_SETFD, libc::FD_CLOEXEC);
                            }
                            let owned = OwnedFd::from_raw_fd(raw_fd);
                            if received.len() < Self::MAX_PENDING_FDS {
                                received.push(owned);
                            }
                        }
                    }
                }
                hdr = libc::CMSG_NXTHDR(&msg, hdr);
            }
        }
        let pending_total: usize = self.fds.iter().map(|(_, fds)| fds.len()).sum();
        if !received.is_empty()
            && (msg.msg_flags & libc::MSG_CTRUNC) == 0
            && pending_total.saturating_add(received.len()) <= Self::MAX_PENDING_FDS
        {
            self.fds.push_back((at..at.saturating_add(n as u64), received));
        }
        Ok(n)
    }
}

fn dispatch_host_msg(
    conn_id: u64,
    msg: HostMsg,
    #[cfg(unix)] fds: Vec<std::os::fd::OwnedFd>,
    #[cfg(unix)] queued_grant_fds: &Arc<crate::cpu_transport::QueuedGrantFds>,
    events: &Sender<crate::Event>,
    previews: &Arc<crate::preview::PreviewRegistry>,
) -> bool {
    match msg {
        HostMsg::PreviewResponseHead { req_id, ok, status, mime, content_length, content_range } => {
            previews.deliver_head(req_id, ok, status, &mime, content_length, content_range);
            true
        }
        HostMsg::PreviewResponseChunk { req_id, data_b64 } => {
            previews.deliver_chunk(req_id, &data_b64);
            true
        }
        HostMsg::PreviewResponseEnd { req_id, ok } => {
            previews.deliver_end(req_id, ok);
            true
        }
        HostMsg::CpuShmGrant {
            tab_id,
            request_id,
            generation,
            width,
            height,
            stride,
            slots,
            format,
            handles,
        } => {
            #[cfg(unix)]
            let _ = handles;
            // Windows: pass raw wire integers un-owned; `TabCpuShm::on_grant` validates
            // grant structure, request id, and handle validity BEFORE closing or mapping.
            // Unix: store `OwnedFd`s in `queued_grant_fds` (superseding older grants per tab
            // and capping total queued FDs at `MAX_QUEUED_GRANT_FDS = 16`).
            let payload = crate::cpu_transport::ShmGrantPayload {
                tab_id,
                request_id,
                generation,
                width,
                height,
                stride,
                slots,
                format,
                #[cfg(windows)]
                raw_handles: handles,
                #[cfg(unix)]
                fds: queued_grant_fds.insert(conn_id, tab_id, fds),
            };
            events.send(crate::Event::CpuShmGrant { id: conn_id, grant: payload }).is_ok()
        }
        other => events.send(crate::Event::Host { id: conn_id, msg: Box::new(other) }).is_ok(),
    }
}

/// Reads connection `id`'s messages on a thread of its own until it closes.
/// Routes preview data frames (`PreviewResponse{Head,Chunk,End}`) directly into `previews` so
/// streaming preview bytes NEVER enter the lossless control `events` channel.
fn read_messages(
    id: u64,
    stream: UnixStream,
    events: Sender<crate::Event>,
    previews: Arc<crate::preview::PreviewRegistry>,
    #[cfg(unix)] queued_grant_fds: Arc<crate::cpu_transport::QueuedGrantFds>,
) {
    let _ = std::thread::Builder::new().name("engine-sock-rx".into()).spawn(move || {
        #[cfg(unix)]
        {
            let mut reader = UnixFdLineReader::new(stream);
            loop {
                let (msg, at) = {
                    let Ok(Some((raw_line, at))) = reader.read_line() else { break };
                    let Ok(line) = std::str::from_utf8(raw_line) else { continue };
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<HostMsg>(trimmed) else { continue };
                    (msg, at)
                };
                let fds = if matches!(msg, HostMsg::CpuShmGrant { .. }) {
                    reader.take_fds(at)
                } else {
                    Vec::new()
                };
                if !dispatch_host_msg(id, msg, fds, &queued_grant_fds, &events, &previews) {
                    queued_grant_fds.clear_conn(id);
                    return;
                }
            }
            queued_grant_fds.clear_conn(id);
        }
        #[cfg(not(unix))]
        {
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
                if !dispatch_host_msg(id, msg, &events, &previews) {
                    return;
                }
            }
        }
        let _ = events.send(crate::Event::Disconnected { id });
    });
}
