//! OS-specific sidecar process-tree management, Windows Job Objects, and PID-reuse-safe killing.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};

/// The engine's main thread: of its threads, the one created first (with the process).
#[cfg(windows)]
pub(super) fn main_thread(pid: u32) -> Option<HANDLE> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows::Win32::System::Threading::{
        GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SYNCHRONIZE,
    };
    // SAFETY: the snapshot and every thread handle but the one returned are closed here;
    // `entry` and the times are ours to fill.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).ok()?;
        let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut first: Option<(u64, HANDLE)> = None;
        let mut more = Thread32First(snap, &mut entry).is_ok();
        while more {
            if entry.th32OwnerProcessID == pid
                && let Ok(thread) = OpenThread(
                    THREAD_SYNCHRONIZE | THREAD_QUERY_LIMITED_INFORMATION,
                    false,
                    entry.th32ThreadID,
                )
            {
                let (mut created, mut a, mut b, mut c) =
                    (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
                let at = GetThreadTimes(thread, &mut created, &mut a, &mut b, &mut c)
                    .map(|_| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime));
                match (at, first) {
                    (Ok(at), Some((best, old))) if at < best => {
                        CloseHandle(old).ok();
                        first = Some((at, thread));
                    }
                    (Ok(at), None) => first = Some((at, thread)),
                    _ => {
                        CloseHandle(thread).ok();
                    }
                }
            }
            more = Thread32Next(snap, &mut entry).is_ok();
        }
        CloseHandle(snap).ok();
        first.map(|(_, thread)| thread)
    }
}

#[cfg(windows)]
/// Waits for the thread's end and returns its exit code (the process's, for its main thread).
pub(super) fn wait(thread: HANDLE) -> Option<u32> {
    use windows::Win32::System::Threading::{GetExitCodeThread, INFINITE, WaitForSingleObject};
    // SAFETY: `thread` is ours until it's closed here; `code` is ours to fill.
    unsafe {
        WaitForSingleObject(thread, INFINITE);
        let mut code = 0u32;
        let got = GetExitCodeThread(thread, &mut code).is_ok();
        CloseHandle(thread).ok();
        got.then_some(code)
    }
}

/// Whether commit memory is short now: under 512 MB left on the computer, or this process's
/// job has reached its commit limit.
#[cfg(windows)]
pub(super) fn commit_short() -> bool {
    use windows::Win32::System::JobObjects::{
        JOB_OBJECT_LIMIT_JOB_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, QueryInformationJobObject,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: both structures are ours to fill, with their sizes given.
    unsafe {
        let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if GlobalMemoryStatusEx(&mut status).is_ok() && status.ullAvailPageFile < 512 << 20 {
            return true;
        }
        let mut job = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        QueryInformationJobObject(None, JobObjectExtendedLimitInformation, (&raw mut job).cast(), size, None).is_ok()
            && job.BasicLimitInformation.LimitFlags.0 & JOB_OBJECT_LIMIT_JOB_MEMORY.0 != 0
            && job.PeakJobMemoryUsed.saturating_add(64 << 20) >= job.JobMemoryLimit
    }
}

#[cfg(windows)]
struct WinJob(HANDLE);

// SAFETY: A Windows Job Object handle is process-wide and safe to terminate or close from any thread.
#[cfg(windows)]
unsafe impl Send for WinJob {}
// SAFETY: The raw kernel handle inside `WinJob` is never mutated after creation.
#[cfg(windows)]
unsafe impl Sync for WinJob {}

/// Resumes threads of a `CREATE_SUSPENDED` child process after Job Object assignment.
#[cfg(windows)]
pub(super) fn resume_threads(pid: u32) -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
    // SAFETY: `snap` and every opened thread handle are closed before returning; `entry` is
    // owned by this function with `dwSize` initialized.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else {
            return false;
        };
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut resumed = false;
        let mut more = Thread32First(snap, &mut entry).is_ok();
        while more {
            if entry.th32OwnerProcessID == pid
                && let Ok(thread) = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID)
            {
                if ResumeThread(thread) != u32::MAX {
                    resumed = true;
                }
                CloseHandle(thread).ok();
            }
            more = Thread32Next(snap, &mut entry).is_ok();
        }
        CloseHandle(snap).ok();
        resumed
    }
}

