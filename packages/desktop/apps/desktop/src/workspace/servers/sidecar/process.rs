//! OS-level process helpers for the local OpenCode background service: detached spawning
//! (matching Node's `spawn(..., { detached: true, windowsHide: true })` in
//! `packages/client/src/service-contender.ts:18-24`), liveness checks, and graceful/forced
//! termination (`packages/client/src/promise/service.ts:122-145`).

use std::collections::BTreeMap;
use std::io;
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};

/// A spawned detached background service process.
///
/// On Unix (and Windows fallback), holds the direct [`Child`]. On Windows via the self-trampoline
/// (`trampoline.rs`), holds an `OwnedHandle` to the grandchild (`opencode-cli.exe`) acquired
/// before the trampoline exited, plus the stderr pipe inherited through the trampoline.
pub(super) struct DetachedChild {
    pid: u32,
    pub(super) stderr: Option<ChildStderr>,
    inner: DetachedInner,
}

enum DetachedInner {
    Direct(Child),
    #[cfg(windows)]
    Grandchild(std::os::windows::io::OwnedHandle),
}

impl DetachedChild {
    pub(super) fn id(&self) -> u32 {
        self.pid
    }

    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match &mut self.inner {
            DetachedInner::Direct(child) => child.try_wait(),
            #[cfg(windows)]
            DetachedInner::Grandchild(handle) => win::try_wait_handle(handle),
        }
    }

    /// Releases the child handle without blocking: on Unix spawns a short-lived reaper thread if
    /// still running so detached contenders never accumulate as `<defunct>` zombies; on Windows
    /// closes the process handle immediately.
    pub(super) fn reap(self) {
        match self.inner {
            DetachedInner::Direct(mut child) => {
                if let Ok(Some(_)) = child.try_wait() {
                    return;
                }
                #[cfg(unix)]
                {
                    let _ = std::thread::Builder::new()
                        .name("opencode-svc-reap".into())
                        .spawn(move || {
                            let _ = child.wait().ok();
                        })
                        .ok();
                }
                #[cfg(not(unix))]
                drop(child);
            }
            #[cfg(windows)]
            DetachedInner::Grandchild(handle) => drop(handle),
        }
    }
}

