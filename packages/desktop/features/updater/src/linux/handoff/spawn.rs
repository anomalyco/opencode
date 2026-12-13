//! Process, pipe, `pidfd_open`, and positive-identity GUI sibling-sweep primitives for the Linux
//! `--apply-update` overlapped handoff supervisor.

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use super::super::dirfd;
use super::super::env;
use super::super::receipt::StagedMeta;

/// Fixed inherited child fds set up by `pre_exec` (`dup2` clears `FD_CLOEXEC`).
pub(super) const READY_CHILD_FD: libc::c_int = 3;
pub(super) const WAIT_CHILD_FD: libc::c_int = 4;
pub(super) const CTRL_CHILD_FD: libc::c_int = 3;

/// Parent control-pipe timeout: comfortably exceeds worst-case `copy_dest_backup` + `8 s` FUSE
/// + `15 s` extract-and-run retry + process-group cleanup.
const PARENT_CTRL_TIMEOUT: Duration = Duration::from_secs(45);
const SUPERVISOR_ROLLBACK_WAIT: Duration = Duration::from_secs(5);
const MAX_STDERR_BYTES: usize = 4096;
const REAP_GRACE: Duration = Duration::from_millis(200);
const REAP_KILL_WAIT: Duration = Duration::from_secs(2);
const PGID_WAIT_BUDGET: Duration = Duration::from_millis(500);
const SIBLING_EXIT_TIMEOUT: Duration = Duration::from_millis(200);

