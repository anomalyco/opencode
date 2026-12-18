//! Processes plugins start (`Process:Spawn`, `Process:RunAsync`), supervised by the host: each
//! runs with its window hidden, is killed when its plugin stops or reloads, and on Windows sits
//! in a job object that kills it when the app exits however it does (a crash included).
//!
//! The app's thread only queues a spawn on a serial `rune::task::queue` (borrowing a shared
//! task-pool worker only while starting a process, keeping zero idle supervisor threads at rest):
//! that worker starts the process and the threads that read its output and wait for it, so child
//! setup stays off the app's thread
//! (on Windows that runs every library's thread-attach code under the loader lock). Output and
//! the exit go to the sink the JS `Process` service passed, which wakes the window. A process
//! at rest costs the app's thread nothing.
//!
//! Each process's life is one explicit machine ([`Life`]) behind one lock that the app's thread
//! (a kill), the timeout thread and the supervisor's threads (start, exit) all step.
// Windows job objects and process handles; each block says what it relies on.
#![allow(unsafe_code)]

pub mod service;
mod worker;

use std::ops::ControlFlow;
use std::process::Child;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

/// Maximum buffered stdout/stderr output retained per `RunAsync`, `StderrFile`, or `Procs` inbox
/// (`16 MiB`, matching `websocket/native.rs`) so runaway child output cannot OOM the host.
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// Maximum UTF-8 bytes retained for a process exit error string (preserving exit delivery while
/// preventing unbounded heap growth).
pub(super) const MAX_EXIT_ERROR_BYTES: usize = 64 * 1024;

/// Largest valid UTF-8 char boundary in `s` at or before `index`.
pub(super) fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Truncates `text` in place to at most `max_bytes` UTF-8 bytes on a valid char boundary and
/// shrinks excess heap capacity when a much larger buffer was truncated.
pub(super) fn truncate_bounded(text: &mut String, max_bytes: usize) {
    if text.len() > max_bytes {
        let cut = floor_char_boundary(text, max_bytes);
        text.truncate(cut);
        text.shrink_to_fit();
    }
}

/// Appends as much of `chunk` into `dst` as fits within `max_bytes` total UTF-8 bytes on a valid
/// char boundary, dropping excess bytes once the budget is full.
pub(super) fn push_bounded(dst: &mut String, chunk: &str, max_bytes: usize) {
    let avail = max_bytes.saturating_sub(dst.len());
    if avail == 0 {
        return;
    }
    if chunk.len() <= avail {
        dst.push_str(chunk);
        return;
    }
    let cut = floor_char_boundary(chunk, avail);
    dst.push_str(&chunk[..cut]);
}

/// What a plugin asked to start.
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: String,
    pub stdin: Vec<u8>,
    pub keep_stdin: bool,
    pub timeout: Option<Duration>,
    /// How its output is encoded; `None` reads its first chunk to tell.
    pub encoding: Option<Encoding>,
    /// Stderr goes to a file, read back as it exits (Windows' OpenSSH never exits after writing
    /// to a stderr pipe once something failed).
    pub stderr_file: bool,
    /// When true, the child is detached from host job/process-group teardown and survives plugin
    /// disposal and app quit.
    pub detached: bool,
    /// When false (detached `Spawn`), stdout/stderr are connected to null so the child never
    /// receives SIGPIPE after the host exits.
    pub capture_output: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Bytes,
}

/// Why a process that ended was stopped, when it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    TimedOut,
    Killed,
}

/// One process's life. A stop's reason sticks: the first of a timeout and a kill wins.
enum Life {
    /// Queued on the supervisor, not started yet.
    Queued,
    /// Stopped before it started: the supervisor never starts it.
    Cancelled(End),
    Running(Killer),
    /// Asked to stop; it runs until its waiter sees it go.
    Stopping(End),
    /// Gone, and why it was stopped if it was. Nothing is left to kill.
    Exited(Option<End>),
}

enum LifeEvent {
    Started(Killer),
    Stop(End),
    Exited,
}

/// What a step asks for, done under the lock so the handle can't be reused meanwhile: kill it
/// (stopped while running, or started after a stop).
enum LifeEffect {
    Terminate(Killer),
}

