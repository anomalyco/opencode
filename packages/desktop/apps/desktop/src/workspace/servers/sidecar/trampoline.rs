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
//! This module uses only `std` + three `kernel32` calls (`GetStdHandle`, `SetHandleInformation`,
//! `WaitForSingleObject`) so `apps/desktop-thin` mounts it directly with zero crate dependencies
//! and exits before calling `LoadLibraryW("opencode-desktop.dll")`.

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
    let Some(control) = win_pipe::ControlReader::spawn() else {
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
    use std::io::{self, IsTerminal, Read};
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::sync::mpsc;
    use std::time::Duration;

    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    const WAIT_OBJECT_0: u32 = 0;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
        fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
    }

    fn std_handle(which: u32) -> Option<*mut c_void> {
        // SAFETY: `GetStdHandle` reads this process's own standard handle table.
        let handle = unsafe { GetStdHandle(which) };
        if handle.is_null() || handle == std::ptr::without_provenance_mut(usize::MAX) {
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

    /// Reads the two handshake control bytes (`START_TOKEN`, then `ACK_TOKEN` / `ABORT_TOKEN`)
    /// from `STD_INPUT_HANDLE` on a single blocking reader thread so callers wait via
    /// `mpsc::Receiver::recv_timeout` without polling `PeekNamedPipe`.
    pub(super) struct ControlReader {
        rx: mpsc::Receiver<u8>,
    }

    impl ControlReader {
        /// Spawns the blocking reader thread, or returns `None` when `stdin` is missing/invalid,
        /// attached to a console, or the reader thread cannot be created.
        pub(super) fn spawn() -> Option<Self> {
            if std_handle(STD_INPUT_HANDLE).is_none() || io::stdin().is_terminal() {
                return None;
            }
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new()
                .name("opencode-trampoline-stdin".into())
                .spawn(move || {
                    let mut stdin = io::stdin().lock();
                    for _ in 0..2 {
                        let mut byte = [0u8; 1];
                        let Ok(1) = stdin.read(&mut byte) else {
                            break;
                        };
                        if tx.send(byte[0]).is_err() {
                            break;
                        }
                    }
                })
                .is_err()
            {
                return None;
            }
            Some(Self { rx })
        }

        /// Waits up to `timeout` for the next control byte, returning `None` on EOF, read error,
        /// or timeout.
        pub(super) fn read_byte(&self, timeout: Duration) -> Option<u8> {
            self.rx.recv_timeout(timeout).ok()
        }
    }

    pub(super) fn wait_bounded(child: &Child, millis: u32) -> bool {
        // SAFETY: `child.as_raw_handle()` is a valid process handle owned by `child`.
        unsafe { WaitForSingleObject(child.as_raw_handle(), millis) == WAIT_OBJECT_0 }
    }
}
