//! Runtime preflight for Chromium's Linux OS sandbox (`no_sandbox: 0`).
//!
//! Chromium on Linux confines renderer, GPU, and utility subprocesses using either:
//! 1. Unprivileged user, PID, and network namespaces (`CLONE_NEWUSER | CLONE_NEWPID | CLONE_NEWNET`)
//!    paired with `PR_SET_NO_NEW_PRIVS` and Seccomp-BPF; or
//! 2. A verified root-owned setuid `chrome-sandbox` helper (sibling beside
//!    `opencode-browser-engine`, or `CHROME_DEVEL_SANDBOX`) on a mount without `ST_NOSUID`.
//!
//! When neither mechanism is usable (for example, Ubuntu 24.04+ with
//! `kernel.apparmor_restrict_unprivileged_userns=1` outside the `.deb`/`.rpm` AppArmor profile,
//! hardened kernels with `kernel.unprivileged_userns_clone=0`, restricted container seccomp
//! profiles, or running as root), launching CEF with `no_sandbox: 0` aborts inside Chromium's
//! `ZygoteHostImpl::Init` with `LOG(FATAL) "No usable sandbox!"`.
//!
//! Call [`probe`] once while the browser process is still single-threaded (before spawning threads,
//! `dlopen`ing display libraries, or calling `cef::initialize`) so `fork()` + `unshare()` run in
//! an isolated short-lived child without mutating the browser process's namespaces or `NoNewPrivs`.

use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Verified Linux sandbox mode for this engine run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Unprivileged user + PID + network namespaces and `PR_SET_NO_NEW_PRIVS` succeeded in a probe child.
    UserNamespaces,
    /// Root-owned setuid `chrome-sandbox` helper verified (sibling binary or `CHROME_DEVEL_SANDBOX`).
    SetuidHelper,
    /// Neither mechanism is usable; CEF runs with `no_sandbox: 1` (`--no-sandbox`).
    Disabled(DisableReason),
}

/// Reason Chromium's Linux OS sandbox could not be enabled at startup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisableReason {
    /// Chromium refuses to launch sandboxed as root (`geteuid() == 0`).
    RunningAsRoot,
    /// `kernel.unprivileged_userns_clone=0` or `user.max_user_namespaces=0`.
    UserNsSysctlDisabled { stage: &'static str, errno: i32 },
    /// `kernel.apparmor_restrict_unprivileged_userns=1` blocked userns creation or capabilities.
    AppArmorRestricted { stage: &'static str, errno: i32 },
    /// Namespace or `PR_SET_NO_NEW_PRIVS` probe failed for another kernel/container reason.
    NamespaceProbeFailed { stage: &'static str, errno: i32 },
    /// Could not create the pipe or fork the isolated probe child.
    ProbeSetupFailed(i32),
}

impl Mode {
    /// True when Chromium's OS sandbox (`no_sandbox: 0`) is verified and active.
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::UserNamespaces | Self::SetuidHelper)
    }

    /// Single-line diagnostic emitted once to stderr and Chromium's `debug.log` after startup.
    pub fn diagnostic_line(self) -> String {
        match self {
            Self::UserNamespaces => "browser engine: sandbox: on (userns)".to_owned(),
            Self::SetuidHelper => "browser engine: sandbox: on (suid)".to_owned(),
            Self::Disabled(DisableReason::RunningAsRoot) => {
                "browser engine: sandbox: off (running as root; Chromium requires --no-sandbox when euid=0)".to_owned()
            }
            Self::Disabled(DisableReason::UserNsSysctlDisabled { stage, errno }) => format!(
                "browser engine: sandbox: off (unprivileged user namespaces disabled by kernel sysctl; stage={stage} errno={errno}; no valid setuid chrome-sandbox)"
            ),
            Self::Disabled(DisableReason::AppArmorRestricted { stage, errno }) => format!(
                "browser engine: sandbox: off (AppArmor restricts unprivileged user namespaces; stage={stage} errno={errno}; install the .deb/.rpm AppArmor profile or set CHROME_DEVEL_SANDBOX)"
            ),
            Self::Disabled(DisableReason::NamespaceProbeFailed { stage, errno }) => format!(
                "browser engine: sandbox: off (namespace probe failed; stage={stage} errno={errno}; no valid setuid chrome-sandbox)"
            ),
            Self::Disabled(DisableReason::ProbeSetupFailed(errno)) => format!(
                "browser engine: sandbox: off (sandbox preflight fork/pipe failed; errno={errno}; no valid setuid chrome-sandbox)"
            ),
        }
    }
}