impl Life {
    fn step(self, event: LifeEvent) -> (Life, Option<LifeEffect>) {
        match (self, event) {
            (Life::Queued, LifeEvent::Started(k)) => (Life::Running(k), None),
            (Life::Cancelled(end), LifeEvent::Started(k)) => (Life::Stopping(end), Some(LifeEffect::Terminate(k))),
            (Life::Queued, LifeEvent::Stop(end)) => (Life::Cancelled(end), None),
            (Life::Running(k), LifeEvent::Stop(end)) => (Life::Stopping(end), Some(LifeEffect::Terminate(k))),
            (Life::Running(_), LifeEvent::Exited) => (Life::Exited(None), None),
            (Life::Stopping(end), LifeEvent::Exited) | (Life::Cancelled(end), LifeEvent::Exited) => (Life::Exited(Some(end)), None),
            (Life::Queued, LifeEvent::Exited) => (Life::Exited(None), None),
            (life, _) => (life, None),
        }
    }

    fn running(&self) -> bool {
        !matches!(self, Life::Exited(_) | Life::Cancelled(_))
    }

    fn active(&self) -> bool {
        matches!(self, Life::Queued | Life::Running(_))
    }

    fn end(&self) -> Option<End> {
        match self {
            Life::Cancelled(end) | Life::Stopping(end) | Life::Exited(Some(end)) => Some(*end),
            _ => None,
        }
    }
}

/// What the supervisor's threads and the app's thread share about one process.
struct Ctl {
    life: Mutex<Life>,
    done: Condvar,
    stdin: Mutex<Option<Sender<Vec<u8>>>>,
}

impl Default for Ctl {
    fn default() -> Ctl {
        Ctl { life: Mutex::new(Life::Queued), done: Condvar::new(), stdin: Mutex::new(None) }
    }
}

/// Where a process's output and exit go.
type Sink = Arc<dyn Fn(Event) + Send + Sync>;

struct Job {
    spec: Spec,
    ctl: Arc<Ctl>,
    sink: Sink,
    detached_guard: DetachedSpawnGuard,
}

impl Job {
    fn send(&self, event: Event) {
        (self.sink)(event);
    }
}

/// A started process: write to it, kill it, ask whether it runs.
#[derive(Clone)]
pub struct Control(Arc<Ctl>);

impl Control {
    pub fn write(&self, bytes: &[u8], close: bool) -> bool {
        let (ok, dropped) = {
            let Ok(mut stdin) = self.0.stdin.lock() else { return false };
            // Lock order is strictly `stdin -> life` (never reversed), rejecting writes once
            // `LifeEvent::Stop` or `LifeEvent::Exited` fires (even while readers drain).
            let ok = self.0.is_active()
                && stdin.as_ref().is_some_and(|tx| tx.send(bytes.to_vec()).is_ok());
            let dropped = if close || !ok { stdin.take() } else { None };
            (ok, dropped)
        };
        drop(dropped);
        ok
    }

    pub fn kill(&self) {
        self.0.step(LifeEvent::Stop(End::Killed));
    }

    /// It hasn't exited (queued counts: it will run).
    pub fn running(&self) -> bool {
        self.0.life.lock().is_ok_and(|l| l.running())
    }

    /// Why it was stopped, once a kill or its timeout stopped it.
    pub fn end(&self) -> Option<End> {
        self.0.end()
    }
}

/// What a process sends its sink.
pub enum Event {
    Output { stream: u8, text: String },
    OutputBytes { stream: u8, bytes: Vec<u8> },
    Exit { code: Option<i64>, error: String },
}

fn pending_detached() -> &'static (Mutex<usize>, Condvar) {
    static PENDING: OnceLock<(Mutex<usize>, Condvar)> = OnceLock::new();
    PENDING.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

struct DetachedSpawnGuard(bool);

impl DetachedSpawnGuard {
    fn arm(detached: bool) -> Self {
        Self(detached)
    }

    fn finish(&mut self) {
        if std::mem::replace(&mut self.0, false) {
            let (lock, cv) = pending_detached();
            let notify = lock.lock().is_ok_and(|mut n| {
                *n = n.saturating_sub(1);
                *n == 0
            });
            if notify {
                cv.notify_all();
            }
        }
    }
}

impl Drop for DetachedSpawnGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Waits up to `timeout` for every queued detached `Process:Spawn` to finish `Command::spawn` on
/// the supervisor thread, so detached cleanup commands spawned in `App.BeforeQuit` /
/// `ctx.Disposing` are guaranteed to have launched before fast exit terminates the host.
pub fn flush_detached(timeout: Duration) {
    let (lock, cv) = pending_detached();
    let deadline = rune::time::Instant::now() + timeout;
    let Ok(mut n) = lock.lock() else { return };
    while *n > 0 {
        let now = rune::time::Instant::now();
        if now >= deadline {
            break;
        }
        let Ok((guard, _)) = cv.wait_timeout(n, deadline.saturating_duration_since(now)) else {
            break;
        };
        n = guard;
    }
}

