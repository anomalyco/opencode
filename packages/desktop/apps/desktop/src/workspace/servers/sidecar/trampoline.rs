//! Short-lived Windows self-trampoline for spawning the detached OpenCode background server.
//!
//! # Why this exists
//!
//! Windows 10 and 11 Task Manager groups background processes under an application row by walking
//! live parent-child process ancestry (`TaskManagerDataLayer.dll!BaseAggregationManager::GroupByAncestry`).
//! When `opencode-desktop.exe` spawns `opencode-cli.exe serve --service` directly, `opencode-cli.exe`
//! and every MCP server it spawns (`python.exe`, `uv.exe`, `bun.exe`, browser helpers, etc.) remain
//! live descendants of `opencode-desktop.exe` and are rolled into the `OpenCode (Rune)` app row
//! (~2+ GB attributed to the UI process).
//!
//! Passing `CREATE_NEW_PROCESS_GROUP`, `CREATE_BREAKAWAY_FROM_JOB`, or `DETACHED_PROCESS` alone
//! does not break Task Manager's parent-PID ancestry walk while the parent process is still alive.
//! Instead, `opencode-desktop.exe` spawns a short-lived copy of itself with [`FLAG`] using a
//! bounded two-phase single-owner protocol:
//!
//! 1. **Pre-launch gate:** the helper waits (bounded) on its `stdin` pipe for [`START_TOKEN`]
//!    (`b'G'`) before spawning anything, guarding against accidental external `--spawn-detached`
//!    invocations (not cryptographic caller authentication).
//! 2. **Handle hygiene:** before spawning the server, the helper clears `HANDLE_FLAG_INHERIT` on
//!    its `stdin` and `stdout` control pipes (failing without spawning if either handle cannot be
//!    secured) so the server only inherits `stderr` and can never hold the handshake pipes open.
//! 3. **Ownership transfer:** the helper spawns the server with [`spawn_command_detached`],
//!    writes `OK <pid>\n` over `stdout`, and holds the child handle open (preventing PID reuse or
//!    early-exit races) while waiting (bounded) on `stdin` for [`ACK_TOKEN`] (`b'K'`). Once
//!    acknowledged, the helper drops the handle and exits `0`, leaving the server's
//!    `InheritedFromUniqueProcessId` pointing to a dead PID. On [`ABORT_TOKEN`] (`b'A'`), broken
//!    pipe, or timeout, the helper terminates the child before exiting non-zero so no untracked
//!    duplicate server is ever left behind.
//!
//! This module uses only `std` plus raw `kernel32` calls (`GetStdHandle`, `GetFileType`,
//! `SetHandleInformation`, `CreateEventW`, `CreateThread`, `ReadFile`, `WaitForSingleObject`,
//! `SetEvent`, `CloseHandle`) so `apps/desktop-thin` mounts it directly with zero crate
//! dependencies and exits before calling `LoadLibraryW("opencode-desktop.dll")`.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Internal argv[1] sentinel triggering the short-lived Windows detached-spawn trampoline.
pub(crate) const FLAG: &str = "--spawn-detached";
/// Pre-launch gate byte written by the parent on stdin before the trampoline may spawn.
pub(crate) const START_TOKEN: u8 = b'G';
/// Post-spawn ownership acknowledgement written by the parent after `OpenProcess(pid)` succeeds.
pub(crate) const ACK_TOKEN: u8 = b'K';
/// Post-spawn abort signal written by the parent if ownership transfer fails; trampoline kills child.
pub(crate) const ABORT_TOKEN: u8 = b'A';

/// Hidden console so no window flashes while preserving `AttachConsole(pid)` +
/// `GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid)` graceful shutdown in `process.rs`.
/// Do NOT pass `DETACHED_PROCESS`: omitting the console breaks `CTRL_BREAK_EVENT`.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Isolates the server in its own console process group so Ctrl+C / desktop exit signals never
/// propagate to the detached background service.
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
/// Detaches the server from any Windows Job Object wrapping the desktop app when the job allows
/// breakaway (`JOB_OBJECT_LIMIT_BREAKAWAY_OK`).
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
/// Byte cap for the single-line error message returned to the parent over stdout.
const MAX_ERR_MSG_BYTES: usize = 512;
/// Bounded wait for each control-byte phase on `stdin`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Bounded wait after terminating an unacknowledged child on abort.
const ABORT_KILL_WAIT_MS: u32 = 500;

/// Spawns `cmd` detached with a hidden console and its own process group, attempting
/// `CREATE_BREAKAWAY_FROM_JOB` first and retrying without it on any spawn error (matching
/// `features/updater/src/windows.rs`, since Job Object / sandbox configurations can reject
/// breakaway).
pub(crate) fn spawn_command_detached(cmd: &mut Command) -> io::Result<Child> {
    let base = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    cmd.creation_flags(base | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| cmd.creation_flags(base).spawn())
}