/// Waits for `child`'s process handle to signal exit without closing it, keeping `child.id()`
/// reserved by the OS until `drop(child)`.
#[cfg(windows)]
pub(super) fn wait_process_handle(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    // SAFETY: `child` owns a live process handle for the duration of this call.
    unsafe {
        WaitForSingleObject(HANDLE(child.as_raw_handle()), INFINITE);
    }
}

/// Blocks until child `pid` has exited WITHOUT reaping it (`WNOWAIT`), keeping its PID
/// reserved by the kernel until the caller clears recorded PIDs and calls `Child::wait`.
#[cfg(unix)]
pub(super) fn wait_unreaped(pid: u32) {
    loop {
        // SAFETY: `siginfo_t` is a C POD struct filled by `waitid`; `P_PID` with
        // `WEXITED | WNOWAIT` only observes our own child process without reaping it.
        let rc = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(libc::P_PID, libc::id_t::from(pid), &mut info, libc::WEXITED | libc::WNOWAIT)
        };
        if rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return;
        }
    }
}

#[cfg(windows)]
impl WinJob {
    fn attach(child: &std::process::Child) -> Result<Self, String> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        // SAFETY: null security attributes and null name create a new anonymous job object;
        // wrapping immediately in `Self` ensures `CloseHandle` runs on any early return.
        let raw = match unsafe { CreateJobObjectW(None, None) } {
            Ok(h) if !h.is_invalid() && !h.0.is_null() => h,
            Ok(_) => return Err("CreateJobObjectW returned invalid handle".to_owned()),
            Err(e) => return Err(format!("CreateJobObjectW failed: {e}")),
        };
        let job = Self(raw);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `job.0` is a live Job Object handle and `info` is valid for its byte size.
        if let Err(e) = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } {
            return Err(format!("SetInformationJobObject failed: {e}"));
        }
        let proc_handle = HANDLE(child.as_raw_handle());
        // SAFETY: `job.0` and `proc_handle` are both live OS handles; `job` is dropped
        // (closing `job.0`) on error so the caller can terminate the suspended child.
        if let Err(e) = unsafe { AssignProcessToJobObject(job.0, proc_handle) } {
            return Err(format!("AssignProcessToJobObject failed: {e}"));
        }
        Ok(job)
    }

    fn terminate(&self) -> bool {
        use windows::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: `self.0` is a live Job Object handle owned by `self`.
        unsafe { TerminateJobObject(self.0, 1) }.is_ok()
    }
}

#[cfg(windows)]
impl Drop for WinJob {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `CreateJobObjectW` and owned exclusively by `self`.
        unsafe {
            CloseHandle(self.0).ok();
        }
    }
}

/// Process-unique monotonic handle identifying one spawned sidecar instance so shutdown and
/// hung-kill paths never re-look up a numeric PID that could have been recycled by a newer child.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SidecarId(u64);

static NEXT_SIDECAR_ID: AtomicU64 = AtomicU64::new(1);

type ExitSignal = Arc<(Mutex<bool>, Condvar)>;

struct LiveEntry {
    #[cfg(unix)]
    pid: u32,
    exited: ExitSignal,
    #[cfg(windows)]
    job: Arc<WinJob>,
}

fn live_procs() -> &'static Mutex<HashMap<SidecarId, LiveEntry>> {
    static LIVE: OnceLock<Mutex<HashMap<SidecarId, LiveEntry>>> = OnceLock::new();
    LIVE.get_or_init(Default::default)
}

fn signal_exit(exited: &ExitSignal) {
    let (lock, cvar) = &**exited;
    let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if !*done {
        *done = true;
        cvar.notify_all();
    }
}

fn wait_exit_signal(exited: &ExitSignal, timeout: Duration) -> bool {
    let (lock, cvar) = &**exited;
    let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if *guard || timeout.is_zero() {
        return *guard;
    }
    let (done, _) = cvar
        .wait_timeout_while(guard, timeout, |exited| !*exited)
        .unwrap_or_else(PoisonError::into_inner);
    *done
}