pub(super) fn create_pipe_cloexec(nonblock_read: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-element `c_int` array for `pipe2(2)`.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe2` succeeded and returned two newly owned descriptors.
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // SAFETY: `pipe2` succeeded and returned two newly owned descriptors.
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    if nonblock_read {
        // SAFETY: `read_fd` is an open pipe descriptor owned by this function.
        unsafe {
            let flags = libc::fcntl(read_fd.as_raw_fd(), libc::F_GETFL);
            if flags >= 0 {
                let _ = libc::fcntl(read_fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
    }
    Ok((read_fd, write_fd))
}

fn relocate_fd_above(fd: OwnedFd, min_fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() >= min_fd {
        return Ok(fd);
    }
    // SAFETY: duplicates `fd` onto a descriptor `>= min_fd` with `FD_CLOEXEC`.
    let duped = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, min_fd) };
    if duped < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `duped` is a newly created descriptor returned by `F_DUPFD_CLOEXEC`.
    Ok(unsafe { OwnedFd::from_raw_fd(duped) })
}

pub(super) enum PidfdOpen {
    Opened(OwnedFd),
    AlreadyGone,
    Unsupported,
}

pub(super) fn pidfd_open(pid: u32) -> PidfdOpen {
    // SAFETY: `SYS_pidfd_open(pid, 0)` returns a new fd on success or `-1` with errno.
    let rc = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0 as libc::c_uint) };
    if rc >= 0 {
        // SAFETY: `rc` is a newly opened pidfd owned by this caller.
        return PidfdOpen::Opened(unsafe { OwnedFd::from_raw_fd(rc as RawFd) });
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => PidfdOpen::AlreadyGone,
        _ => PidfdOpen::Unsupported,
    }
}

pub(super) fn pid_gone(pid: u32) -> bool {
    // SAFETY: `kill(pid, 0)` only probes process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

fn pgid_gone(pgid: libc::pid_t) -> bool {
    if pgid <= 0 {
        return true;
    }
    // SAFETY: `kill(-pgid, 0)` only probes whether any member of the process group exists.
    let rc = unsafe { libc::kill(-pgid, 0) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Waits for `old_pid` to exit via `pidfd_open` + `poll(POLLIN)` (~15–50 µs wake), falling back
/// to `2 ms` `kill(old_pid, 0)` polling on kernels `< 5.3` or restricted seccomp profiles.
pub(super) fn wait_for_old_exit(old_pid: u32, timeout: Duration) -> bool {
    if old_pid == 0 {
        return true;
    }
    let deadline = rune::time::Instant::now() + timeout;
    match pidfd_open(old_pid) {
        PidfdOpen::AlreadyGone => true,
        PidfdOpen::Opened(pfd) => {
            let mut pollfd = libc::pollfd { fd: pfd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            loop {
                let rem = deadline.saturating_duration_since(rune::time::Instant::now());
                if rem.is_zero() {
                    return pid_gone(old_pid);
                }
                let ms = rem.as_millis().min(i32::MAX as u128).max(1) as libc::c_int;
                // SAFETY: `pollfd` is a valid 1-element pollfd slice.
                let n = unsafe { libc::poll(&mut pollfd, 1, ms) };
                if n > 0 {
                    return true;
                }
                if n < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                    return wait_for_old_exit_poll(old_pid, deadline);
                }
            }
        }
        PidfdOpen::Unsupported => wait_for_old_exit_poll(old_pid, deadline),
    }
}

fn wait_for_old_exit_poll(old_pid: u32, deadline: rune::time::Instant) -> bool {
    while rune::time::Instant::now() < deadline {
        if pid_gone(old_pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    pid_gone(old_pid)
}

/// Owned handle to the spawned replacement child and its readiness/stderr read ends.
/// Note: `wait_w` is NOT stored here — it lives exclusively in pre-`'G'` states of
/// [`super::HandoffState`] so illegal post-`'G'` wake attempts cannot be represented.
pub(super) struct SpawnedChild {
    pub(super) child: Child,
    pub(super) pidfd: Option<OwnedFd>,
    pub(super) ready_r: OwnedFd,
    pub(super) stderr_r: Option<OwnedFd>,
}

/// Spawns `dest` directly (zero `/bin/sh`) with `OPENCODE_UPDATE_READY_FD=3`,
/// `OPENCODE_UPDATE_WAIT_FD=4`, `OPENCODE_UPDATE_WARMED=1`, `OPENCODE_UPDATE_STDERR_PIPE=1`,
/// scrubbed env, and a checked `setsid()` session. Returns `(SpawnedChild, wait_w)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_child_overlapped(
    dest: &Path,
    args: &[OsString],
    old_pid: u32,
    cwd: &Path,
    old_appdir: Option<&Path>,
    extract_and_run: bool,
    exec_tmpdir_parent: &Path,
) -> Result<(SpawnedChild, OwnedFd), String> {
    let (ready_r, ready_w) = create_pipe_cloexec(true).map_err(|e| format!("ready pipe failed: {e}"))?;
    let (wait_r, wait_w) = create_pipe_cloexec(false).map_err(|e| format!("wait pipe failed: {e}"))?;
    let (stderr_r, stderr_w) = create_pipe_cloexec(true).map_err(|e| format!("stderr pipe failed: {e}"))?;

    let ready_w = relocate_fd_above(ready_w, 6).map_err(|e| format!("dup ready_w: {e}"))?;
    let wait_r = relocate_fd_above(wait_r, 7).map_err(|e| format!("dup wait_r: {e}"))?;
    let ready_w_raw = ready_w.as_raw_fd();
    let wait_r_raw = wait_r.as_raw_fd();

    let mut cmd = Command::new(dest);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_w));
    env::apply_scrubbed_env(&mut cmd, old_appdir);
    cmd.env("OPENCODE_UPDATE_READY_FD", READY_CHILD_FD.to_string())
        .env("OPENCODE_UPDATE_WAIT_FD", WAIT_CHILD_FD.to_string())
        .env("OPENCODE_UPDATE_WARMED", "1")
        .env("OPENCODE_UPDATE_STDERR_PIPE", "1");
    if old_pid != 0 {
        cmd.env("RUNE_RELAUNCH_AFTER", old_pid.to_string());
    }
    if extract_and_run {
        cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
        if let Some(tmp) = env::pick_exec_tmpdir(exec_tmpdir_parent) {
            cmd.env("TMPDIR", tmp);
        }
    }

    // SAFETY: closure invokes only async-signal-safe POSIX calls (`setsid`, `dup2`, `sigprocmask`).
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::dup2(ready_w_raw, READY_CHILD_FD) < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::dup2(wait_r_raw, WAIT_CHILD_FD) < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut empty: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut empty);
            let _ = libc::sigprocmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut());
            Ok(())
        });
    }

    let child = cmd
        .spawn()
        .map_err(|e| format!("could not spawn replacement AppImage {}: {e}", dest.display()))?;
    drop(ready_w);
    drop(wait_r);

    let pidfd = match pidfd_open(child.id()) {
        PidfdOpen::Opened(fd) => Some(fd),
        _ => None,
    };
    Ok((SpawnedChild { child, pidfd, ready_r, stderr_r: Some(stderr_r) }, wait_w))
}