/// If `argv[1]` equals [`FLAG`], runs the bounded two-phase detached-spawn handshake and exits
/// the process. Returns immediately when not invoked in trampoline mode.
pub(crate) fn run_if_asked() {
    let mut args = std::env::args_os();
    let _exe = args.next();
    if args.next().as_deref() != Some(OsStr::new(FLAG)) {
        return;
    }
    std::process::exit(run_trampoline(args));
}

fn run_trampoline(mut args: impl Iterator<Item = OsString>) -> i32 {
    let Some(mut control) = win_pipe::ControlReader::spawn() else {
        return 2;
    };
    if control.read_byte(HANDSHAKE_TIMEOUT) != Some(START_TOKEN) {
        return 2;
    }
    if let Err(err) = win_pipe::clear_control_pipe_inheritance() {
        let code = err.raw_os_error().unwrap_or(0);
        let msg = sanitize_single_line(
            &format!("failed to clear control pipe inheritance: {err}"),
            MAX_ERR_MSG_BYTES,
        );
        write_err(code, &msg);
        return 1;
    }

    let Some(program) = args.next() else {
        write_err(0, "missing target program");
        return 1;
    };
    let mut cmd = Command::new(&program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());

    match spawn_command_detached(&mut cmd) {
        Ok(child) => {
            let pid = child.id();
            let wrote = {
                let mut out = io::stdout().lock();
                writeln!(out, "OK {pid}").and_then(|()| out.flush())
            };
            if wrote.is_ok() {
                match control.read_byte(HANDSHAKE_TIMEOUT) {
                    Some(ACK_TOKEN) => {
                        drop(child);
                        return 0;
                    }
                    Some(ABORT_TOKEN) => return abort_child(child, true),
                    Some(_) | None => {}
                }
            }
            abort_child(child, false)
        }
        Err(err) => {
            let code = err.raw_os_error().unwrap_or(0);
            let msg = sanitize_single_line(&err.to_string(), MAX_ERR_MSG_BYTES);
            write_err(code, &msg);
            1
        }
    }
}

/// Terminates an unacknowledged child and waits boundedly for exit confirmation so no untracked
/// process survives an aborted handshake. Returns `3` on explicit parent abort, `1` on broken
/// pipe / timeout / write failure, or `4` if termination could not be confirmed.
fn abort_child(mut child: Child, aborted_by_parent: bool) -> i32 {
    let terminated = match child.try_wait() {
        Ok(Some(_)) => true,
        Ok(None) | Err(_) => match child.kill() {
            Ok(()) => win_pipe::wait_bounded(&child, ABORT_KILL_WAIT_MS),
            Err(_) => matches!(child.try_wait(), Ok(Some(_))),
        },
    };
    drop(child);
    if !terminated {
        return 4;
    }
    if aborted_by_parent { 3 } else { 1 }
}

fn write_err(code: i32, msg: &str) {
    let mut out = io::stdout().lock();
    if writeln!(out, "ERR {code} {msg}").is_ok() {
        let _ = out.flush().ok();
    }
}

fn sanitize_single_line(text: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max_bytes));
    for ch in text.chars() {
        let mapped = if matches!(ch, '\r' | '\n') { ' ' } else { ch };
        if out.len() + mapped.len_utf8() > max_bytes {
            break;
        }
        out.push(mapped);
    }
    out
}