#[cfg(unix)]
fn kill_unix_raw(pid: u32) {
    if let Ok(pid) = libc::pid_t::try_from(pid) && pid > 0 {
        // SAFETY: `engine_command` spawns every sidecar in its own process group (`pgid == pid`)
        // via `CommandExt::process_group(0)`. When `pid > 1`, `-pid <= -2` (never `0` or `-1`),
        // targeting only that process group; `libc::kill` has no memory preconditions. Signal
        // `pid` directly as well in case the child changed groups.
        unsafe {
            if pid > 1 {
                libc::kill(-pid, libc::SIGKILL);
            }
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

/// Owns the spawned engine's OS process-tree handle (Windows Job Object with
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` / Unix process group) and live-instance registration so
/// signals can never target a recycled PID and exit waiters wake immediately once reaped.
pub(super) struct ChildGroup {
    id: SidecarId,
    #[cfg(unix)]
    pid: u32,
    registered: bool,
    exited: ExitSignal,
    #[cfg(windows)]
    job: Option<Arc<WinJob>>,
}

impl ChildGroup {
    pub(super) fn attach(child: &std::process::Child) -> Result<Self, String> {
        #[cfg(unix)]
        let pid = child.id();
        let id = SidecarId(NEXT_SIDECAR_ID.fetch_add(1, Ordering::Relaxed));
        let exited = Arc::new((Mutex::new(false), Condvar::new()));
        #[cfg(windows)]
        let job = Arc::new(WinJob::attach(child)?);
        let entry = LiveEntry {
            #[cfg(unix)]
            pid,
            exited: exited.clone(),
            #[cfg(windows)]
            job: job.clone(),
        };
        live_procs().lock().unwrap_or_else(PoisonError::into_inner).insert(id, entry);
        Ok(Self {
            id,
            #[cfg(unix)]
            pid,
            registered: true,
            exited,
            #[cfg(windows)]
            job: Some(job),
        })
    }

    pub(super) fn id(&self) -> SidecarId {
        self.id
    }

    /// Removes `self.id` from `live_procs()` before `child` is reaped/dropped so no
    /// concurrent kill/shutdown can signal a recycled PID.
    pub(super) fn unregister_before_reap(&mut self) {
        if self.registered {
            self.registered = false;
            let removed = live_procs().lock().unwrap_or_else(PoisonError::into_inner).remove(&self.id);
            drop(removed);
        }
    }

    /// Kills the child process tree while `self` is still unreaped, unregisters `self.id`,
    /// reaps `child` cleanly (no zombie), and notifies exit waiters.
    pub(super) fn terminate_and_reap(mut self, mut child: std::process::Child) {
        let removed = {
            let mut map = live_procs().lock().unwrap_or_else(PoisonError::into_inner);
            #[cfg(windows)]
            {
                let terminated = self.job.take().is_some_and(|j| j.terminate());
                if !terminated {
                    child.kill().ok();
                }
            }
            #[cfg(unix)]
            {
                kill_unix_raw(self.pid);
                child.kill().ok();
            }
            if self.registered {
                self.registered = false;
                map.remove(&self.id)
            } else {
                None
            }
        };
        drop(removed);
        super::proc::reap_killed(child);
        signal_exit(&self.exited);
    }

    /// Releases OS group resources after `child` has been reaped and notifies exit waiters.
    pub(super) fn finish(mut self) {
        self.unregister_before_reap();
        #[cfg(windows)]
        drop(self.job.take());
        signal_exit(&self.exited);
    }
}

impl Drop for ChildGroup {
    fn drop(&mut self) {
        self.unregister_before_reap();
        #[cfg(windows)]
        drop(self.job.take());
        signal_exit(&self.exited);
    }
}

/// Signals sidecar instance `id` (and its process tree) ONLY while that exact instance is still
/// registered in `live_procs()` under the same mutex that `unregister_before_reap` clears before
/// reaping — never by re-looking up a numeric PID.
fn kill_live(id: SidecarId) -> Option<ExitSignal> {
    let map = live_procs().lock().unwrap_or_else(PoisonError::into_inner);
    let entry = map.get(&id)?;
    let exited = entry.exited.clone();
    #[cfg(windows)]
    let _ = entry.job.terminate();
    #[cfg(unix)]
    kill_unix_raw(entry.pid);
    Some(exited)
}

pub(super) fn kill(id: SidecarId) {
    let _ = kill_live(id);
}

pub(super) fn wait_exit_or_kill(id: SidecarId, graceful_wait: Duration) {
    let exited = {
        let map = live_procs().lock().unwrap_or_else(PoisonError::into_inner);
        map.get(&id).map(|e| e.exited.clone())
    };
    let Some(exited) = exited else {
        return;
    };
    if !graceful_wait.is_zero() && wait_exit_signal(&exited, graceful_wait) {
        return;
    }
    if let Some(exited) = kill_live(id) {
        const REAP_WAIT: Duration = Duration::from_millis(50);
        let _ = wait_exit_signal(&exited, REAP_WAIT);
    }
}
