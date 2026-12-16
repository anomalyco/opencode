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

/// Windows: clears inherited stdout/stderr handles to `NULL` on updater/relaunch handoffs so an
/// inherited pipe that breaks when the parent exits never panics any crate, and on interactive
/// launches validates stdout/stderr handles (clearing invalid or unwritable ones to `NULL` so
/// Rust `std` treats writes as `is_ebadf`) before optionally attaching to a parent console.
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
        STD_OUTPUT_HANDLE, SetStdHandle, WriteConsoleW,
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

    fn sanitize_std_handles() {
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: reads this process's own standard handle table.
            let handle = unsafe { GetStdHandle(which) };
            if handle.is_null() {
                continue;
            }
            if handle == INVALID_HANDLE_VALUE || !handle_is_usable(handle) {
                // SAFETY: replaces an invalid or unwritable standard handle with NULL so Rust
                // `std` treats writes across every crate as `is_ebadf` rather than panicking.
                unsafe { SetStdHandle(which, std::ptr::null_mut()) };
            }
        }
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
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: unconditionally detaches inherited stdout/stderr on updater and relaunch
            // handoffs so a parent pipe that closes later never triggers a stdio panic.
            unsafe { SetStdHandle(which, std::ptr::null_mut()) };
        }
        return;
    }

    sanitize_std_handles();

    // SAFETY: checks whether stderr is null and attaches to a parent terminal console if present;
    // fails harmlessly when launched without a parent console.
    let attached = unsafe {
        GetStdHandle(STD_ERROR_HANDLE).is_null() && AttachConsole(ATTACH_PARENT_PROCESS) != 0
    };
    if attached {
        sanitize_std_handles();
    }
}

#[cfg(all(not(target_os = "windows"), not(target_arch = "wasm32")))]
pub fn sanitize_and_attach_console() {}