#[allow(unsafe_code)]
mod win_pipe {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering, fence};
    use std::time::Duration;

    type Handle = *mut c_void;

    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    const FILE_TYPE_PIPE: u32 = 3;
    const WAIT_OBJECT_0: u32 = 0;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const RESULT_EOF: u16 = u16::MAX;

    // SAFETY: standard Win32 `kernel32` entry points with documented ABI signatures on both
    // `x86_64` and `aarch64` Windows MSVC.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn GetFileType(file: Handle) -> u32;
        fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
        fn CreateEventW(
            security: *const c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> Handle;
        fn SetEvent(event: Handle) -> i32;
        fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
        fn CreateThread(
            security: *const c_void,
            stack_size: usize,
            start: unsafe extern "system" fn(*mut c_void) -> u32,
            parameter: *mut c_void,
            flags: u32,
            thread_id: *mut u32,
        ) -> Handle;
        fn ReadFile(
            file: Handle,
            buffer: *mut u8,
            to_read: u32,
            read: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(object: Handle) -> i32;
    }

    fn std_handle(which: u32) -> Option<Handle> {
        // SAFETY: `GetStdHandle` reads this process's own standard handle table.
        let handle = unsafe { GetStdHandle(which) };
        if handle.is_null() || handle == ptr::without_provenance_mut(usize::MAX) {
            None
        } else {
            Some(handle)
        }
    }

    /// Clears `HANDLE_FLAG_INHERIT` on `stdin` and `stdout` before spawning the server so
    /// Rust's `bInheritHandles = TRUE` spawn passes only `stderr` to `opencode-cli.exe`.
    /// Fails if either standard handle is missing/invalid or `SetHandleInformation` fails.
    pub(super) fn clear_control_pipe_inheritance() -> io::Result<()> {
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE] {
            let Some(handle) = std_handle(which) else {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "missing standard control pipe handle",
                ));
            };
            // SAFETY: `handle` is a valid non-null, non-invalid standard handle owned by this process.
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// Heap state shared between [`ControlReader`] and its detached `ReadFile` worker thread.
    ///
    /// The handle fields stay immutable until the final reference drops `refs` from `1` to `0`
    /// in [`release`]. `stdin` is borrowed from the process and never closed here; `want_next`
    /// and `byte_ready` are auto-reset, initially nonsignaled events closed by the last owner.
    struct Shared {
        refs: AtomicU32,
        /// `0..=255` holds the latest byte read; `RESULT_EOF` marks EOF or a read error.
        result: AtomicU16,
        stop: AtomicBool,
        stdin: Handle,
        want_next: Handle,
        byte_ready: Handle,
    }

    /// Reads handshake control bytes (`START_TOKEN`, then `ACK_TOKEN` / `ABORT_TOKEN`) from a
    /// piped `STD_INPUT_HANDLE` on a single blocking `ReadFile` worker thread so callers perform
    /// 0 Hz bounded waits via `WaitForSingleObject` without `mpsc`, `std::thread`, or
    /// `PeekNamedPipe` polling.
    pub(super) struct ControlReader {
        shared: *mut Shared,
        /// Set on EOF or any signal/wait/timeout failure so a later call never re-signals
        /// `want_next` while a previous `ReadFile` may still be in flight.
        closed: bool,
    }

    impl ControlReader {
        /// Spawns the blocking reader thread, or returns `None` when `stdin` is missing/invalid,
        /// not a pipe (`FILE_TYPE_PIPE`), or the Win32 events/thread cannot be created.
        pub(super) fn spawn() -> Option<Self> {
            let stdin = std_handle(STD_INPUT_HANDLE)?;
            // SAFETY: `stdin` is a valid non-null, non-invalid handle owned by this process.
            if unsafe { GetFileType(stdin) } != FILE_TYPE_PIPE {
                return None;
            }
            // SAFETY: null security and name create a private, non-inheritable, unnamed,
            // auto-reset, initially nonsignaled event.
            let want_next = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
            if want_next.is_null() {
                return None;
            }
            // SAFETY: null security and name create a private, non-inheritable, unnamed,
            // auto-reset, initially nonsignaled event.
            let byte_ready = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
            if byte_ready.is_null() {
                // SAFETY: `want_next` is a valid owned event handle created above.
                unsafe {
                    CloseHandle(want_next);
                }
                return None;
            }
            let shared = Box::into_raw(Box::new(Shared {
                refs: AtomicU32::new(2),
                result: AtomicU16::new(RESULT_EOF),
                stop: AtomicBool::new(false),
                stdin,
                want_next,
                byte_ready,
            }));
            // SAFETY: `shared` came from `Box::into_raw` with `refs == 2`; this transfers one
            // reference to `read_worker`, which calls `release` on every exit path.
            // `read_worker` matches `LPTHREAD_START_ROUTINE`.
            let thread = unsafe {
                CreateThread(
                    ptr::null(),
                    0,
                    read_worker,
                    shared.cast(),
                    0,
                    ptr::null_mut(),
                )
            };
            if thread.is_null() {
                // SAFETY: `CreateThread` failed, so no worker exists and this scope owns the
                // sole allocation and both event handles created above.
                unsafe {
                    let owned = Box::from_raw(shared);
                    CloseHandle(owned.want_next);
                    CloseHandle(owned.byte_ready);
                }
                return None;
            }
            // SAFETY: `thread` is a valid handle returned by `CreateThread`; closing it detaches
            // the kernel thread handle without terminating the running worker.
            unsafe {
                CloseHandle(thread);
            }
            Some(Self {
                shared,
                closed: false,
            })
        }

        /// Waits up to `timeout` for the next control byte, returning `None` on EOF, read error,
        /// wait failure, or timeout.
        pub(super) fn read_byte(&mut self, timeout: Duration) -> Option<u8> {
            if self.closed {
                return None;
            }
            // SAFETY: `self` owns a live reference to `self.shared` until `Drop`, so `Shared`
            // and its immutable event handles stay valid for this entire call.
            let shared = unsafe { &*self.shared };
            // SAFETY: `shared.want_next` is a valid owned auto-reset event handle.
            if unsafe { SetEvent(shared.want_next) } == 0 {
                shared.stop.store(true, Ordering::Release);
                self.closed = true;
                return None;
            }
            // Clamp below `INFINITE` (`u32::MAX`) so a large `Duration` stays bounded.
            let millis = match u32::try_from(timeout.as_millis()) {
                Ok(ms) if ms < INFINITE => ms,
                Ok(_) | Err(_) => INFINITE - 1,
            };
            // SAFETY: `shared.byte_ready` is a valid owned auto-reset event handle.
            if unsafe { WaitForSingleObject(shared.byte_ready, millis) } != WAIT_OBJECT_0 {
                // Do not block on a pending `ReadFile`; the worker exits once it returns.
                shared.stop.store(true, Ordering::Release);
                self.closed = true;
                return None;
            }
            let value = shared.result.load(Ordering::Acquire);
            if let Ok(byte) = u8::try_from(value) {
                return Some(byte);
            }
            self.closed = true;
            None
        }
    }

    impl Drop for ControlReader {
        fn drop(&mut self) {
            {
                // SAFETY: `self` owns a live reference to `self.shared`; this borrow ends before
                // `release` decrements `refs` below.
                let shared = unsafe { &*self.shared };
                shared.stop.store(true, Ordering::Release);
                // SAFETY: `shared.want_next` stays open until `release` drops the final
                // reference; signaling it wakes an idle worker to exit immediately.
                unsafe {
                    SetEvent(shared.want_next);
                }
            }
            // SAFETY: transfers the owner's single reference to `release`.
            unsafe {
                release(self.shared);
            }
        }
    }

    /// Blocking `stdin` reader thread entry point.
    ///
    /// # Safety
    ///
    /// `param` must be a non-null `*mut Shared` from `Box::into_raw` transferring one
    /// `Shared::refs` count from [`ControlReader::spawn`].
    unsafe extern "system" fn read_worker(param: *mut c_void) -> u32 {
        let raw = param.cast::<Shared>();
        {
            // SAFETY: caller transferred one live reference to `raw`; this borrow ends before
            // `release` decrements `refs` below.
            let shared = unsafe { &*raw };
            loop {
                // SAFETY: `shared.want_next` is a valid owned event handle.
                let wait = unsafe { WaitForSingleObject(shared.want_next, INFINITE) };
                if wait != WAIT_OBJECT_0 || shared.stop.load(Ordering::Acquire) {
                    break;
                }
                let mut byte: u8 = 0;
                let mut read: u32 = 0;
                // SAFETY: `shared.stdin` is the validated pipe `STD_INPUT_HANDLE`; `byte` and
                // `read` are writable stack locals matching the 1-byte read length.
                let ok = unsafe {
                    ReadFile(
                        shared.stdin,
                        &raw mut byte,
                        1,
                        &raw mut read,
                        ptr::null_mut(),
                    )
                };
                let eof = ok == 0 || read != 1;
                let value = if eof { RESULT_EOF } else { u16::from(byte) };
                shared.result.store(value, Ordering::Release);
                // SAFETY: `shared.byte_ready` is a valid owned event handle.
                let signaled = unsafe { SetEvent(shared.byte_ready) };
                if eof || signaled == 0 || shared.stop.load(Ordering::Acquire) {
                    break;
                }
            }
        }
        // SAFETY: transfers the worker's single reference to `release`.
        unsafe {
            release(raw);
        }
        0
    }

    /// Drops one reference to `raw`, reclaiming the allocation and event handles on `1 -> 0`.
    ///
    /// # Safety
    ///
    /// `raw` must originate from `Box::into_raw` with an active `Shared::refs` count owned by
    /// the caller, and the caller must not access `raw` (or its handles) after this returns.
    unsafe fn release(raw: *mut Shared) {
        let prev = {
            // SAFETY: caller holds one live reference; this borrow ends before `Box::from_raw`.
            let shared = unsafe { &*raw };
            shared.refs.fetch_sub(1, Ordering::AcqRel)
        };
        if prev != 1 {
            return;
        }
        fence(Ordering::Acquire);
        // SAFETY: `prev == 1` plus the acquire fence establishes exclusive ownership after all
        // accesses by the peer thread have happened-before this point.
        let owned = unsafe { Box::from_raw(raw) };
        // SAFETY: `want_next` and `byte_ready` are owned event handles initialized in `spawn`
        // and never closed elsewhere once `CreateThread` succeeds. `stdin` belongs to the
        // process and is intentionally left open.
        unsafe {
            CloseHandle(owned.want_next);
            CloseHandle(owned.byte_ready);
        }
    }

    pub(super) fn wait_bounded(child: &Child, millis: u32) -> bool {
        // SAFETY: `child.as_raw_handle()` is a valid process handle owned by `child`.
        unsafe { WaitForSingleObject(child.as_raw_handle(), millis) == WAIT_OBJECT_0 }
    }
}