/// Spawns `program` with `args` and `env` detached from the desktop app's console/session,
/// stdin/stdout ignored and stderr piped so startup failures can be reported.
///
/// On Windows, spawns through a short-lived self-trampoline (`trampoline.rs`) so Task Manager
/// does not group `opencode-cli.exe` and its MCP children under the `OpenCode (Rune)` app row;
/// falls back to direct spawning if the trampoline helper itself fails.
pub(super) fn spawn_detached(
    program: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> io::Result<DetachedChild> {
    #[cfg(windows)]
    {
        match win::spawn_via_trampoline(program, args, env) {
            Ok(child) => return Ok(child),
            Err(win::TrampolineError::Fail(err)) => return Err(err),
            Err(win::TrampolineError::Fallback(reason)) => {
                eprintln!("opencode-rune: detached trampoline unavailable ({reason}); falling back to direct spawn");
            }
        }
    }
    spawn_direct(program, args, env)
}

fn spawn_direct(
    program: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> io::Result<DetachedChild> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .env_clear()
        .envs(env);
    // Keep the app's install folder free for Windows updates (`launch::leave_install_folder`).
    if let Some(home) = rune::dirs::home_from(|k| std::env::var_os(k))
        && home.is_dir()
    {
        cmd.current_dir(home);
    }
    #[cfg(windows)]
    let mut child = super::trampoline::spawn_command_detached(&mut cmd)?;
    #[cfg(unix)]
    let mut child = {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` is async-signal-safe and called in the freshly forked child before exec,
        // matching libuv's `UV_PROCESS_DETACHED`.
        #[allow(unsafe_code)]
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        cmd.spawn()?
    };
    #[cfg(not(any(windows, unix)))]
    let mut child = cmd.spawn()?;
    let pid = child.id();
    let stderr = child.stderr.take();
    Ok(DetachedChild { pid, stderr, inner: DetachedInner::Direct(child) })
}

/// Whether OS process `pid` is still alive (matching `!stopped(pid)` via `process.kill(pid, 0)`
/// in `packages/client/src/promise/service.ts:129-135`).
#[allow(unsafe_code)]
pub(super) fn is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only tests whether `pid` exists and is signalable.
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        win::is_alive(pid)
    }
}

/// Requests graceful shutdown of `pid`: `SIGTERM` on Unix, or `CTRL_BREAK_EVENT` (with a
/// `WM_CLOSE` fallback for console-less processes) on Windows before callers escalate to
/// [`terminate_force`] after a bounded grace deadline.
///
/// Returns `true` when a graceful termination signal was delivered (or the process is already
/// gone) so the caller should wait through its shutdown grace period; returns `false` when no
/// graceful channel existed on Windows so the caller can escalate directly to [`terminate_force`].
#[allow(unsafe_code)]
pub(super) fn terminate_graceful(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        // SAFETY: sends SIGTERM to the registered service PID (`pid > 0`).
        let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
    #[cfg(windows)]
    {
        win::terminate_graceful(pid)
    }
}

/// Sends `SIGKILL` on Unix, or calls `TerminateProcess` on Windows (`promise/service.ts:153`).
#[allow(unsafe_code)]
pub(super) fn terminate_force(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    // SAFETY: sends SIGKILL to the registered service PID after SIGTERM timed out.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
    #[cfg(windows)]
    win::terminate_force(pid);
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::collections::BTreeMap;
    use std::io::{self, Read, Write};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::{CommandExt, ExitStatusExt};
    use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, GetFileType};
    use windows_sys::Win32::System::Console::{
        AttachConsole, CTRL_BREAK_EVENT, FreeConsole, GenerateConsoleCtrlEvent,
        GetConsoleMode, GetConsoleProcessList, GetConsoleWindow, GetStdHandle, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetStdHandle, WriteConsoleW,
    };
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    };
    use windows_sys::core::BOOL;

    use super::super::trampoline::{ABORT_TOKEN, ACK_TOKEN, FLAG, START_TOKEN};
    use super::{DetachedChild, DetachedInner};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const TRAMPOLINE_MAX_LINE_BYTES: usize = 4096;
    const TRAMPOLINE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
    const TRAMPOLINE_POLL_MS: u32 = 2;
    const TRAMPOLINE_EXIT_TIMEOUT_MS: u32 = 500;
    const TRAMPOLINE_KILL_WAIT_MS: u32 = 500;

    pub(super) enum TrampolineError {
        /// Safe to fall back to `spawn_direct`: failed strictly before `START_TOKEN` was
        /// delivered to the helper, so the target server could not have been spawned.
        Fallback(String),
        /// Do NOT fall back to `spawn_direct`: occurred after `START_TOKEN` was delivered (or
        /// target launch itself returned `ERR`), so spawning a direct copy risks a duplicate server.
        Fail(io::Error),
    }

    enum LineOutcome {
        Line(String),
        EmptyEof,
        Malformed(String),
        IoError(io::Error),
        TimedOut,
    }

    pub(super) fn spawn_via_trampoline(
        program: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
    ) -> Result<DetachedChild, TrampolineError> {
        let exe = std::env::current_exe().map_err(|e| TrampolineError::Fallback(format!("current_exe: {e}")))?;
        let mut cmd = Command::new(exe);
        cmd.arg(FLAG)
            .arg(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear()
            .envs(env)
            .creation_flags(CREATE_NO_WINDOW);
        // Keep the app's install folder free for Windows updates (`launch::leave_install_folder`).
        if let Some(home) = rune::dirs::home_from(|k| std::env::var_os(k))
            && home.is_dir()
        {
            cmd.current_dir(home);
        }
        let mut trampoline = cmd.spawn().map_err(|e| TrampolineError::Fallback(format!("spawn helper: {e}")))?;
        let Some(mut stdin) = trampoline.stdin.take() else {
            abort_trampoline(None, trampoline.stdout.take(), &mut trampoline, None);
            return Err(TrampolineError::Fallback("missing helper stdin pipe".into()));
        };
        let stderr = trampoline.stderr.take();
        let Some(mut stdout) = trampoline.stdout.take() else {
            abort_trampoline(Some(stdin), None, &mut trampoline, None);
            return Err(TrampolineError::Fallback("missing helper stdout pipe".into()));
        };

        // Release the helper's pre-launch gate. If writing `START_TOKEN` itself fails, 0 bytes
        // reached the helper pipe so fallback to `spawn_direct` is still safe. Once `START_TOKEN`
        // is delivered, every subsequent failure MUST return `TrampolineError::Fail` (no fallback).
        if let Err(err) = stdin.write_all(&[START_TOKEN]).and_then(|()| stdin.flush()) {
            abort_trampoline(Some(stdin), Some(stdout), &mut trampoline, None);
            return Err(TrampolineError::Fallback(format!("send helper start token: {err}")));
        }

        let deadline = Instant::now() + TRAMPOLINE_HANDSHAKE_TIMEOUT;
        let line = match read_line_bounded(&mut stdout, &trampoline, deadline) {
            LineOutcome::Line(line) => line,
            LineOutcome::EmptyEof => {
                abort_trampoline(Some(stdin), Some(stdout), &mut trampoline, None);
                return Err(TrampolineError::Fail(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "detached spawn helper exited before reporting child pid",
                )));
            }
            LineOutcome::IoError(err) => {
                abort_trampoline(Some(stdin), Some(stdout), &mut trampoline, Some(ABORT_TOKEN));
                return Err(TrampolineError::Fail(err));
            }
            LineOutcome::Malformed(reason) => {
                abort_trampoline(Some(stdin), Some(stdout), &mut trampoline, Some(ABORT_TOKEN));
                return Err(TrampolineError::Fail(io::Error::other(reason)));
            }
            LineOutcome::TimedOut => {
                abort_trampoline(Some(stdin), Some(stdout), &mut trampoline, Some(ABORT_TOKEN));
                return Err(TrampolineError::Fail(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for detached spawn helper",
                )));
            }
        };

        if let Some(rest) = line.strip_prefix("OK ") {
            let Ok(pid) = rest.trim().parse::<u32>() else {
                abort_trampoline(Some(stdin), Some(stdout), &mut trampoline, Some(ABORT_TOKEN));
                return Err(TrampolineError::Fail(io::Error::other(format!(
                    "invalid pid in helper response: {line:?}"
                ))));
            };
            if pid == 0 {
                abort_trampoline(Some(stdin), Some(stdout), &mut trampoline, Some(ABORT_TOKEN));
                return Err(TrampolineError::Fail(io::Error::other("helper reported pid 0")));
            }
            // Acquire a handle to the grandchild while the trampoline still holds its own handle
            // open, then confirm `ACK_TOKEN` delivery and clean helper exit code `0` before
            // returning ownership. Any failure returns `TrampolineError::Fail` (never fallback).
            return match open_process_handle(pid, PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION) {
                Ok(handle) => match ack_and_confirm_trampoline(stdin, stdout, &mut trampoline) {
                    Ok(()) => Ok(DetachedChild { pid, stderr, inner: DetachedInner::Grandchild(handle) }),
                    Err(err) => Err(TrampolineError::Fail(err)),
                },
                Err(err) => {
                    abort_trampoline(Some(stdin), Some(stdout), &mut trampoline, Some(ABORT_TOKEN));
                    Err(TrampolineError::Fail(err))
                }
            };
        }

        if let Some(rest) = line.strip_prefix("ERR ") {
            abort_trampoline(Some(stdin), Some(stdout), &mut trampoline, None);
            let (code_str, msg) = rest.split_once(' ').unwrap_or((rest, ""));
            let code = code_str.parse::<i32>().unwrap_or(0);
            let err = if code != 0 {
                io::Error::from_raw_os_error(code)
            } else {
                let text = if msg.is_empty() { "failed to spawn background service" } else { msg };
                io::Error::other(text)
            };
            return Err(TrampolineError::Fail(err));
        }

        abort_trampoline(Some(stdin), Some(stdout), &mut trampoline, Some(ABORT_TOKEN));
        Err(TrampolineError::Fail(io::Error::other(format!("unexpected helper response: {line:?}"))))
    }

    fn read_line_bounded(stdout: &mut ChildStdout, trampoline: &Child, deadline: Instant) -> LineOutcome {
        let pipe = stdout.as_raw_handle();
        let proc_handle = trampoline.as_raw_handle();
        let mut buf = Vec::with_capacity(64);
        loop {
            let mut avail: u32 = 0;
            // SAFETY: `pipe` is the live read end of `stdout`; `PeekNamedPipe` writes only to `avail`.
            let ok = unsafe {
                PeekNamedPipe(
                    pipe,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &raw mut avail,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                    return if buf.is_empty() {
                        LineOutcome::EmptyEof
                    } else {
                        LineOutcome::Malformed(format!(
                            "incomplete helper response without newline: {:?}",
                            String::from_utf8_lossy(&buf)
                        ))
                    };
                }
                return LineOutcome::IoError(err);
            }
            if avail > 0 {
                let room = TRAMPOLINE_MAX_LINE_BYTES.saturating_sub(buf.len());
                if room == 0 {
                    return LineOutcome::Malformed("helper response exceeded 4096 bytes without newline".into());
                }
                let want = (avail as usize).min(room).min(256);
                let mut chunk = [0u8; 256];
                match stdout.read(&mut chunk[..want]) {
                    Ok(0) => {
                        return if buf.is_empty() {
                            LineOutcome::EmptyEof
                        } else {
                            LineOutcome::Malformed(format!(
                                "incomplete helper response without newline: {:?}",
                                String::from_utf8_lossy(&buf)
                            ))
                        };
                    }
                    Ok(n) => {
                        let slice = &chunk[..n];
                        if let Some(nl) = slice.iter().position(|&b| b == b'\n') {
                            buf.extend_from_slice(&slice[..nl]);
                            if buf.last() == Some(&b'\r') {
                                buf.pop();
                            }
                            return LineOutcome::Line(String::from_utf8_lossy(&buf).into_owned());
                        }
                        buf.extend_from_slice(slice);
                        if buf.len() >= TRAMPOLINE_MAX_LINE_BYTES {
                            return LineOutcome::Malformed(
                                "helper response exceeded 4096 bytes without newline".into(),
                            );
                        }
                        continue;
                    }
                    Err(err) => return LineOutcome::IoError(err),
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return LineOutcome::TimedOut;
            }
            let wait_ms = (remaining.as_millis().min(u128::from(TRAMPOLINE_POLL_MS)) as u32).max(1);
            // SAFETY: `proc_handle` is a valid process handle owned by `trampoline`; waiting on it
            // wakes immediately if the helper exits while capping each poll slice to `TRAMPOLINE_POLL_MS`.
            let _ = unsafe { WaitForSingleObject(proc_handle, wait_ms) };
        }
    }

    fn open_process_handle(pid: u32, access: u32) -> io::Result<OwnedHandle> {
        // SAFETY: opens a non-inheritable handle to `pid` with `access`; non-null handles are
        // wrapped immediately in `OwnedHandle`.
        let raw = unsafe { OpenProcess(access, 0, pid) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a fresh, owned Win32 process handle returned by `OpenProcess`.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    /// Sends `ACK_TOKEN` to complete ownership transfer, closes the helper's control pipes,
    /// waits boundedly for exit, and verifies exit code `0`. Any write error, timeout, or
    /// non-zero exit returns `Err` because the helper may have timed out and killed the server.
    fn ack_and_confirm_trampoline(
        mut stdin: ChildStdin,
        stdout: ChildStdout,
        trampoline: &mut Child,
    ) -> io::Result<()> {
        let write_res = stdin.write_all(&[ACK_TOKEN]).and_then(|()| stdin.flush());
        drop(stdin);
        drop(stdout);
        let raw = trampoline.as_raw_handle();
        if let Err(err) = write_res {
            wait_or_kill_trampoline(trampoline);
            return Err(io::Error::new(
                err.kind(),
                format!("failed to send ownership ack to detached spawn helper: {err}"),
            ));
        }
        // SAFETY: `raw` is a valid process handle owned by `trampoline`.
        if unsafe { WaitForSingleObject(raw, TRAMPOLINE_EXIT_TIMEOUT_MS) } != WAIT_OBJECT_0 {
            let _ = trampoline.kill().ok();
            // SAFETY: bounded post-kill wait so handshake cleanup can never hang.
            let _ = unsafe { WaitForSingleObject(raw, TRAMPOLINE_KILL_WAIT_MS) };
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "detached spawn helper did not exit after ownership ack",
            ));
        }
        let mut code: u32 = 0;
        // SAFETY: helper already signaled `WAIT_OBJECT_0`, so `GetExitCodeProcess` returns its real exit code.
        if unsafe { GetExitCodeProcess(raw, &raw mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if code != 0 {
            return Err(io::Error::other(format!(
                "detached spawn helper exited with status {code} during ownership handoff"
            )));
        }
        Ok(())
    }

    fn abort_trampoline(
        mut stdin: Option<ChildStdin>,
        stdout: Option<ChildStdout>,
        trampoline: &mut Child,
        signal: Option<u8>,
    ) {
        if let (Some(byte), Some(pipe)) = (signal, stdin.as_mut())
            && pipe.write_all(&[byte]).is_ok()
        {
            let _ = pipe.flush().ok();
        }
        drop(stdin);
        drop(stdout);
        wait_or_kill_trampoline(trampoline);
    }

    fn wait_or_kill_trampoline(trampoline: &mut Child) {
        let raw = trampoline.as_raw_handle();
        // SAFETY: `raw` is a valid process handle owned by `trampoline`.
        if unsafe { WaitForSingleObject(raw, TRAMPOLINE_EXIT_TIMEOUT_MS) } == WAIT_OBJECT_0 {
            return;
        }
        let _ = trampoline.kill().ok();
        // SAFETY: bounded post-kill wait so cleanup can never block indefinitely.
        let _ = unsafe { WaitForSingleObject(raw, TRAMPOLINE_KILL_WAIT_MS) };
    }

    pub(super) fn is_alive(pid: u32) -> bool {
        let Ok(handle) = open_process_handle(pid, PROCESS_SYNCHRONIZE) else {
            return false;
        };
        // SAFETY: `handle` is a live synchronize handle opened for `pid`.
        unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) != WAIT_OBJECT_0 }
    }

    pub(super) fn try_wait_handle(handle: &OwnedHandle) -> io::Result<Option<ExitStatus>> {
        let raw = handle.as_raw_handle();
        // SAFETY: `raw` is a live process handle opened with
        // `PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION`.
        let state = unsafe { WaitForSingleObject(raw, 0) };
        if state == WAIT_TIMEOUT {
            return Ok(None);
        }
        if state != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        let mut code: u32 = 0;
        // SAFETY: process already signaled exited (`WAIT_OBJECT_0`), so `GetExitCodeProcess`
        // returns its true exit code without tripping over `STILL_ACTIVE (259)`.
        if unsafe { GetExitCodeProcess(raw, &raw mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(ExitStatus::from_raw(code)))
    }

    /// Serializes Win32 console attach/detach so concurrent stop/evict threads cannot race on
    /// process-wide console ownership or `IGNORING_CTRL_BREAK`.
    static CONSOLE_LOCK: Mutex<()> = Mutex::new(());
    static IGNORING_CTRL_BREAK: AtomicBool = AtomicBool::new(false);

    /// Upper bound on process count for a private hidden sidecar console (e.g., `opencode-cli.exe`
    /// or `cmd.exe /c opencode.cmd` plus our attached process) before falling back to group `0`.
    const MAX_PRIVATE_CONSOLE_PROCS: usize = 4;
    /// Short drain after the rare hidden-console group-0 fallback so any asynchronously queued
    /// `CtrlRoutine` thread in our own process runs while `ctrl_break_ignore` is still registered.
    const GROUP_ZERO_GUARD_DRAIN: Duration = Duration::from_millis(50);

    unsafe extern "system" fn ctrl_break_ignore(ctrl_type: u32) -> BOOL {
        if ctrl_type == CTRL_BREAK_EVENT && IGNORING_CTRL_BREAK.load(Ordering::Acquire) {
            1
        } else {
            0
        }
    }

    /// Scoped Win32 console control handler guard installed after attaching to a console (under
    /// `CONSOLE_LOCK`) and removed before `FreeConsole`.
    ///
    /// Win32 `FreeConsole()`/`AttachConsole()` resets the process's console control handler table,
    /// so `ctrl_break_ignore` must be installed fresh on every call and removed cleanly on drop.
    struct CtrlBreakGuard {
        registered: bool,
        drain_on_drop: bool,
    }

    impl CtrlBreakGuard {
        fn arm() -> Self {
            IGNORING_CTRL_BREAK.store(true, Ordering::Release);
            // SAFETY: `ctrl_break_ignore` has static lifetime and matches `PHANDLER_ROUTINE`;
            // installed under `CONSOLE_LOCK` after the target console is attached.
            let registered = unsafe { SetConsoleCtrlHandler(Some(ctrl_break_ignore), 1) } != 0;
            Self { registered, drain_on_drop: false }
        }
    }

    impl Drop for CtrlBreakGuard {
        fn drop(&mut self) {
            if self.drain_on_drop {
                std::thread::sleep(GROUP_ZERO_GUARD_DRAIN);
            }
            if self.registered {
                // SAFETY: removes the handler installed by `arm` before `FreeConsole` detaches.
                let _ = unsafe { SetConsoleCtrlHandler(Some(ctrl_break_ignore), 0) };
            }
            IGNORING_CTRL_BREAK.store(false, Ordering::Release);
        }
    }

    fn console_process_list() -> Vec<u32> {
        let mut buf = vec![0u32; 32];
        // SAFETY: `buf` is valid for `buf.len()` `u32` elements.
        let count = unsafe { GetConsoleProcessList(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if count == 0 {
            return Vec::new();
        }
        if count > buf.len() {
            buf.resize(count, 0);
            // SAFETY: `buf` was resized to `count` `u32` elements.
            let count2 = unsafe { GetConsoleProcessList(buf.as_mut_ptr(), buf.len() as u32) } as usize;
            buf.truncate(count2.min(buf.len()));
        } else {
            buf.truncate(count);
        }
        buf
    }

    fn attached_console_is_private_hidden() -> bool {
        // SAFETY: queries the currently attached console's window handle (may be null).
        let hwnd = unsafe { GetConsoleWindow() };
        // SAFETY: `IsWindowVisible` is only called on a non-null HWND returned by Win32.
        let hidden = hwnd.is_null() || unsafe { IsWindowVisible(hwnd) } == 0;
        if !hidden {
            return false;
        }
        let procs = console_process_list();
        !procs.is_empty() && procs.len() <= MAX_PRIVATE_CONSOLE_PROCS
    }

    /// Sends `CTRL_BREAK_EVENT` to `pid` while attached to `pid`'s console.
    /// `allow_group_zero` is `true` only when we temporarily attached to `pid`'s own console
    /// (never when sharing our parent terminal), allowing a fallback for `.cmd`/`.bat` wrappers
    /// where `pid` is a child inside a small private hidden console rather than the group leader.
    fn send_ctrl_break_in_current_console(pid: u32, allow_group_zero: bool, guard: &mut CtrlBreakGuard) -> bool {
        // SAFETY: `pid` is non-zero and != current PID; `CtrlBreakGuard` protects our process.
        if unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) } != 0 {
            return true;
        }
        if allow_group_zero && guard.registered && attached_console_is_private_hidden() {
            guard.drain_on_drop = true;
            // SAFETY: attached exclusively to a small hidden console with `ctrl_break_ignore`
            // registered for this attachment; `CtrlBreakGuard` drains `GROUP_ZERO_GUARD_DRAIN`
            // before removing the handler and calling `FreeConsole`.
            return unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, 0) } != 0;
        }
        false
    }

    fn send_console_break(pid: u32, me: u32) -> bool {
        let _lock = CONSOLE_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = console_process_list();
        if current.contains(&pid) {
            let mut guard = CtrlBreakGuard::arm();
            return send_ctrl_break_in_current_console(pid, false, &mut guard);
        }

        // If our process is currently attached to a terminal console (e.g. via `attach_console`),
        // remember another process in it so we can re-attach after signaling the sidecar. If we
        // are the sole process in our console, avoid `FreeConsole` destroying our own console.
        let restore_pid = if current.is_empty() {
            None
        } else {
            let Some(other) = current.iter().copied().find(|&p| p != me) else {
                return false;
            };
            Some(other)
        };

        let capture = |slot| {
            let (mut mode, mut written, probe) = (0u32, 0u32, 0u16);
            // SAFETY: inspects this process's own standard handle slot before console swaps.
            unsafe {
                let h = GetStdHandle(slot);
                let is_console = !h.is_null()
                    && h != INVALID_HANDLE_VALUE
                    && GetFileType(h) == FILE_TYPE_CHAR
                    && (GetConsoleMode(h, &raw mut mode) != 0
                        || (slot != STD_INPUT_HANDLE
                            && WriteConsoleW(h, &raw const probe, 0, &raw mut written, std::ptr::null()) != 0));
                (slot, h, is_console)
            }
        };
        let saved_std = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(capture);
        let restore_std = |keep_fresh_console: bool| {
            for (slot, handle, is_console) in saved_std {
                if is_console && keep_fresh_console {
                    continue;
                }
                let target = if is_console { std::ptr::null_mut() } else { handle };
                // SAFETY: restores non-console handles or clears stale/sidecar console slots.
                unsafe { SetStdHandle(slot, target) };
            }
        };

        if restore_pid.is_some() {
            restore_std(false);
            // SAFETY: detaches from our terminal console, which remains alive via `restore_pid`.
            unsafe { FreeConsole() };
        }

        // SAFETY: attaches to the sidecar's private `CREATE_NO_WINDOW` console.
        let attached = unsafe { AttachConsole(pid) } != 0;
        let signaled = if attached {
            restore_std(false);
            let sent = {
                let mut guard = CtrlBreakGuard::arm();
                send_ctrl_break_in_current_console(pid, true, &mut guard)
            };
            // SAFETY: detaches from the sidecar console after `CtrlBreakGuard` drained and unregistered.
            unsafe { FreeConsole() };
            sent
        } else {
            false
        };

        let reattached = restore_pid.is_some_and(|parent| {
            // SAFETY: best-effort re-attach to our original terminal console.
            unsafe { AttachConsole(parent) != 0 }
        });
        restore_std(reattached);
        signaled
    }

    fn post_wm_close(pid: u32) -> bool {
        struct Walk {
            pid: u32,
            posted: bool,
        }
        unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: `lparam` points to `Walk` owned by `post_wm_close` for the duration of
            // `EnumWindows`; `GetWindowThreadProcessId` and `PostMessageW` tolerate transient HWNDs.
            unsafe {
                let walk = &mut *(lparam as *mut Walk);
                let mut owner = 0u32;
                GetWindowThreadProcessId(hwnd, &mut owner);
                if owner == walk.pid && PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0 {
                    walk.posted = true;
                }
            }
            1
        }
        let mut walk = Walk { pid, posted: false };
        // SAFETY: `walk` outlives the synchronous `EnumWindows` callback enumeration.
        let _ = unsafe { EnumWindows(Some(each), (&raw mut walk) as LPARAM) };
        walk.posted
    }

    pub(super) fn terminate_graceful(pid: u32) -> bool {
        // SAFETY: `GetCurrentProcessId` has no preconditions.
        let me = unsafe { GetCurrentProcessId() };
        if pid == me {
            return false;
        }
        if !super::is_alive(pid) {
            return true;
        }
        if send_console_break(pid, me) {
            return true;
        }
        if !super::is_alive(pid) {
            return true;
        }
        post_wm_close(pid)
    }

    pub(super) fn terminate_force(pid: u32) {
        // SAFETY: `GetCurrentProcessId` has no preconditions.
        if pid == unsafe { GetCurrentProcessId() } {
            return;
        }
        if let Ok(handle) = open_process_handle(pid, PROCESS_TERMINATE) {
            // SAFETY: `handle` is a live process handle opened with `PROCESS_TERMINATE`.
            let _ = unsafe { TerminateProcess(handle.as_raw_handle(), 1) };
        }
    }
}

/// Reads the current user's login shell from the OS user database on Unix (matching Node's
/// `os.userInfo().shell` in `packages/desktop/src/main/service/shell-env.ts:20-26`).
#[cfg(unix)]
#[allow(unsafe_code)]
pub(super) fn login_shell() -> Option<String> {
    use std::ffi::CStr;
    // SAFETY: `getpwuid_r` writes into a stack buffer with explicit length; we copy out `pw_shell`
    // before returning.
    unsafe {
        let uid = libc::getuid();
        let mut pwd = std::mem::zeroed::<libc::passwd>();
        let mut buf = vec![0u8; 4096];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr().cast(), buf.len(), &mut result);
        if rc != 0 || result.is_null() || pwd.pw_shell.is_null() {
            return None;
        }
        CStr::from_ptr(pwd.pw_shell).to_str().ok().map(str::to_owned)
    }
}
