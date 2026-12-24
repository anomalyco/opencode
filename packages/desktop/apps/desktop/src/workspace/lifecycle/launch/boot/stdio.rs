//! Non-panicking standard-stream macros and Windows standard-handle sanitization at startup.

/// Writes `args` (with an optional trailing newline) to stderr, ignoring I/O errors so a detached,
/// closed, or broken Windows standard handle never panics in `std::io::stdio::print_to`.
#[allow(dead_code)]
#[inline]
pub(crate) fn write_stderr(args: std::fmt::Arguments<'_>, newline: bool) {
    let mut out = std::io::stderr().lock();
    if std::io::Write::write_fmt(&mut out, args).is_ok() && newline {
        std::io::Write::write_all(&mut out, b"\n").ok();
    }
}

/// Writes raw `bytes` to stderr, ignoring I/O errors.
#[allow(dead_code)]
#[inline]
pub(crate) fn write_stderr_bytes(bytes: &[u8]) {
    std::io::Write::write_all(&mut std::io::stderr(), bytes).ok();
}

/// Writes `args` (with an optional trailing newline) to stdout, ignoring I/O errors.
#[allow(dead_code)]
#[inline]
pub(crate) fn write_stdout(args: std::fmt::Arguments<'_>, newline: bool) {
    let mut out = std::io::stdout().lock();
    if std::io::Write::write_fmt(&mut out, args).is_ok() && newline {
        std::io::Write::write_all(&mut out, b"\n").ok();
    }
}

/// Writes raw `bytes` to stdout, ignoring I/O errors.
#[allow(dead_code)]
#[inline]
pub(crate) fn write_stdout_bytes(bytes: &[u8]) {
    std::io::Write::write_all(&mut std::io::stdout(), bytes).ok();
}

#[allow(unused_macros)]
macro_rules! eprintln {
    () => {
        $crate::stdio::write_stderr_bytes(b"\n")
    };
    ($($arg:tt)*) => {
        $crate::stdio::write_stderr(::std::format_args!($($arg)*), true)
    };
}

#[allow(unused_macros)]
macro_rules! eprint {
    ($($arg:tt)*) => {
        $crate::stdio::write_stderr(::std::format_args!($($arg)*), false)
    };
}

#[allow(unused_macros)]
macro_rules! println {
    () => {
        $crate::stdio::write_stdout_bytes(b"\n")
    };
    ($($arg:tt)*) => {
        $crate::stdio::write_stdout(::std::format_args!($($arg)*), true)
    };
}

#[allow(unused_macros)]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::stdio::write_stdout(::std::format_args!($($arg)*), false)
    };
}