static SANDBOX_MODE: OnceLock<Mode> = OnceLock::new();

/// Runs the Linux sandbox preflight once while the browser process is still single-threaded.
pub fn probe() -> Mode {
    *SANDBOX_MODE.get_or_init(detect)
}

/// Returns the cached Linux sandbox mode decided at startup.
pub fn mode() -> Mode {
    *SANDBOX_MODE.get_or_init(detect)
}

/// True when Chromium's Linux OS sandbox (`no_sandbox: 0`) is verified and active.
pub fn is_enabled() -> bool {
    mode().is_enabled()
}

const STAGE_OK: u8 = b'K';
const STAGE_USERNS: u8 = 1;
const STAGE_SETGROUPS: u8 = 2;
const STAGE_UID_MAP: u8 = 3;
const STAGE_GID_MAP: u8 = 4;
const STAGE_PID_NET_NS: u8 = 5;
const STAGE_NO_NEW_PRIVS: u8 = 6;

fn stage_name(code: u8) -> &'static str {
    match code {
        STAGE_USERNS => "userns",
        STAGE_SETGROUPS => "setgroups",
        STAGE_UID_MAP => "uid_map",
        STAGE_GID_MAP => "gid_map",
        STAGE_PID_NET_NS => "pid_net_ns",
        STAGE_NO_NEW_PRIVS => "no_new_privs",
        _ => "unknown",
    }
}

enum ProbeErr {
    Setup(i32),
    Stage { stage: &'static str, errno: i32 },
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EPERM)
}

#[allow(unsafe_code)]
fn detect() -> Mode {
    // SAFETY: `geteuid` takes no pointers and has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return Mode::Disabled(DisableReason::RunningAsRoot);
    }
    match probe_user_namespaces() {
        Ok(()) => Mode::UserNamespaces,
        Err(err) => {
            if has_valid_suid_helper() {
                return Mode::SetuidHelper;
            }
            Mode::Disabled(match err {
                ProbeErr::Setup(errno) => DisableReason::ProbeSetupFailed(errno),
                ProbeErr::Stage { stage, errno } => classify_userns_failure(stage, errno),
            })
        }
    }
}

/// Forks an isolated single-threaded child to verify the exact Linux namespace and `NoNewPrivs`
/// operations required by Chromium's `ZygoteHostImpl` + `NamespaceSandbox` without mutating the
/// browser process's namespaces or `NoNewPrivs` flag.
#[allow(unsafe_code)]
fn probe_user_namespaces() -> Result<(), ProbeErr> {
    // Pre-format ID maps in the parent before `fork()` so the child executes only raw syscalls.
    // SAFETY: `geteuid` and `getegid` take no pointers and have no preconditions.
    let euid = unsafe { libc::geteuid() };
    let egid = unsafe { libc::getegid() };
    let uid_map = format!("{euid} {euid} 1\n");
    let gid_map = format!("{egid} {egid} 1\n");

    let mut fds = [-1i32; 2];
    // SAFETY: `fds` is a valid 2-element `c_int` array; `O_CLOEXEC` prevents leaking into execs.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(ProbeErr::Setup(last_errno()));
    }

    // SAFETY: called single-threaded in `run_browser` before any worker thread, `dlopen`, or CEF
    // initialization; the child uses only raw syscalls and exits via `libc::_exit`.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        let err = last_errno();
        // SAFETY: both descriptors were opened by `pipe2` above.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        return Err(ProbeErr::Setup(err));
    }

    if pid == 0 {
        // SAFETY: in the child after `fork()`, only raw syscalls are called before `_exit`.
        unsafe {
            libc::close(fds[0]);
            run_probe_child(fds[1], uid_map.as_bytes(), gid_map.as_bytes());
        }
    }

    // SAFETY: parent closes the write end and reads either the 1-byte `STAGE_OK` marker followed
    // by EOF, or a 5-byte `(stage, errno)` failure record.
    unsafe {
        libc::close(fds[1]);
    }
    let mut buf = [0u8; 5];
    let mut filled = 0usize;
    let mut read_err = false;
    while filled < buf.len() {
        // SAFETY: `fds[0]` is open; slice bounds are within `buf`.
        let n = unsafe { libc::read(fds[0], buf[filled..].as_mut_ptr().cast(), buf.len() - filled) };
        if n > 0 {
            filled += n as usize;
        } else if n == 0 {
            break;
        } else if last_errno() != libc::EINTR {
            read_err = true;
            break;
        }
    }
    // SAFETY: `fds[0]` was opened by `pipe2` above and is closed exactly once.
    unsafe {
        libc::close(fds[0]);
    }

    let mut status: libc::c_int = 0;
    let mut wait_errno: i32 = 0;
    let wait_rc = loop {
        // SAFETY: `pid` is our direct child; `status` is a valid stack pointer.
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc >= 0 {
            break rc;
        }
        let err = last_errno();
        if err != libc::EINTR {
            wait_errno = err;
            break rc;
        }
    };

    // Child writes the single-byte `STAGE_OK` marker only after every check succeeds, then closes
    // the pipe (EOF with zero error bytes). Never trust `status == 0` when `waitpid` fails
    // (e.g. `ECHILD` under inherited `SIGCHLD = SIG_IGN` or `SA_NOCLDWAIT`).
    let ok_marker = !read_err && filled == 1 && buf[0] == STAGE_OK;
    let child_ok = if wait_rc == pid {
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
    } else {
        wait_rc < 0 && wait_errno == libc::ECHILD
    };
    if ok_marker && child_ok {
        return Ok(());
    }
    if filled == buf.len() && buf[0] != STAGE_OK {
        let errno = i32::from_ne_bytes([buf[1], buf[2], buf[3], buf[4]]);
        return Err(ProbeErr::Stage { stage: stage_name(buf[0]), errno });
    }
    if wait_rc < 0 && wait_errno != libc::ECHILD {
        return Err(ProbeErr::Stage { stage: "waitpid", errno: wait_errno });
    }
    Err(ProbeErr::Stage { stage: "child_exit", errno: libc::EPERM })
}