/// Spawns restored `dest` after a post-`'G'` / pre-`'R'` rollback (normal detached launch).
pub(super) fn spawn_restored_detached(
    dest: &Path,
    args: &[OsString],
    cwd: &Path,
    old_appdir: Option<&Path>,
    extract_and_run: bool,
    exec_tmpdir_parent: &Path,
) -> Result<u32, String> {
    let mut cmd = Command::new(dest);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    env::apply_scrubbed_env(&mut cmd, old_appdir);
    if extract_and_run {
        cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
        if let Some(tmp) = env::pick_exec_tmpdir(exec_tmpdir_parent) {
            cmd.env("TMPDIR", tmp);
        }
    }
    cmd.spawn()
        .map(|c| c.id())
        .map_err(|e| format!("could not relaunch restored AppImage: {e}"))
}

fn drain_nonblocking(fd: RawFd, out: &mut Vec<u8>, cap: usize) -> bool {
    let mut buf = [0u8; 512];
    loop {
        // SAFETY: `fd` is an open non-blocking pipe read end.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            let take = (n as usize).min(cap.saturating_sub(out.len()));
            out.extend_from_slice(&buf[..take]);
            continue;
        }
        if n == 0 {
            return true;
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return false;
        }
    }
}

/// Waits for `target_byte` (`b'M'` or `b'R'`) on `child.ready_r`, capturing pre-`'M'` stderr into
/// `stderr_buf`, detecting immediate exit via `pidfd` / `try_wait`, and (when `ctrl_fd` is
/// provided) aborting immediately if the parent closes `ctrl_r` (`POLLERR | POLLHUP`).
pub(super) fn wait_for_ready_byte(
    child: &mut SpawnedChild,
    target_byte: u8,
    timeout: Duration,
    ctrl_fd: Option<RawFd>,
    stderr_buf: &mut Vec<u8>,
) -> Result<(), String> {
    let deadline = rune::time::Instant::now() + timeout;
    let label = if target_byte == b'M' { "main entry ('M')" } else { "first frame ('R')" };
    let mut ready_buf = [0u8; 32];

    loop {
        if let Some(ref sfd) = child.stderr_r
            && drain_nonblocking(sfd.as_raw_fd(), stderr_buf, MAX_STDERR_BYTES)
        {
            child.stderr_r = None;
        }
        loop {
            // SAFETY: `ready_r` is an open non-blocking pipe read end.
            let n = unsafe {
                libc::read(child.ready_r.as_raw_fd(), ready_buf.as_mut_ptr().cast(), ready_buf.len())
            };
            if n > 0 {
                if ready_buf[..n as usize].contains(&target_byte) {
                    return Ok(());
                }
                continue;
            }
            if n == 0 {
                if let Some(ref sfd) = child.stderr_r {
                    drain_nonblocking(sfd.as_raw_fd(), stderr_buf, MAX_STDERR_BYTES);
                }
                let detail = reap_or_kill_child(&mut child.child, &format!("readiness pipe closed before {label}"));
                return Err(format_with_stderr(detail, stderr_buf));
            }
            match io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) => break,
                _ => {
                    let err = io::Error::last_os_error();
                    let detail = reap_or_kill_child(&mut child.child, &format!("readiness pipe error before {label}: {err}"));
                    return Err(format_with_stderr(detail, stderr_buf));
                }
            }
        }

        if let Ok(Some(status)) = child.child.try_wait() {
            if let Some(ref sfd) = child.stderr_r {
                drain_nonblocking(sfd.as_raw_fd(), stderr_buf, MAX_STDERR_BYTES);
            }
            return Err(format_with_stderr(format!("replacement exited before {label} ({status})"), stderr_buf));
        }

        let rem = deadline.saturating_duration_since(rune::time::Instant::now());
        if rem.is_zero() {
            let detail = reap_or_kill_child(&mut child.child, &format!("timed out after {}s waiting for {label}", timeout.as_secs()));
            if let Some(ref sfd) = child.stderr_r {
                drain_nonblocking(sfd.as_raw_fd(), stderr_buf, MAX_STDERR_BYTES);
            }
            return Err(format_with_stderr(detail, stderr_buf));
        }

        let mut pfds = [
            libc::pollfd { fd: child.ready_r.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: child.pidfd.as_ref().map_or(-1, |f| f.as_raw_fd()), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: child.stderr_r.as_ref().map_or(-1, |f| f.as_raw_fd()), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: ctrl_fd.filter(|&f| f >= 3).unwrap_or(-1), events: 0, revents: 0 },
        ];
        let max_wait = if child.pidfd.is_some() { rem.as_millis() } else { rem.as_millis().min(5) };
        let ms = max_wait.min(i32::MAX as u128).max(1) as libc::c_int;
        // SAFETY: `pfds` is a valid 4-element pollfd array.
        let n = unsafe { libc::poll(pfds.as_mut_ptr(), 4, ms) };
        if n > 0 && (pfds[3].revents & (libc::POLLERR | libc::POLLHUP)) != 0 {
            let detail = reap_or_kill_child(
                &mut child.child,
                &format!("parent closed control pipe before {label}"),
            );
            return Err(format_with_stderr(detail, stderr_buf));
        }
    }
}