/// Windows: clears inherited standard handles to `NULL` on updater/relaunch handoffs so an
/// inherited pipe that breaks when the parent exits never lingers or panics, and on interactive
/// launches validates stdin/stdout/stderr (clearing invalid or unwritable ones to `NULL` so Rust
/// `std` treats writes as `is_ebadf`) before attaching to a parent console when either output
/// stream is `NULL` (restoring any caller-supplied redirected handles overwritten by
/// `AttachConsole`).
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub fn sanitize_and_attach_console() {
    use windows_sys::Win32::Foundation::{
        GetHandleInformation, GetLastError, HANDLE, INVALID_HANDLE_VALUE, NO_ERROR, SetLastError,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_TYPE_CHAR, FILE_TYPE_DISK, FILE_TYPE_PIPE, FILE_TYPE_UNKNOWN, GetFileType, WriteFile,
    };
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle, WriteConsoleW,
    };

    fn zero_byte_write_ok(handle: HANDLE) -> bool {
        let probe = 0u8;
        let mut written = 0u32;
        // SAFETY: zero-byte non-overlapped probe write to a live non-null standard handle.
        unsafe {
            WriteFile(
                handle,
                &raw const probe,
                0,
                &raw mut written,
                std::ptr::null_mut(),
            ) != 0
        }
    }

    fn handle_is_usable(handle: HANDLE) -> bool {
        // SAFETY: clears thread-local last error so `FILE_TYPE_UNKNOWN` with `NO_ERROR` is
        // distinguished from an invalid handle.
        let kind = unsafe {
            SetLastError(NO_ERROR);
            GetFileType(handle)
        };
        match kind {
            FILE_TYPE_UNKNOWN => {
                // SAFETY: reads the error code set by `GetFileType` on this thread.
                unsafe { GetLastError() == NO_ERROR }
            }
            FILE_TYPE_CHAR => {
                let mut mode = 0u32;
                // SAFETY: queries console mode on a character-device handle. Because
                // `GetConsoleMode` also succeeds on console input and read-only handles, always
                // verify writability via zero-char `WriteConsoleW` (consoles) or zero-byte
                // `WriteFile` (non-console character devices such as `NUL`).
                let is_console = unsafe { GetConsoleMode(handle, &raw mut mode) != 0 };
                if is_console {
                    let probe = 0u16;
                    let mut written = 0u32;
                    // SAFETY: zero-character console write probe to confirm output writability.
                    unsafe {
                        WriteConsoleW(
                            handle,
                            &raw const probe,
                            0,
                            &raw mut written,
                            std::ptr::null(),
                        ) != 0
                    }
                } else {
                    zero_byte_write_ok(handle)
                }
            }
            FILE_TYPE_PIPE => {
                let mut flags = 0u32;
                // SAFETY: validates the pipe handle via metadata only; never sends a 0-byte
                // `WriteFile` packet that could deliver a 0-byte read / EOF to a parent harness.
                unsafe { GetHandleInformation(handle, &raw mut flags) != 0 }
            }
            FILE_TYPE_DISK => zero_byte_write_ok(handle),
            _ => true,
        }
    }

    fn input_handle_is_valid(handle: HANDLE) -> bool {
        // SAFETY: clears thread-local last error so `FILE_TYPE_UNKNOWN` with `NO_ERROR` is
        // distinguished from an invalid handle without probing writes on an input stream.
        let kind = unsafe {
            SetLastError(NO_ERROR);
            GetFileType(handle)
        };
        // SAFETY: reads the error code set by `GetFileType` on this thread.
        kind != FILE_TYPE_UNKNOWN || unsafe { GetLastError() == NO_ERROR }
    }

    fn sanitize_slot(which: u32) -> HANDLE {
        // SAFETY: reads this process's own standard handle table.
        let handle = unsafe { GetStdHandle(which) };
        if handle.is_null() {
            return handle;
        }
        let ok = if which == STD_INPUT_HANDLE {
            handle != INVALID_HANDLE_VALUE && input_handle_is_valid(handle)
        } else {
            handle != INVALID_HANDLE_VALUE && handle_is_usable(handle)
        };
        if !ok {
            // SAFETY: replaces an invalid or unwritable standard handle with NULL so Rust
            // `std` treats writes across every crate as `is_ebadf` rather than panicking.
            unsafe { SetStdHandle(which, std::ptr::null_mut()) };
            return std::ptr::null_mut();
        }
        handle
    }

    let relaunched = [
        "RUNE_UPDATE_PREV_PID",
        "OPENCODE_UPDATE_PREV_PID",
        "RUNE_UPDATE_READY_FD",
        "OPENCODE_UPDATE_READY_FD",
        "RUNE_READY_DIR",
        "RUNE_RELAUNCH_AFTER",
        "RUNE_INSTANCE_HANDED",
    ]
    .into_iter()
    .any(|name| std::env::var_os(name).is_some());
    if relaunched {
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: unconditionally detaches inherited stdin/stdout/stderr on updater and
            // relaunch handoffs so a parent pipe that closes later never lingers or panics.
            unsafe { SetStdHandle(which, std::ptr::null_mut()) };
        }
        return;
    }

    let prev = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|which| (which, sanitize_slot(which)));
    let need_console = prev[1].1.is_null() || prev[2].1.is_null();

    // SAFETY: attaches to a parent terminal console when either output stream is missing
    // (`Stdio::null()` opens `\\.\NUL`, which is non-null and stays detached); fails harmlessly
    // when launched without a parent console.
    if need_console && unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 } {
        // `AttachConsole` overwrites all three PEB standard-handle slots on Windows; restore any
        // caller-supplied redirected handle and validate only the newly populated console slot(s).
        for (which, handle) in prev {
            if !handle.is_null() {
                // SAFETY: `handle` was a valid, caller-supplied handle in this process before
                // `AttachConsole`; restoring it avoids clobbering redirected stdin/stdout/stderr.
                unsafe { SetStdHandle(which, handle) };
            } else {
                sanitize_slot(which);
            }
        }
    }
}

/// Linux: a launcher can close its end of our stdout or stderr pipe while the app runs, and the next
/// `eprintln!` in Rune or a feature crate would panic with `EPIPE`. Waits for that without waking up,
/// then points the stream at `/dev/null`.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub fn sanitize_and_attach_console() {
    use std::os::fd::AsRawFd;
    let Ok(null) = std::fs::OpenOptions::new().write(true).open("/dev/null") else { return };
    let watch = move || {
        let mut streams = [libc::STDOUT_FILENO, libc::STDERR_FILENO]
            .map(|fd| libc::pollfd { fd, events: 0, revents: 0 });
        while streams.iter().any(|s| s.fd >= 0) {
            // SAFETY: `streams` is a live array of the length passed.
            if unsafe { libc::poll(streams.as_mut_ptr(), streams.len() as libc::nfds_t, -1) } < 0 {
                continue;
            }
            for s in streams.iter_mut().filter(|s| s.revents != 0) {
                // SAFETY: `null` is open, and `dup2` replaces the broken stream atomically.
                unsafe { libc::dup2(null.as_raw_fd(), s.fd) };
                s.fd = -1;
            }
        }
    };
    std::thread::Builder::new().name("stdio-watch".into()).spawn(watch).ok();
}

#[cfg(all(not(any(target_os = "windows", target_os = "linux")), not(target_arch = "wasm32")))]
pub fn sanitize_and_attach_console() {}
