//! OS-level process helpers for the local OpenCode background service: detached spawning
//! (matching Node's `spawn(..., { detached: true, windowsHide: true })` in
//! `packages/client/src/service-contender.ts:18-24`), liveness checks, and graceful/forced
//! termination (`packages/client/src/promise/service.ts:122-145`).

use std::collections::BTreeMap;
use std::io;
use std::process::{Child, Command, Stdio};

/// Spawns `program` with `args` and `env` detached from the desktop app's console/session,
/// stdin/stdout ignored and stderr piped so startup failures can be reported.
pub(super) fn spawn_detached(
    program: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> io::Result<Child> {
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
    {
        use std::os::windows::process::CommandExt;
        // `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP`: no console window flashes and Ctrl+C /
        // desktop exit signals never propagate to the detached background service.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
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
    }
    cmd.spawn()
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
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        // SAFETY: opens a synchronize handle for `pid`, polls with zero timeout, and closes it.
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                return false;
            }
            let done = WaitForSingleObject(handle, 0) == WAIT_OBJECT_0;
            CloseHandle(handle);
            !done
        }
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
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        true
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
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows_sys::Win32::System::Console::{
        AttachConsole, CTRL_BREAK_EVENT, FreeConsole, GenerateConsoleCtrlEvent,
        GetConsoleProcessList, GetConsoleWindow, SetConsoleCtrlHandler,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, PROCESS_TERMINATE, TerminateProcess,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    };
    use windows_sys::core::BOOL;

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

        if restore_pid.is_some() {
            // SAFETY: detaches from our terminal console, which remains alive via `restore_pid`.
            let _ = unsafe { FreeConsole() };
        }

        // SAFETY: attaches to the sidecar's private `CREATE_NO_WINDOW` console.
        let attached = unsafe { AttachConsole(pid) } != 0;
        let signaled = if attached {
            let sent = {
                let mut guard = CtrlBreakGuard::arm();
                send_ctrl_break_in_current_console(pid, true, &mut guard)
            };
            // SAFETY: detaches only from the sidecar console we just attached to, after
            // `CtrlBreakGuard` drained (if group 0 was used) and removed its control handler.
            let _ = unsafe { FreeConsole() };
            sent
        } else {
            false
        };

        if let Some(parent) = restore_pid {
            // SAFETY: best-effort re-attach to our original terminal console.
            let _ = unsafe { AttachConsole(parent) };
        }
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
        // SAFETY: opens the target PID with terminate rights, requests termination, and closes handle.
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !handle.is_null() {
                TerminateProcess(handle, 1);
                CloseHandle(handle);
            }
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