#[allow(unsafe_code)]
unsafe fn run_probe_child(pipe_write: libc::c_int, uid_map: &[u8], gid_map: &[u8]) -> ! {
    // SAFETY: all calls inside this child are direct Linux syscalls; terminates via `_exit`.
    unsafe {
        if libc::unshare(libc::CLONE_NEWUSER) != 0 {
            child_fail(pipe_write, STAGE_USERNS, last_errno());
        }
        if let Err(err) = write_proc_raw(c"/proc/self/setgroups", b"deny")
            && err != libc::ENOENT
        {
            child_fail(pipe_write, STAGE_SETGROUPS, err);
        }
        if let Err(err) = write_proc_raw(c"/proc/self/uid_map", uid_map) {
            child_fail(pipe_write, STAGE_UID_MAP, err);
        }
        if let Err(err) = write_proc_raw(c"/proc/self/gid_map", gid_map) {
            child_fail(pipe_write, STAGE_GID_MAP, err);
        }
        // Verifies `CAP_SYS_ADMIN` inside the new user namespace (catches Ubuntu 23.10/24.04
        // `unprivileged_userns` AppArmor transitions that allow `CLONE_NEWUSER` but deny
        // nested PID/network namespace creation).
        if libc::unshare(libc::CLONE_NEWPID | libc::CLONE_NEWNET) != 0 {
            child_fail(pipe_write, STAGE_PID_NET_NS, last_errno());
        }
        if libc::prctl(
            libc::PR_SET_NO_NEW_PRIVS,
            1 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        ) != 0
        {
            child_fail(pipe_write, STAGE_NO_NEW_PRIVS, last_errno());
        }
        let ok = [STAGE_OK];
        let wrote_ok = loop {
            let n = libc::write(pipe_write, ok.as_ptr().cast(), ok.len());
            if n == 1 {
                break true;
            }
            if n >= 0 || last_errno() != libc::EINTR {
                break false;
            }
        };
        libc::close(pipe_write);
        libc::_exit(if wrote_ok { 0 } else { 1 });
    }
}

#[allow(unsafe_code)]
unsafe fn write_proc_raw(path: &CStr, data: &[u8]) -> Result<(), i32> {
    // SAFETY: `path` is NUL-terminated and `data` is a valid byte slice.
    unsafe {
        let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return Err(last_errno());
        }
        let n = libc::write(fd, data.as_ptr().cast(), data.len());
        let err = if n < 0 { last_errno() } else { 0 };
        libc::close(fd);
        if n < 0 || (n as usize) != data.len() {
            return Err(if err != 0 { err } else { libc::EIO });
        }
        Ok(())
    }
}

