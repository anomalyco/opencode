//! Direct `posix_spawn` launch + 2-stage `'M'`/`'R'` readiness-pipe watchdog and fast BSD stale
//! sibling cleanup for macOS update handoff.
//!
//! Avoids AppKit / Launch Services XPC on the critical path (~160 ms saved vs `LSRegisterURL` +
//! `NSWorkspace`):
//! - Scans and terminates any stale sibling of the app's main executable via `proc_listpids` +
//!   `proc_pidpath` (< 0.3 ms pure BSD syscall, zero AppKit XPC, never touching `opencode-cli`).
//! - Launches the swapped canonical bundle executable directly via `posix_spawn` with
//!   `POSIX_SPAWN_SETSID | POSIX_SPAWN_CLOEXEC_DEFAULT | POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK`,
//!   `QOS_CLASS_USER_INTERACTIVE`, and `responsibility_spawnattrs_setdisclaim` (disclaiming the
//!   short-lived helper's TCC responsibility so the replacement app owns its own permissions).
//! - Watches the replacement via one `kqueue` (`EVFILT_READ` on fd 3 + `EVFILT_PROC NOTE_EXIT`)
//!   with a 5 s deadline: `'M'` confirms `main` entered, `'R'` confirms Frame 1 presented.

#![allow(unsafe_code)]

use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

use super::ls_fallback::normalize_bundle_path;

/// `<sys/spawn.h>`: `#define POSIX_SPAWN_SETSID 0x0400` (omitted from `libc 0.2`).
const POSIX_SPAWN_SETSID: libc::c_short = 0x0400;
/// `<libproc.h>`: `#define PROC_ALL_PIDS 1` (omitted from `libc 0.2`).
const PROC_ALL_PIDS: u32 = 1;
/// Inherited readiness pipe write fd inside the replacement app (`OPENCODE_UPDATE_READY_FD=3`).
const READY_CHILD_FD: libc::c_int = 3;
const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(5);
const SIBLING_EXIT_TIMEOUT: Duration = Duration::from_millis(250);

unsafe extern "C" {
    fn posix_spawn_file_actions_addchdir_np(
        file_actions: *mut libc::posix_spawn_file_actions_t,
        path: *const libc::c_char,
    ) -> libc::c_int;
}

type ResponsibilitySetDisclaimFn =
    unsafe extern "C" fn(*mut libc::posix_spawnattr_t, libc::c_int) -> libc::c_int;

pub(super) struct SpawnPlan<'a> {
    pub(super) dest: &'a Path,
    pub(super) exe_rel: &'a Path,
    pub(super) args: &'a [OsString],
    pub(super) wait_pid: u32,
    pub(super) no_activate: bool,
    pub(super) warmed: bool,
}

pub(super) enum WatchdogOutcome {
    Ready { pid: i32 },
    FailedBeforeMain(String),
    FailedBeforeFirstFrame(String),
}

struct SpawnAttr(libc::posix_spawnattr_t);