/// Starts `spec` on the supervisor, as a plugin's process (window hidden, in the app's job unless
/// `spec.detached`); `sink` hears its output and exit on the supervisor's threads.
pub fn launch(spec: Spec, sink: impl Fn(Event) + Send + Sync + 'static) -> Control {
    let ctl = Arc::new(Ctl::default());
    let sink: Sink = Arc::new(sink);
    let detached_guard = DetachedSpawnGuard::arm(spec.detached);
    if spec.detached && let Ok(mut n) = pending_detached().0.lock() {
        *n += 1;
    }
    let job = Job { spec, ctl: ctl.clone(), sink: sink.clone(), detached_guard };
    #[cfg(not(target_arch = "wasm32"))]
    let sent = supervisor().send(job).is_ok();
    #[cfg(target_arch = "wasm32")]
    let sent = supervisor().lock().ok().is_some_and(|tx| tx.send(job).is_ok());
    if !sent {
        ctl.step(LifeEvent::Exited);
        sink(Event::Exit { code: None, error: "the process supervisor isn't running".into() });
    }
    Control(ctl)
}

#[cfg(not(target_arch = "wasm32"))]
fn supervisor() -> &'static rune::task::Queue<Job> {
    static QUEUE: OnceLock<rune::task::Queue<Job>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        rune::task::queue("plugin-processes", |job: Job| {
            worker::start(job);
            ControlFlow::Continue(())
        })
    })
}

/// On `wasm32`, `rune::task::Queue` wraps `!Sync` `mpsc::Sender`, so guard the static in a `Mutex`.
#[cfg(target_arch = "wasm32")]
fn supervisor() -> &'static Mutex<rune::task::Queue<Job>> {
    static QUEUE: OnceLock<Mutex<rune::task::Queue<Job>>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        Mutex::new(rune::task::queue("plugin-processes", |job: Job| {
            worker::start(job);
            ControlFlow::Continue(())
        }))
    })
}

/// Host-resolved command and base environment for a plugin's [`Spec`].
///
/// Returned by the resolver registered via [`set_resolver`]: `program` and `prefix_args` replace
/// `spec.program` (prefixing `spec.args`, e.g. for multi-token dev CLI commands or `.cmd` shims),
/// and `base_env`, when `Some`, replaces the inherited process environment before `spec.env`
/// overrides are applied.
pub struct Resolved {
    pub program: String,
    pub prefix_args: Vec<String>,
    pub base_env: Option<Vec<(String, String)>>,
}

type Resolver = Box<dyn Fn(&str) -> Option<Resolved> + Send + Sync>;

static RESOLVER: OnceLock<Resolver> = OnceLock::new();

/// Registers the host's process command and environment resolver, called on the supervisor thread
/// before each plugin process starts (e.g. mapping bare `"opencode"` to the app's bundled/staged
/// CLI and supplying the user's login-shell environment on Unix GUI launches).
pub fn set_resolver(resolver: impl Fn(&str) -> Option<Resolved> + Send + Sync + 'static) {
    RESOLVER.set(Box::new(resolver)).ok();
}

/// Initializes the lazy process-spawn queue (borrows a shared task-pool worker only while
/// starting a child process, keeping zero idle supervisor threads at rest).
pub fn warm() {
    let _ = supervisor();
}

impl Ctl {
    /// Steps the process's life, kills it under the lock when the step asks, and notifies any
    /// waiting timeout thread immediately when the process stops or exits.
    fn step(&self, event: LifeEvent) {
        let notify = {
            let Ok(mut life) = self.life.lock() else { return };
            let (next, effect) = std::mem::replace(&mut *life, Life::Queued).step(event);
            let finished = !next.active();
            *life = next;
            if let Some(LifeEffect::Terminate(k)) = effect {
                k.kill();
            }
            finished
        };
        if notify {
            self.done.notify_all();
        }
    }

    pub(super) fn is_active(&self) -> bool {
        self.life.lock().is_ok_and(|l| l.active())
    }

