//! Spawns and communicates with the standalone `opencode-office-engine --stdio` sidecar process.
//!
//! Uses binary-framed stdio (`office-protocol`) with a 10-second `Hello` handshake deadline, RAII
//! child cleanup on any early failure, lock-free `kill()`/`wait()`, and lossy non-UTF-8 stderr
//! capture. On Windows, assigns the child to a Job Object with `KILL_ON_JOB_CLOSE` and spawns with
//! `CREATE_NO_WINDOW`.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, BufWriter};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use office_protocol::{GpuLaneCapabilities, PROTOCOL_VERSION, Request, Response, read_frame, write_frame};

use super::installer::Fault;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) enum SidecarEvent {
    Message(Box<Response>, Vec<u8>),
    Exited { stderr: Option<String> },
}

pub(crate) struct Sidecar {
    requests: Sender<(Request, Option<Arc<[u8]>>)>,
    child: Arc<Mutex<Option<Child>>>,
    child_pid: u32,
    gpu_lane_caps: Option<GpuLaneCapabilities>,
    #[cfg(windows)]
    _job: Option<WinJob>,
}

/// Ensures a freshly spawned child is killed and reaped on any early-return error during `spawn()`.
struct SpawnGuard(Option<Child>);

impl SpawnGuard {
    fn disarm(&mut self) -> Option<Child> {
        self.0.take()
    }
}

impl Drop for SpawnGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            child.kill().ok();
            child.wait().ok();
        }
    }
}