impl SpawnAttr {
    fn new() -> io::Result<Self> {
        let mut raw: libc::posix_spawnattr_t = std::ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer for `posix_spawnattr_init`.
        let rc = unsafe { libc::posix_spawnattr_init(&mut raw) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        Ok(Self(raw))
    }
}

impl Drop for SpawnAttr {
    fn drop(&mut self) {
        // SAFETY: `self.0` was initialized by `posix_spawnattr_init` and destroyed once here.
        unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
    }
}

struct SpawnActions(libc::posix_spawn_file_actions_t);

impl SpawnActions {
    fn new() -> io::Result<Self> {
        let mut raw: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer for `posix_spawn_file_actions_init`.
        let rc = unsafe { libc::posix_spawn_file_actions_init(&mut raw) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        Ok(Self(raw))
    }
}

impl Drop for SpawnActions {
    fn drop(&mut self) {
        // SAFETY: `self.0` was initialized by `posix_spawn_file_actions_init` and destroyed once here.
        unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
    }
}

/// Pure-BSD (< 0.3 ms, zero AppKit XPC) scan for stale sibling app processes whose executable is
/// either the newly swapped `dest/<exe_rel>` or the displaced `old_bundle/<exe_rel>`. Never
/// touches `Contents/Resources/opencode-cli` (the persistent background server).
pub(super) fn terminate_stale_siblings(
    wait_pid: u32,
    dest: &Path,
    old_bundle: &Path,
    exe_rel: &Path,
) -> usize {
    // SAFETY: `proc_listpids` with null buffer returns the required byte capacity.
    let needed = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return 0;
    }
    let cap = (needed as usize / size_of::<libc::pid_t>()) + 64;
    let mut pids = vec![0 as libc::pid_t; cap];
    let buf_bytes = (pids.len() * size_of::<libc::pid_t>()) as libc::c_int;
    // SAFETY: `pids` is writable for `buf_bytes` bytes.
    let filled = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, pids.as_mut_ptr().cast(), buf_bytes) };
    if filled <= 0 {
        return 0;
    }
    let count = (filled as usize / size_of::<libc::pid_t>()).min(pids.len());
    let self_pid = std::process::id() as libc::pid_t;
    let dest_exe = normalize_bundle_path(&dest.join(exe_rel));
    let old_exe = normalize_bundle_path(&old_bundle.join(exe_rel));
    let mut path_buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let mut siblings = Vec::new();

    for &pid in &pids[..count] {
        if pid <= 0 || pid == self_pid || (wait_pid != 0 && pid == wait_pid as libc::pid_t) {
            continue;
        }
        // SAFETY: `path_buf` is a valid writable `PROC_PIDPATHINFO_MAXSIZE` byte buffer.
        let len = unsafe {
            libc::proc_pidpath(pid, path_buf.as_mut_ptr().cast(), path_buf.len() as u32)
        };
        if len <= 0 {
            continue;
        }
        let raw = &path_buf[..(len as usize).min(path_buf.len())];
        let trimmed = raw.split(|&b| b == 0).next().unwrap_or(raw);
        let proc_path = Path::new(OsStr::from_bytes(trimmed));
        if proc_path == dest_exe || proc_path == old_exe {
            siblings.push(pid);
        }
    }

    if siblings.is_empty() {
        return 0;
    }
    for &pid in &siblings {
        // SAFETY: terminating a stale sibling process owned by this user at the swapped bundle exe.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let deadline = Instant::now() + SIBLING_EXIT_TIMEOUT;
    while Instant::now() < deadline {
        let any_alive = siblings.iter().any(|&pid| {
            // SAFETY: `kill(pid, 0)` only probes process existence.
            unsafe { libc::kill(pid, 0) == 0 }
        });
        if !any_alive {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    siblings.len()
}

fn create_ready_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-element `c_int` array for `pipe(2)`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe(2)` succeeded and returned two newly owned file descriptors.
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // SAFETY: `pipe(2)` succeeded and returned two newly owned file descriptors.
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };

    for fd in [read_fd.as_raw_fd(), write_fd.as_raw_fd()] {
        // SAFETY: `fd` is an open pipe descriptor owned by this function.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let read_fd = relocate_away_from_ready_fd(read_fd)?;
    let write_fd = relocate_away_from_ready_fd(write_fd)?;

    // SAFETY: `read_fd` is an open pipe descriptor; `F_GETFL`/`F_SETFL` enables `O_NONBLOCK`
    // so `kqueue` draining never blocks.
    let nonblock_ok = unsafe {
        let flags = libc::fcntl(read_fd.as_raw_fd(), libc::F_GETFL);
        flags >= 0 && libc::fcntl(read_fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
    };
    if !nonblock_ok {
        return Err(io::Error::last_os_error());
    }
    Ok((read_fd, write_fd))
}

fn relocate_away_from_ready_fd(fd: OwnedFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() != READY_CHILD_FD {
        return Ok(fd);
    }
    // SAFETY: duplicates `fd` onto a descriptor `>= READY_CHILD_FD + 1` with `FD_CLOEXEC` so
    // `posix_spawn_file_actions_adddup2(write_fd, READY_CHILD_FD)` always runs with `oldfd != newfd`.
    let duped = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, READY_CHILD_FD + 1) };
    if duped < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `duped` is a newly created descriptor returned by `F_DUPFD_CLOEXEC`.
    Ok(unsafe { OwnedFd::from_raw_fd(duped) })
}

fn build_envp(plan: &SpawnPlan<'_>) -> Vec<CString> {
    let mut env: Vec<CString> = Vec::new();
    for (k, v) in std::env::vars_os() {
        let drop_key = matches!(
            k.to_str(),
            Some(
                "RUNE_RELAUNCH_AFTER"
                    | "RUNE_INSTANCE_HANDED"
                    | "__CFBundleIdentifier"
                    | "OPENCODE_UPDATE_READY_FD"
                    | "OPENCODE_UPDATE_PREV_PID"
                    | "OPENCODE_UPDATE_WARMED"
            )
        ) || (plan.no_activate && k == "RUNE_OPEN_INACTIVE");
        if drop_key {
            continue;
        }
        let mut entry = Vec::with_capacity(k.as_bytes().len() + 1 + v.as_bytes().len());
        entry.extend_from_slice(k.as_bytes());
        entry.push(b'=');
        entry.extend_from_slice(v.as_bytes());
        if let Ok(cstr) = CString::new(entry) {
            env.push(cstr);
        }
    }
    let mut push_kv = |kv: String| {
        if let Ok(cstr) = CString::new(kv) {
            env.push(cstr);
        }
    };
    push_kv(format!("OPENCODE_UPDATE_READY_FD={READY_CHILD_FD}"));
    if plan.wait_pid != 0 {
        push_kv(format!("OPENCODE_UPDATE_PREV_PID={}", plan.wait_pid));
    }
    if plan.warmed {
        push_kv("OPENCODE_UPDATE_WARMED=1".to_owned());
    }
    if plan.no_activate {
        push_kv("RUNE_OPEN_INACTIVE=1".to_owned());
    }
    env
}

fn configure_attr() -> io::Result<SpawnAttr> {
    let mut attr = SpawnAttr::new()?;
    let flags: libc::c_short = POSIX_SPAWN_SETSID
        | (libc::POSIX_SPAWN_CLOEXEC_DEFAULT as libc::c_short)
        | (libc::POSIX_SPAWN_SETSIGDEF as libc::c_short)
        | (libc::POSIX_SPAWN_SETSIGMASK as libc::c_short);
    // SAFETY: `attr.0` is initialized by `posix_spawnattr_init`.
    let rc = unsafe { libc::posix_spawnattr_setflags(&mut attr.0, flags) };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }

    // SAFETY: `sigset_t` is a plain integer bitmask initialized by `sigemptyset`/`sigfillset`.
    let (empty_mask, default_sigs): (libc::sigset_t, libc::sigset_t) = unsafe {
        let mut e: libc::sigset_t = std::mem::zeroed();
        let mut d: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut e);
        libc::sigfillset(&mut d);
        (e, d)
    };
    // SAFETY: `attr.0`, `empty_mask`, and `default_sigs` are valid initialized values.
    unsafe {
        let rc = libc::posix_spawnattr_setsigmask(&mut attr.0, &empty_mask);
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        let rc = libc::posix_spawnattr_setsigdefault(&mut attr.0, &default_sigs);
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        let _ = libc::posix_spawnattr_set_qos_class_np(
            &mut attr.0,
            libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
        );
        // Best-effort TCC responsibility disclaim so the spawned app is its own responsible
        // process (matching `launchd`) rather than inheriting the exiting helper's PID.
        let sym = libc::dlsym(libc::RTLD_DEFAULT, c"responsibility_spawnattrs_setdisclaim".as_ptr());
        if !sym.is_null() {
            let set_disclaim = std::mem::transmute::<*mut libc::c_void, ResponsibilitySetDisclaimFn>(sym);
            let _ = set_disclaim(&mut attr.0, 1);
        }
    }
    Ok(attr)
}

fn configure_actions(write_fd: RawFd) -> io::Result<SpawnActions> {
    let mut actions = SpawnActions::new()?;
    // SAFETY: `actions.0` is initialized; all paths are static C string literals and `write_fd`
    // is a valid open descriptor (`!= READY_CHILD_FD`).
    unsafe {
        for rc in [
            posix_spawn_file_actions_addchdir_np(&mut actions.0, c"/".as_ptr()),
            libc::posix_spawn_file_actions_addopen(&mut actions.0, 0, c"/dev/null".as_ptr(), libc::O_RDONLY, 0),
            libc::posix_spawn_file_actions_addopen(&mut actions.0, 1, c"/dev/null".as_ptr(), libc::O_WRONLY, 0),
            libc::posix_spawn_file_actions_addopen(&mut actions.0, 2, c"/dev/null".as_ptr(), libc::O_WRONLY, 0),
            libc::posix_spawn_file_actions_adddup2(&mut actions.0, write_fd, READY_CHILD_FD),
        ] {
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc));
            }
        }
    }
    Ok(actions)
}

/// Spawns `dest/<exe_rel>` directly via `posix_spawn` and monitors its 2-stage `'M'`/`'R'`
/// readiness pipe plus `kqueue(EVFILT_PROC, NOTE_EXIT)` under a 5 s watchdog.
pub(super) fn spawn_direct_with_watchdog(
    plan: &SpawnPlan<'_>,
    on_spawned: &mut dyn FnMut(i32),
    on_main: &mut dyn FnMut(),
    on_frame: &mut dyn FnMut(),
) -> WatchdogOutcome {
    let exe_path = normalize_bundle_path(&plan.dest.join(plan.exe_rel));
    let exe_c = match CString::new(exe_path.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => return WatchdogOutcome::FailedBeforeMain("executable path contains NUL".to_owned()),
    };
    let mut argv_storage = Vec::with_capacity(plan.args.len() + 1);
    argv_storage.push(exe_c.clone());
    for arg in plan.args {
        if arg.to_str().is_some_and(|s| s.starts_with("-psn_")) {
            continue;
        }
        if let Ok(c) = CString::new(arg.as_bytes()) {
            argv_storage.push(c);
        }
    }
    let mut argv_ptrs: Vec<*mut libc::c_char> =
        argv_storage.iter().map(|s| s.as_ptr().cast_mut()).collect();
    argv_ptrs.push(std::ptr::null_mut());

    let envp_storage = build_envp(plan);
    let mut envp_ptrs: Vec<*mut libc::c_char> =
        envp_storage.iter().map(|s| s.as_ptr().cast_mut()).collect();
    envp_ptrs.push(std::ptr::null_mut());

    let (read_fd, write_fd) = match create_ready_pipe() {
        Ok(pair) => pair,
        Err(e) => return WatchdogOutcome::FailedBeforeMain(format!("ready pipe failed: {e}")),
    };
    let attr = match configure_attr() {
        Ok(a) => a,
        Err(e) => return WatchdogOutcome::FailedBeforeMain(format!("posix_spawnattr failed: {e}")),
    };
    let actions = match configure_actions(write_fd.as_raw_fd()) {
        Ok(a) => a,
        Err(e) => {
            return WatchdogOutcome::FailedBeforeMain(format!(
                "posix_spawn_file_actions failed: {e}"
            ));
        }
    };

    let mut child_pid: libc::pid_t = 0;
    // SAFETY: `exe_c`, `actions.0`, `attr.0`, `argv_ptrs`, and `envp_ptrs` all remain valid and
    // NULL-terminated for the duration of `posix_spawn`.
    let rc = unsafe {
        libc::posix_spawn(
            &mut child_pid,
            exe_c.as_ptr(),
            &actions.0,
            &attr.0,
            argv_ptrs.as_ptr(),
            envp_ptrs.as_ptr(),
        )
    };
    drop(write_fd);
    drop(actions);
    drop(attr);
    if rc != 0 {
        return WatchdogOutcome::FailedBeforeMain(format!(
            "posix_spawn failed: {}",
            io::Error::from_raw_os_error(rc)
        ));
    }
    on_spawned(child_pid);

    watch_child(read_fd, child_pid, on_main, on_frame)
}

enum PipeDrain {
    Ready,
    Eof,
    WouldBlock,
    Err(io::Error),
}

fn drain_pipe(
    fd: RawFd,
    saw_main: &mut bool,
    on_main: &mut dyn FnMut(),
    on_frame: &mut dyn FnMut(),
) -> PipeDrain {
    let mut buf = [0u8; 32];
    loop {
        // SAFETY: `fd` is an open non-blocking pipe read end and `buf` is writable.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            for &b in &buf[..n as usize] {
                if b == b'M' && !*saw_main {
                    *saw_main = true;
                    on_main();
                } else if b == b'R' {
                    on_frame();
                    return PipeDrain::Ready;
                }
            }
            continue;
        }
        if n == 0 {
            return PipeDrain::Eof;
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => return PipeDrain::WouldBlock,
            _ => return PipeDrain::Err(err),
        }
    }
}

fn watch_child(
    read_fd: OwnedFd,
    child_pid: libc::pid_t,
    on_main: &mut dyn FnMut(),
    on_frame: &mut dyn FnMut(),
) -> WatchdogOutcome {
    // SAFETY: `kqueue(2)` returns a new file descriptor or -1.
    let kq_raw = unsafe { libc::kqueue() };
    if kq_raw < 0 {
        terminate_hung_child(child_pid);
        return WatchdogOutcome::FailedBeforeMain(format!(
            "kqueue failed: {}",
            io::Error::last_os_error()
        ));
    }
    // SAFETY: `kq_raw >= 0` is a newly created kqueue descriptor owned by this scope.
    let kq = unsafe { OwnedFd::from_raw_fd(kq_raw) };

    let read_ev = libc::kevent {
        ident: read_fd.as_raw_fd() as libc::uintptr_t,
        filter: libc::EVFILT_READ,
        flags: libc::EV_ADD,
        fflags: 0,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: `kq` is open and `&read_ev` points to one initialized `kevent`.
    if unsafe { libc::kevent(kq.as_raw_fd(), &read_ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
        terminate_hung_child(child_pid);
        return WatchdogOutcome::FailedBeforeMain(format!(
            "kevent(EVFILT_READ) failed: {}",
            io::Error::last_os_error()
        ));
    }

    let proc_ev = libc::kevent {
        ident: child_pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    let mut child_exited = false;
    // SAFETY: `kq` is open and `&proc_ev` points to one initialized `kevent`.
    if unsafe { libc::kevent(kq.as_raw_fd(), &proc_ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0
        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    {
        child_exited = true;
    }

    let mut saw_main = false;
    let deadline = Instant::now() + WATCHDOG_TIMEOUT;
    loop {
        match drain_pipe(read_fd.as_raw_fd(), &mut saw_main, on_main, on_frame) {
            PipeDrain::Ready => return WatchdogOutcome::Ready { pid: child_pid },
            PipeDrain::Eof => {
                let detail = reap_or_terminate(child_pid, "readiness pipe closed unexpectedly");
                return fail_outcome(saw_main, detail);
            }
            PipeDrain::Err(e) => {
                let detail = reap_or_terminate(child_pid, &format!("readiness pipe error: {e}"));
                return fail_outcome(saw_main, detail);
            }
            PipeDrain::WouldBlock => {}
        }
        if child_exited {
            let detail = reap_or_terminate(child_pid, "child exited before signaling readiness");
            return fail_outcome(saw_main, detail);
        }

        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            terminate_hung_child(child_pid);
            let reason = if saw_main {
                format!("timed out after {}s waiting for first frame", WATCHDOG_TIMEOUT.as_secs())
            } else {
                format!("timed out after {}s waiting for main entry", WATCHDOG_TIMEOUT.as_secs())
            };
            return fail_outcome(saw_main, reason);
        }
        let ts = libc::timespec {
            tv_sec: rem.as_secs() as libc::time_t,
            tv_nsec: rem.subsec_nanos() as libc::c_long,
        };
        // SAFETY: zeroed `libc::kevent` array is valid as an out-parameter for `kevent(2)`.
        let mut out: [libc::kevent; 2] = unsafe { std::mem::zeroed() };
        // SAFETY: `kq` is open and `out` has capacity 2 with valid timeout pointer `&ts`.
        let n = unsafe {
            libc::kevent(kq.as_raw_fd(), std::ptr::null(), 0, out.as_mut_ptr(), 2, &ts)
        };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            let err = io::Error::last_os_error();
            terminate_hung_child(child_pid);
            return fail_outcome(saw_main, format!("kqueue wait failed: {err}"));
        }
        for ev in &out[..n as usize] {
            if ev.filter == libc::EVFILT_PROC {
                child_exited = true;
            }
        }
    }
}

fn fail_outcome(saw_main: bool, reason: String) -> WatchdogOutcome {
    if saw_main {
        WatchdogOutcome::FailedBeforeFirstFrame(reason)
    } else {
        WatchdogOutcome::FailedBeforeMain(reason)
    }
}

fn try_reap(pid: libc::pid_t) -> Option<Option<libc::c_int>> {
    loop {
        let mut status: libc::c_int = 0;
        // SAFETY: non-blocking reap of our direct child `pid`.
        let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if rc == pid {
            return Some(Some(status));
        }
        if rc == 0 {
            return None;
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::ECHILD) => return Some(None),
            _ => {
                // SAFETY: `kill(pid, 0)` only probes process existence without delivering a signal.
                let gone = unsafe { libc::kill(pid, 0) } != 0
                    && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
                return gone.then_some(None);
            }
        }
    }
}

fn wait_until_reaped(pid: libc::pid_t, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if try_reap(pid).is_some() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn reap_or_terminate(pid: libc::pid_t, prefix: &str) -> String {
    if let Some(status_opt) = try_reap(pid) {
        if let Some(status) = status_opt {
            if libc::WIFSIGNALED(status) {
                return format!("{prefix} (killed by signal {})", libc::WTERMSIG(status));
            }
            if libc::WIFEXITED(status) {
                return format!("{prefix} (exit code {})", libc::WEXITSTATUS(status));
            }
            return format!("{prefix} (status {status})");
        }
        return prefix.to_owned();
    }
    terminate_hung_child(pid);
    prefix.to_owned()
}

fn terminate_hung_child(pid: libc::pid_t) {
    if try_reap(pid).is_some() {
        return;
    }
    // SAFETY: terminating our unresponsive direct child process.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    if wait_until_reaped(pid, Duration::from_millis(150)) {
        return;
    }
    // SAFETY: forceful kill of unresponsive direct child process after grace period.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    // Confirm child exit/reap before returning so `rollback_swap` never races a dying process.
    let _ = wait_until_reaped(pid, Duration::from_secs(2));
}