    /// Waits up to `after` until the process exits or is stopped; if it is still active when the
    /// deadline expires, stops it with [`End::TimedOut`]. Wakes immediately on `LifeEvent::Exited`
    /// or `LifeEvent::Stop` so timeout threads exit without sleeping out the full timeout.
    pub(super) fn wait_timeout(&self, after: Duration) {
        let deadline = rune::time::Instant::now() + after;
        let Ok(mut life) = self.life.lock() else { return };
        while life.active() {
            let now = rune::time::Instant::now();
            let rem = deadline.saturating_duration_since(now);
            if rem.is_zero() {
                break;
            }
            let Ok((guard, wait_res)) =
                self.done.wait_timeout_while(life, rem, |l| l.active())
            else {
                return;
            };
            life = guard;
            if wait_res.timed_out() {
                break;
            }
        }
        if life.active() {
            let (next, effect) =
                std::mem::replace(&mut *life, Life::Queued).step(LifeEvent::Stop(End::TimedOut));
            *life = next;
            if let Some(LifeEffect::Terminate(k)) = effect {
                k.kill();
            }
            drop(life);
            self.done.notify_all();
        }
    }

    fn end(&self) -> Option<End> {
        self.life.lock().ok().and_then(|l| l.end())
    }
}

/// Kills a process the waiter thread owns.
#[derive(Clone, Copy)]
struct Killer {
    #[cfg(windows)]
    handle: isize,
    #[cfg(unix)]
    pid: i32,
}

impl Killer {
    fn of(child: &Child) -> Killer {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            Killer { handle: child.as_raw_handle() as isize }
        }
        #[cfg(unix)]
        {
            Killer { pid: child.id() as i32 }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = child;
            Killer {}
        }
    }

    fn kill(&self) {
        #[cfg(windows)]
        // SAFETY: the waiter keeps the child, and so its handle, open while this is reachable.
        unsafe {
            windows_sys::Win32::System::Threading::TerminateProcess(self.handle as _, 1);
        }
        #[cfg(unix)]
        if self.pid > 0 {
            // SAFETY: `self.pid > 0` targets a single process (never 0 or a negative process group)
            // and `libc::kill` has no memory preconditions.
            unsafe {
                libc::kill(self.pid, libc::SIGTERM);
            }
        }
    }
}

/// A browser starts no processes: `Command::spawn` fails there, and nothing gets this far.
#[cfg(target_arch = "wasm32")]
mod platform {
    pub fn configure(_: &mut std::process::Command, _: bool) {}
    pub fn adopt(_: &std::process::Child) {}
}

#[cfg(windows)]
mod platform {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };

    /// No console window for a console program (`windowsHide`).
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    /// Isolate detached processes into their own process group so host console signals don't kill them.
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    pub fn configure(cmd: &mut Command, detached: bool) {
        let flags = if detached { CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP } else { CREATE_NO_WINDOW };
        cmd.creation_flags(flags);
    }

    /// The job every plugin process joins: closing it, as the app's exit does, kills them all.
    fn job() -> Option<RawHandle> {
        // A static `OnceLock` never drops, keeping a configured job handle open until process exit;
        // if configuration fails (or unwinds), the local `OwnedHandle` drops and closes it once.
        static JOB: OnceLock<Option<OwnedHandle>> = OnceLock::new();
        JOB.get_or_init(|| {
            // SAFETY: null security attributes and null name create a new anonymous job object
            // owned exclusively by this process.
            let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if raw.is_null() || raw == INVALID_HANDLE_VALUE {
                return None;
            }
            // SAFETY: `CreateJobObjectW` returned a non-null, non-invalid kernel handle with sole
            // ownership transferred into `OwnedHandle`.
            let job = unsafe { OwnedHandle::from_raw_handle(raw) };
            // SAFETY: `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is a Win32 POD struct whose all-zero
            // bit pattern is valid.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
            // SAFETY: `job` is a live job object handle owned here and `info` is valid for `size`
            // bytes matching `JobObjectExtendedLimitInformation`.
            let configured = unsafe {
                SetInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    size,
                ) != 0
            };
            configured.then_some(job)
        })
        .as_ref()
        .map(OwnedHandle::as_raw_handle)
    }

    pub fn adopt(child: &Child) {
        if let Some(job) = job() {
            // SAFETY: `job` lives in `JOB` for the process lifetime and `child` keeps its process
            // handle open across the call; a process already in a job that forbids nesting stays
            // out of ours.
            unsafe { AssignProcessToJobObject(job, child.as_raw_handle()) };
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    pub fn configure(cmd: &mut Command, detached: bool) {
        if detached {
            cmd.process_group(0);
        }
    }

    pub fn adopt(_: &Child) {}
}