impl Sidecar {
    pub(crate) fn spawn(bin: &Path, events: Sender<SidecarEvent>) -> Result<Self, Fault> {
        let mut cmd = Command::new(bin);
        cmd.arg("--stdio").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let spawned = cmd.spawn().map_err(|e| Fault::Launch(e.to_string()))?;
        let mut guard = SpawnGuard(Some(spawned));
        let child_ref = guard.0.as_mut().ok_or_else(|| Fault::Launch("child unavailable".to_owned()))?;
        let child_pid = child_ref.id();

        #[cfg(windows)]
        let job = WinJob::attach(child_ref);

        let stdin = child_ref.stdin.take().ok_or_else(|| Fault::Launch("stdin pipe unavailable".to_owned()))?;
        let stdout = child_ref.stdout.take().ok_or_else(|| Fault::Launch("stdout pipe unavailable".to_owned()))?;
        let stderr = child_ref.stderr.take();

        // Capture last 8 lines of stderr lossily so non-UTF-8 bytes never break the stderr pipe.
        let stderr_tail = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(8)));
        if let Some(err_pipe) = stderr {
            let tail = stderr_tail.clone();
            std::thread::Builder::new()
                .name("office-engine-stderr".into())
                .spawn(move || {
                    let mut reader = BufReader::new(err_pipe);
                    let mut buf = Vec::new();
                    loop {
                        buf.clear();
                        match reader.read_until(b'\n', &mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                if buf.last() == Some(&b'\n') {
                                    buf.pop();
                                }
                                while buf.last() == Some(&b'\r') {
                                    buf.pop();
                                }
                                let text = String::from_utf8_lossy(&buf).into_owned();
                                let evicted = {
                                    let lock = tail.lock();
                                    if let Ok(mut g) = lock {
                                        let old = if g.len() >= 8 { g.pop_front() } else { None };
                                        g.push_back(text);
                                        old
                                    } else {
                                        None
                                    }
                                };
                                drop(evicted);
                                if buf.capacity() > 8192 {
                                    buf.shrink_to(1024);
                                }
                            }
                        }
                    }
                })
                .ok();
        }

        // Disarm SpawnGuard into shared Mutex ONLY once stdout reader + stdin writer are live;
        // meanwhile read the initial Hello frame on the stdout thread with a bounded 10s deadline.
        let (hello_tx, hello_rx) = mpsc::channel::<Result<Option<Response>, String>>();
        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let reader_child = child_slot.clone();
        let reader_tail = stderr_tail.clone();

        std::thread::Builder::new()
            .name("office-engine-stdout".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let first = read_frame::<_, Response>(&mut reader)
                    .map(|opt| opt.map(|(resp, _)| resp))
                    .map_err(|e| format!("handshake read failed: {e}"));
                let ok = matches!(&first, Ok(Some(Response::Hello { protocol, .. })) if *protocol == PROTOCOL_VERSION);
                hello_tx.send(first).ok();
                if !ok {
                    return;
                }
                while let Ok(Some((resp, payload))) = read_frame::<_, Response>(&mut reader) {
                    if events.send(SidecarEvent::Message(Box::new(resp), payload)).is_err() {
                        return;
                    }
                }
                // Release mutex BEFORE calling wait() so quit()/shutdown() can never deadlock.
                let proc = reader_child.lock().ok().and_then(|mut g| g.take());
                if let Some(mut p) = proc {
                    p.kill().ok();
                    p.wait().ok();
                }
                events.send(SidecarEvent::Exited { stderr: drain_stderr(&reader_tail) }).ok();
            })
            .map_err(|e| Fault::Launch(e.to_string()))?;

        let gpu_lane_caps = match hello_rx.recv_timeout(HANDSHAKE_TIMEOUT) {
            Ok(Ok(Some(Response::Hello { protocol, gpu_lane, .. }))) if protocol == PROTOCOL_VERSION => gpu_lane,
            Ok(Ok(Some(Response::Hello { protocol, .. }))) => {
                return Err(Fault::ProtocolMismatch { expected: PROTOCOL_VERSION, got: protocol });
            }
            Ok(Ok(_)) => {
                return Err(Fault::Stopped { stderr: drain_stderr(&stderr_tail) });
            }
            Ok(Err(why)) => {
                return Err(Fault::Launch(why));
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(Fault::Launch("office engine timed out during startup handshake".to_owned()));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(Fault::Stopped { stderr: drain_stderr(&stderr_tail) });
            }
        };

        let (req_tx, req_rx) = mpsc::channel::<(Request, Option<Arc<[u8]>>)>();
        std::thread::Builder::new()
            .name("office-engine-stdin".into())
            .spawn(move || {
                let mut writer = BufWriter::new(stdin);
                while let Ok((req, payload)) = req_rx.recv() {
                    let bytes = payload.as_deref().unwrap_or(&[]);
                    match write_frame(&mut writer, &req, bytes) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                            opencode_kernel::diag_eprintln!("office: dropped oversized request to sidecar: {e}");
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| Fault::Launch(e.to_string()))?;

        let prev = {
            let lock = child_slot.lock();
            if let Ok(mut slot) = lock {
                std::mem::replace(&mut *slot, guard.disarm())
            } else {
                None
            }
        };
        drop(prev);

        Ok(Self {
            requests: req_tx,
            child: child_slot,
            child_pid,
            gpu_lane_caps,
            #[cfg(windows)]
            _job: job,
        })
    }

    pub(crate) fn pid(&self) -> u32 {
        self.child_pid
    }

    pub(crate) fn gpu_lane_caps(&self) -> Option<&GpuLaneCapabilities> {
        self.gpu_lane_caps.as_ref()
    }

    pub(crate) fn send(&self, req: Request, payload: Option<Arc<[u8]>>) -> bool {
        self.requests.send((req, payload)).is_ok()
    }

    pub(crate) fn shutdown(&self) {
        self.requests.send((Request::Shutdown, None)).ok();
        let proc = self.child.lock().ok().and_then(|mut g| g.take());
        if let Some(mut p) = proc {
            p.kill().ok();
            p.wait().ok();
        }
    }
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn drain_stderr(tail: &Mutex<VecDeque<String>>) -> Option<String> {
    let guard = tail.lock().ok()?;
    if guard.is_empty() {
        return None;
    }
    let cap = guard.iter().map(String::len).sum::<usize>() + guard.len().saturating_sub(1) * 3;
    let mut joined = String::with_capacity(cap);
    for (i, line) in guard.iter().enumerate() {
        if i > 0 {
            joined.push_str(" | ");
        }
        joined.push_str(line);
    }
    (!joined.is_empty()).then_some(joined)
}

#[cfg(windows)]
struct WinJob(windows::Win32::Foundation::HANDLE);

// SAFETY: A Windows Job Object handle is process-wide and safe to drop from any thread.
#[cfg(windows)]
#[allow(unsafe_code)]
unsafe impl Send for WinJob {}
// SAFETY: Handle is never mutated after creation.
#[cfg(windows)]
#[allow(unsafe_code)]
unsafe impl Sync for WinJob {}

#[cfg(windows)]
impl WinJob {
    #[allow(unsafe_code)]
    fn attach(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // SAFETY: Win32 Job Object creation with null security attributes and unnamed job;
        // wrapped immediately in `Self` so `Drop` closes the handle on any early return or unwind.
        let job = Self(unsafe { CreateJobObjectW(None, None) }.ok()?);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `job.0` is a live Job Object handle and `info` is valid for the passed size.
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .ok()?;
        let proc_handle = HANDLE(child.as_raw_handle());
        // SAFETY: `job.0` and `proc_handle` are both live OS handles.
        unsafe { AssignProcessToJobObject(job.0, proc_handle) }.ok()?;
        Some(job)
    }
}

#[cfg(windows)]
impl Drop for WinJob {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `CreateJobObjectW` and owned exclusively by this struct.
        unsafe {
            windows::Win32::Foundation::CloseHandle(self.0).ok();
        }
    }
}