#[allow(unsafe_code)]
unsafe fn child_fail(pipe_write: libc::c_int, stage: u8, errno: i32) -> ! {
    let bytes = errno.to_ne_bytes();
    let msg = [stage, bytes[0], bytes[1], bytes[2], bytes[3]];
    // SAFETY: `pipe_write` is the child's pipe end; `_exit` terminates immediately without
    // flushing stdio or running parent `Drop` handlers.
    unsafe {
        let mut offset = 0usize;
        while offset < msg.len() {
            let n = libc::write(pipe_write, msg[offset..].as_ptr().cast(), msg.len() - offset);
            if n > 0 {
                offset += n as usize;
            } else if n == 0 || last_errno() != libc::EINTR {
                break;
            }
        }
        libc::close(pipe_write);
        libc::_exit(1);
    }
}

fn classify_userns_failure(stage: &'static str, errno: i32) -> DisableReason {
    let read_sysctl = |path: &str| std::fs::read_to_string(path).ok().map(|s| s.trim().to_owned());
    if read_sysctl("/proc/sys/kernel/unprivileged_userns_clone").as_deref() == Some("0")
        || read_sysctl("/proc/sys/user/max_user_namespaces").as_deref() == Some("0")
    {
        return DisableReason::UserNsSysctlDisabled { stage, errno };
    }
    if read_sysctl("/proc/sys/kernel/apparmor_restrict_unprivileged_userns").as_deref() == Some("1") {
        return DisableReason::AppArmorRestricted { stage, errno };
    }
    DisableReason::NamespaceProbeFailed { stage, errno }
}

/// Checks Chromium's setuid sandbox fallback (sibling `chrome-sandbox` beside
/// `opencode-browser-engine` first, otherwise non-empty `CHROME_DEVEL_SANDBOX`), verifying root
/// ownership, `S_ISUID | S_IXOTH`, non-group/world-writable permissions, executability,
/// non-`nosuid` mount, and `NoNewPrivs == 0`.
#[allow(unsafe_code)]
fn has_valid_suid_helper() -> bool {
    // A process already under `NoNewPrivs=1` (e.g. systemd `NoNewPrivileges=yes`, Flatpak, Snap)
    // cannot elevate via a setuid binary.
    // SAFETY: `PR_GET_NO_NEW_PRIVS` takes four zero `c_ulong` arguments.
    let nnp = unsafe {
        libc::prctl(
            libc::PR_GET_NO_NEW_PRIVS,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        )
    };
    if nnp != 0 {
        return false;
    }

    // Match Chromium's `SetuidSandboxHost::GetSandboxBinaryPath` precedence: check sibling
    // `DIR_EXE/chrome-sandbox` first; only when it does not exist, check non-empty
    // `CHROME_DEVEL_SANDBOX` (treating `""` as unset).
    let sibling = std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("chrome-sandbox"))
        .filter(|path| path.exists());
    let candidate = match sibling {
        Some(path) => path,
        None => match std::env::var_os("CHROME_DEVEL_SANDBOX").filter(|v| !v.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => return false,
        },
    };

    let Some(name) = candidate.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !matches!(name, "chrome-sandbox" | "chrome_sandbox" | "chrome-devel-sandbox") {
        return false;
    }

    let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.uid() != 0 {
        return false;
    }
    // Match Chromium's `SetuidSandboxHost` mode check: require `S_ISUID | S_IXOTH` (`0o4001`)
    // and disallow group/world write (`0o022`) so e.g. `04750` does not pass preflight and
    // later abort Chromium.
    let mode = meta.mode();
    if (mode & 0o4001) != 0o4001 || (mode & 0o022) != 0 {
        return false;
    }

    let Ok(c_path) = CString::new(candidate.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated path string.
    if unsafe { libc::access(c_path.as_ptr(), libc::X_OK) } != 0 {
        return false;
    }
    // SAFETY: `libc::statvfs` is a C POD struct whose zero bit pattern is valid; `statvfs` populates it.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut st) } != 0 {
        return false;
    }
    (st.f_flag & libc::ST_NOSUID) == 0
}