fn format_with_stderr(prefix: String, stderr_buf: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr_buf);
    let trimmed = text.trim();
    if trimmed.is_empty() { prefix } else { format!("{prefix}: {trimmed}") }
}

/// Consumes `wait_w`, writing the single-byte `'G'` wake token to the parked child.
pub(super) fn send_go(wait_w: OwnedFd) -> Result<(), String> {
    let byte = *b"G";
    loop {
        // SAFETY: `wait_w` is our owned pipe write descriptor and `byte` is a 1-byte buffer.
        let n = unsafe { libc::write(wait_w.as_raw_fd(), byte.as_ptr().cast(), 1) };
        if n == 1 {
            return Ok(());
        }
        if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(format!("failed to send 'G' wake token to replacement: {}", io::Error::last_os_error()));
    }
}

/// Drops `wait_w` without sending `'G'` (causing a parked child to call `_exit(0)` cleanly),
/// then reaps or terminates its entire process group.
pub(super) fn abort_parked_child(child: &mut SpawnedChild, wait_w: OwnedFd) {
    drop(wait_w);
    let pgid = child.child.id() as libc::pid_t;
    let deadline = rune::time::Instant::now() + REAP_GRACE;
    let mut leader_reaped = false;
    while rune::time::Instant::now() < deadline {
        if !leader_reaped && child.child.try_wait().ok().flatten().is_some() {
            leader_reaped = true;
        }
        if leader_reaped && pgid_gone(pgid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = reap_or_kill_child(&mut child.child, "aborted parked child");
}

/// Reaps the process group leader and terminates any lingering descendants (`SIGTERM` -> `200 ms`
/// -> `SIGKILL` + `waitpid` + bounded wait until `kill(-pgid, 0)` returns `ESRCH`).
pub(super) fn reap_or_kill_child(child: &mut Child, prefix: &str) -> String {
    let pgid = child.id() as libc::pid_t;
    let mut leader_status = child.try_wait().ok().flatten();
    if leader_status.is_some() && pgid_gone(pgid) {
        return match leader_status {
            Some(st) => format!("{prefix} ({st})"),
            None => prefix.to_owned(),
        };
    }
    if pgid > 0 {
        // SAFETY: `child` was spawned with `setsid()`, so `-pgid` is its isolated process group.
        unsafe { libc::kill(-pgid, libc::SIGTERM) };
        let deadline = rune::time::Instant::now() + REAP_GRACE;
        while rune::time::Instant::now() < deadline {
            if leader_status.is_none() {
                leader_status = child.try_wait().ok().flatten();
            }
            if leader_status.is_some() && pgid_gone(pgid) {
                return match leader_status {
                    Some(st) => format!("{prefix} ({st})"),
                    None => prefix.to_owned(),
                };
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // SAFETY: forceful kill of unresponsive replacement process group.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
        if leader_status.is_none() {
            let kill_deadline = rune::time::Instant::now() + REAP_KILL_WAIT;
            while rune::time::Instant::now() < kill_deadline {
                if let Some(st) = child.try_wait().ok().flatten() {
                    leader_status = Some(st);
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let pg_deadline = rune::time::Instant::now() + PGID_WAIT_BUDGET;
        while !pgid_gone(pgid) && rune::time::Instant::now() < pg_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    match leader_status {
        Some(st) => format!("{prefix} ({st})"),
        None => prefix.to_owned(),
    }
}

fn is_positive_gui_exe(exe: &Path, canonical_dest: Option<&Path>) -> bool {
    let raw = exe.to_string_lossy();
    let clean = raw.strip_suffix(" (deleted)").unwrap_or(raw.as_ref());
    let path = Path::new(clean);
    let Some(base) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if matches!(
        base,
        "opencode-cli" | "opencode-pty" | "opencode-browser-engine" | "opencode-office-engine"
    ) {
        return false;
    }
    if canonical_dest.is_some_and(|d| d == path) {
        return true;
    }
    if matches!(base, "opencode-desktop" | "opencode-dev" | "opencode-dev-local" | "opencode-rune") {
        return true;
    }
    // Stable AppImage bundles its GUI binary at `<APPDIR>/usr/bin/opencode` inside `/tmp/.mount_*`
    // or `.../appimage_extracted_*` — never match an unrelated user `opencode` CLI binary elsewhere.
    base == "opencode"
        && (clean.contains("/.mount_") || clean.contains("/appimage_extracted_"))
        && clean.ends_with("/usr/bin/opencode")
}

/// Sweeps any stale same-UID desktop GUI siblings: for AppImage installs, matches
/// `APPIMAGE=<dest>` in `/proc/<pid>/environ` plus positive GUI exe identity; for unpacked
/// installs, matches `/proc/<pid>/exe` pointing to the displaced old binary (`old_exe`) or
/// `dest`, never touching user terminals, `opencode-cli`, or `--apply-update`.
pub(super) fn sweep_stale_siblings(
    old_pid: u32,
    child_pid: u32,
    dest: &Path,
    unpacked_old_exe: Option<&Path>,
) -> usize {
    let Ok(entries) = fs::read_dir("/proc") else { return 0 };
    let self_pid = std::process::id();
    let uid = dirfd::effective_uid();
    let canonical_dest = dest.canonicalize().ok();
    let canonical_old = unpacked_old_exe.and_then(|p| p.canonicalize().ok());
    let mut needle = Vec::with_capacity(9 + dest.as_os_str().as_bytes().len());
    needle.extend_from_slice(b"APPIMAGE=");
    needle.extend_from_slice(dest.as_os_str().as_bytes());

    let mut targets: Vec<libc::pid_t> = Vec::new();
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
        if pid == 0 || pid == self_pid || pid == old_pid || pid == child_pid {
            continue;
        }
        if child_pid != 0 {
            // SAFETY: `getsid`/`getpgid` are read-only process queries on `pid`.
            let same_tree = unsafe {
                libc::getsid(pid as libc::pid_t) == child_pid as libc::pid_t
                    || libc::getpgid(pid as libc::pid_t) == child_pid as libc::pid_t
            };
            if same_tree {
                continue;
            }
        }
        let proc_dir = entry.path();
        if fs::metadata(&proc_dir).map_or(true, |m| m.uid() != uid) {
            continue;
        }
        let Ok(exe) = fs::read_link(proc_dir.join("exe")) else { continue };
        if let Some(old_exe) = unpacked_old_exe {
            let raw = exe.to_string_lossy();
            let clean = Path::new(raw.strip_suffix(" (deleted)").unwrap_or(raw.as_ref()));
            let matches_old = clean == old_exe || canonical_old.as_deref() == Some(clean);
            if !matches_old || !is_positive_gui_exe(&exe, Some(old_exe)) {
                continue;
            }
        } else {
            if !is_positive_gui_exe(&exe, canonical_dest.as_deref()) {
                continue;
            }
            let Ok(env_bytes) = read_bounded(&proc_dir.join("environ"), 64 * 1024) else { continue };
            if !env_bytes.split(|&b| b == 0).any(|kv| kv == needle.as_slice()) {
                continue;
            }
        }
        if let Ok(cmd_bytes) = read_bounded(&proc_dir.join("cmdline"), 8 * 1024) {
            let mut parts = cmd_bytes.split(|&b| b == 0);
            let argv0 = parts.next().unwrap_or_default();
            if argv0.ends_with(b"opencode-cli") || parts.any(|a| a == b"--apply-update") {
                continue;
            }
        }
        targets.push(pid as libc::pid_t);
    }

    if targets.is_empty() {
        return 0;
    }
    for &pid in &targets {
        // SAFETY: sending SIGTERM to same-UID positively-identified stale GUI sibling.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let deadline = rune::time::Instant::now() + SIBLING_EXIT_TIMEOUT;
    while rune::time::Instant::now() < deadline {
        if targets.iter().all(|&pid| pid_gone(pid as u32)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    targets.len()
}

fn read_bounded(path: &Path, cap: usize) -> io::Result<Vec<u8>> {
    let f = File::open(path)?;
    let mut out = Vec::new();
    f.take(cap as u64).read_to_end(&mut out)?;
    Ok(out)
}

/// Writes `'M'` to the parent control pipe; returns `Err` if the parent already closed the pipe.
pub(super) fn write_ctrl_main(ctrl_fd: RawFd) -> Result<(), String> {
    if ctrl_fd < 3 {
        return Err("missing parent control pipe fd".into());
    }
    let b = *b"M";
    loop {
        // SAFETY: `ctrl_fd` is the parent control pipe write end passed via `--ctrl-fd`.
        let n = unsafe { libc::write(ctrl_fd, b.as_ptr().cast(), 1) };
        if n == 1 {
            return Ok(());
        }
        if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(format!(
            "parent control pipe closed before 'M' handover: {}",
            io::Error::last_os_error()
        ));
    }
}

pub(super) fn write_ctrl_error(ctrl_fd: RawFd, msg: &str) {
    if ctrl_fd < 3 {
        return;
    }
    let mut payload = Vec::with_capacity(1 + msg.len().min(3800));
    payload.push(b'E');
    payload.extend_from_slice(&msg.as_bytes()[..msg.len().min(3800)]);
    let mut written = 0;
    while written < payload.len() {
        // SAFETY: `ctrl_fd` is the parent control pipe write end passed via `--ctrl-fd`.
        let n = unsafe { libc::write(ctrl_fd, payload[written..].as_ptr().cast(), payload.len() - written) };
        if n > 0 {
            written += n as usize;
        } else if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        } else {
            break;
        }
    }
}

/// Spawns `/proc/self/exe --apply-update ...` detached (zero double FUSE mount) and, when
/// `relaunch` is true, waits on the control pipe for `'M'` (new child booted and parked) or `'E'`
/// (supervisor already rolled back with zero blackout), reaping the supervisor on error/timeout
/// so zero zombie processes remain in the running app.
#[allow(clippy::too_many_arguments)]
pub fn spawn_supervisor(
    dest: &Path,
    staged_path: &Path,
    ready_dir: &Path,
    expected_parent: (u64, u64),
    expected_meta: StagedMeta,
    version: &str,
    sha256: &str,
    updates: &Path,
    relaunch: bool,
    extract_and_run: bool,
    unpacked_bin_name: Option<&str>,
    args: &[OsString],
) -> Result<(), String> {
    let ctrl_pipe = if relaunch {
        let (r, w) = create_pipe_cloexec(false).map_err(|e| format!("ctrl pipe failed: {e}"))?;
        Some((r, relocate_fd_above(w, 6).map_err(|e| format!("dup ctrl_w: {e}"))?))
    } else {
        None
    };
    let old_appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    let owd = std::env::var_os("OWD").map(PathBuf::from);
    let safe_cwd = env::safe_cwd(old_appdir.as_deref(), owd.as_deref(), dest.parent());
    let staged_name = staged_path.file_name().ok_or_else(|| "staged AppImage has no file name".to_owned())?;

    let mut cmd = Command::new("/proc/self/exe");
    cmd.args(["--apply-update", "--wait"])
        .arg(std::process::id().to_string())
        .arg("--dest").arg(dest)
        .arg("--ready-dir").arg(ready_dir)
        .arg("--staged-name").arg(staged_name)
        .arg("--parent-dev").arg(expected_parent.0.to_string())
        .arg("--parent-ino").arg(expected_parent.1.to_string())
        .arg("--staged-dev").arg(expected_meta.dev.to_string())
        .arg("--staged-ino").arg(expected_meta.ino.to_string())
        .arg("--staged-size").arg(expected_meta.size.to_string())
        .arg("--staged-ctime").arg(expected_meta.ctime_nsec.to_string())
        .arg("--version").arg(version)
        .arg("--sha256").arg(sha256)
        .arg("--updates").arg(updates)
        .arg("--cwd").arg(&safe_cwd);
    if relaunch {
        cmd.arg("--relaunch").arg("--ctrl-fd").arg(CTRL_CHILD_FD.to_string());
    }
    if extract_and_run {
        cmd.arg("--extract-and-run");
    }
    if let Some(bin_name) = unpacked_bin_name {
        cmd.arg("--unpacked").arg("--bin-name").arg(bin_name);
    }
    cmd.arg("--").args(args).current_dir(&safe_cwd)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());

    let ctrl_w_raw = ctrl_pipe.as_ref().map(|(_, w)| w.as_raw_fd());
    // SAFETY: closure invokes only async-signal-safe POSIX calls (`setsid`, `dup2`).
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if let Some(raw) = ctrl_w_raw && libc::dup2(raw, CTRL_CHILD_FD) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let supervisor = cmd
        .spawn()
        .map_err(|e| format!("could not start the update supervisor: {e}"))?;

    let Some((ctrl_r, ctrl_w)) = ctrl_pipe else { return Ok(()) };
    drop(ctrl_w);
    match wait_for_ctrl_reply(ctrl_r, PARENT_CTRL_TIMEOUT) {
        Ok(()) => Ok(()),
        Err(err) => {
            reap_supervisor_after_failure(supervisor);
            Err(err)
        }
    }
}

/// Reaps the supervisor child after a pre-`'M'` error or timeout (`ctrl_r` has already been
/// dropped, signaling `POLLERR/POLLHUP` to the supervisor): waits up to `5 s` synchronously, and
/// if a slow filesystem rollback is still in flight, hands `supervisor` to a detached reaper
/// thread instead of signaling it — preserving 100% rollback ownership with zero zombie leaks.
fn reap_supervisor_after_failure(mut supervisor: Child) {
    let rollback_deadline = rune::time::Instant::now() + SUPERVISOR_ROLLBACK_WAIT;
    while rune::time::Instant::now() < rollback_deadline {
        if supervisor.try_wait().ok().flatten().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::Builder::new()
        .name("updater-reap".into())
        .spawn(move || {
            supervisor.wait().ok();
        })
        .ok();
}

fn wait_for_ctrl_reply(ctrl_r: OwnedFd, timeout: Duration) -> Result<(), String> {
    let deadline = rune::time::Instant::now() + timeout;
    let mut pollfd = libc::pollfd { fd: ctrl_r.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    loop {
        let rem = deadline.saturating_duration_since(rune::time::Instant::now());
        if rem.is_zero() {
            return Err("timed out waiting for replacement build to boot".into());
        }
        let ms = rem.as_millis().min(i32::MAX as u128).max(1) as libc::c_int;
        // SAFETY: `pollfd` is a valid 1-element pollfd slice.
        let n = unsafe { libc::poll(&mut pollfd, 1, ms) };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) { continue; }
            return Err(format!("control pipe poll failed: {}", io::Error::last_os_error()));
        }
        if n == 0 { continue; }
        let mut first = [0u8; 1];
        // SAFETY: `ctrl_r` is our open control pipe read descriptor.
        let got = unsafe { libc::read(ctrl_r.as_raw_fd(), first.as_mut_ptr().cast(), 1) };
        if got == 1 {
            if first[0] == b'M' { return Ok(()); }
            if first[0] == b'E' {
                let mut err_bytes = Vec::new();
                File::from(ctrl_r).take(4096).read_to_end(&mut err_bytes).ok();
                let msg = String::from_utf8_lossy(&err_bytes).trim().to_owned();
                return Err(if msg.is_empty() { "replacement build failed before entering main".to_owned() } else { msg });
            }
            return Err(format!("unexpected control byte from supervisor: {}", first[0]));
        }
        if got == 0 { return Err("update supervisor exited before confirming startup".into()); }
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return Err(format!("control pipe read failed: {}", io::Error::last_os_error()));
        }
    }
}