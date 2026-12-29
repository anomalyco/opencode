//! Windows SEH (`SetUnhandledExceptionFilter`), `SIGABRT`, and allocation-free raw Win32 file I/O
//! for `last_exit`.
#![allow(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use super::super::imp::{PATHS, record_fault};
use super::super::{
    FLAG_OS_EXCEPTION, RECORD_BYTES, SKIP_BYTES, SKIP_MAGIC, TAG_FATAL, TAG_OUT_OF_MEMORY,
    TAG_STACK_OVERFLOW, encode_record,
};
use super::{LeaseGuard, LeaseProbe};

pub(in super::super) struct EncodedPaths {
    pub(in super::super) record: PathBuf,
    pub(in super::super) skip: PathBuf,
    record_wide: Vec<u16>,
    skip_wide: Vec<u16>,
    lease_wide: Vec<u16>,
}

impl EncodedPaths {
    pub(in super::super) fn new(record: PathBuf, skip: PathBuf, lease: PathBuf) -> Self {
        use std::os::windows::ffi::OsStrExt as _;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect();
        Self {
            record_wide: wide(&record),
            skip_wide: wide(&skip),
            lease_wide: wide(&lease),
            record,
            skip,
        }
    }
}

pub(in super::super) fn is_valid_raw_fd(fd: isize) -> bool {
    fd != -1 && fd != 0
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn encode_fault_record(
    tag: u8,
    flags: u8,
    code: u32,
    pid: u32,
    requested_bytes: u64,
    avail_commit_bytes: u64,
    seq: u64,
    session_hash: u64,
    consecutive: u32,
    recorded_at_ms: u64,
) -> [u8; RECORD_BYTES] {
    encode_record(
        tag,
        flags,
        code,
        pid,
        requested_bytes,
        avail_commit_bytes,
        seq,
        session_hash,
        consecutive,
        recorded_at_ms,
    )
}

pub(in super::super) fn raw_pid() -> u32 {
    // SAFETY: `GetCurrentProcessId` takes no parameters and has no preconditions.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() }
}

pub(in super::super) fn current_tid() -> u32 {
    // SAFETY: `GetCurrentThreadId` takes no parameters and has no preconditions.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

/// Current UTC wall-clock time in Unix milliseconds, or `0` before 1970-01-01.
/// Allocation-free and safe inside panic, `SIGABRT`, and SEH handlers.
pub(in super::super) fn now_unix_ms() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    const WINDOWS_TO_UNIX_100NS: u64 = 116_444_736_000_000_000;
    let mut ft = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    // SAFETY: `ft` is a valid, aligned `FILETIME` out-parameter on this stack.
    unsafe { GetSystemTimeAsFileTime(&raw mut ft) };
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    ticks.saturating_sub(WINDOWS_TO_UNIX_100NS) / 10_000
}

pub(in super::super) fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return false;
    }
    // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` queries process existence
    // without heap allocation; any non-null handle is closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code = 0u32;
        let alive = GetExitCodeProcess(handle, &raw mut code) == 0 || code == STILL_ACTIVE as u32;
        let _ = CloseHandle(handle);
        alive
    }
}

pub(in super::super) fn reserve_main_stack_guarantee() {
    let mut bytes = 16 * 1024u32;
    // SAFETY: `&raw mut bytes` points to a valid, aligned `u32` owned by this stack frame.
    unsafe {
        let _ = windows_sys::Win32::System::Threading::SetThreadStackGuarantee(&raw mut bytes);
    }
}

#[repr(C)]
struct ExceptionRecord {
    code: u32,
}

#[repr(C)]
struct ExceptionPointers {
    record: *const ExceptionRecord,
    context: *const core::ffi::c_void,
}

type TopLevelFilter = unsafe extern "system" fn(*const ExceptionPointers) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetUnhandledExceptionFilter(filter: Option<TopLevelFilter>) -> Option<TopLevelFilter>;
}

unsafe extern "C" {
    fn signal(sig: i32, func: usize) -> usize;
}

static PREV_FILTER: std::sync::atomic::AtomicPtr<core::ffi::c_void> =
    std::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

pub(in super::super) fn install_os_hooks() {
    const SIGABRT: i32 = 22;
    // SAFETY: `unhandled_filter` and `on_sigabrt` are static functions with matching Win32/C ABIs
    // installed once at startup.
    unsafe {
        let prev = SetUnhandledExceptionFilter(Some(unhandled_filter));
        if let Some(f) = prev {
            PREV_FILTER.store(f as *mut core::ffi::c_void, Ordering::Release);
        }
        let _ = signal(SIGABRT, (on_sigabrt as *const ()).addr());
    }
}

pub(in super::super) fn arm_fault_log(logs: Option<PathBuf>) {
    super::super::place::arm(logs);
}

pub(in super::super) fn prepare_fault_log_dir() {}

pub(in super::super) fn fault_log_written_this_process() -> bool {
    super::super::place::has_written()
}

pub(in super::super) fn write_panic_stack(header: &[u8]) {
    super::super::place::write_stack_record(header);
}

extern "C" fn on_sigabrt(_sig: i32) {
    let mut line = [0u8; 160];
    let mut len = 0usize;
    let mut push = |bytes: &[u8]| {
        let cap = line.len() - 1;
        let take = bytes.len().min(cap - len);
        line[len..len + take].copy_from_slice(&bytes[..take]);
        len += take;
    };
    push(b"opencode-rune ");
    push(crate::updater::build_version().as_bytes());
    push(b": fatal signal SIGABRT(22)");
    let mut iso = [0u8; 20];
    let iso_len = super::super::fault_log::format_utc_iso(now_unix_ms(), &mut iso);
    if iso_len > 0 {
        push(b" at=");
        push(&iso[..iso_len]);
    }
    push(b" tid=");
    let mut dec = [0u8; 10];
    let mut tid = current_tid();
    let mut at = dec.len();
    loop {
        at -= 1;
        dec[at] = b'0' + (tid % 10) as u8;
        tid /= 10;
        if tid == 0 {
            break;
        }
    }
    push(&dec[at..]);
    line[len] = b'\n';
    len += 1;
    super::super::place::write_stack_record(&line[..len]);
    let (short, avail) = commit_short_and_avail();
    let tag = if short { TAG_OUT_OF_MEMORY } else { TAG_FATAL };
    record_fault(tag, FLAG_OS_EXCEPTION, 0xC000_0409, 0, avail, true);
}

unsafe extern "system" fn unhandled_filter(info: *const ExceptionPointers) -> i32 {
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    const EXCEPTION_EXECUTE_HANDLER: i32 = 1;
    if !info.is_null() {
        // SAFETY: Windows SEH passes a valid `EXCEPTION_POINTERS` (checked non-null above) whose
        // fields are `ExceptionRecord` and `ContextRecord`.
        let (rec, ctx) = unsafe { ((*info).record, (*info).context) };
        if !rec.is_null() {
            // SAFETY: `rec` is a non-null `EXCEPTION_RECORD` whose first field is `DWORD ExceptionCode`.
            let code = unsafe { (*rec).code };
            let (short, avail) = commit_short_and_avail();
            let tag = match code {
                0xC000_0017 | 0xC000_012D | 0xE000_0008 => TAG_OUT_OF_MEMORY,
                0xC000_00FD if short => TAG_OUT_OF_MEMORY,
                0xC000_00FD => TAG_STACK_OVERFLOW,
                _ => TAG_FATAL,
            };
            record_fault(tag, FLAG_OS_EXCEPTION, code, 0, avail, true);
            // Where it happened, as `library+offset` (`place`): the record above holds the code only.
            // SAFETY: `rec` is the non-null `EXCEPTION_RECORD` and `ctx` is the accompanying
            // `CONTEXT` (possibly null) Windows passed this filter.
            unsafe { super::super::place::write(rec.cast(), ctx) };
            let prev = PREV_FILTER.load(Ordering::Acquire);
            if prev.is_null() {
                // End at once with `code` rather than unwinding/detaching DLLs or spawning WerFault
                // on an exhausted stack.
                // SAFETY: `GetCurrentProcess()` returns the valid current-process pseudo-handle;
                // terminating with `code` has no memory preconditions.
                unsafe {
                    let _ = windows_sys::Win32::System::Threading::TerminateProcess(
                        windows_sys::Win32::System::Threading::GetCurrentProcess(),
                        code,
                    );
                }
                return EXCEPTION_EXECUTE_HANDLER;
            }
        }
    }
    let prev = PREV_FILTER.load(Ordering::Acquire);
    if !prev.is_null() {
        // SAFETY: `PREV_FILTER` only stores a non-null `TopLevelFilter` previously returned by
        // `SetUnhandledExceptionFilter`.
        let f: TopLevelFilter = unsafe { core::mem::transmute(prev) };
        // SAFETY: `f` is the prior top-level exception filter and `info` is the SEH pointer passed
        // to this handler.
        return unsafe { f(info) };
    }
    EXCEPTION_CONTINUE_SEARCH
}

pub(in super::super) fn commit_short_and_avail() -> (bool, u64) {
    use windows_sys::Win32::System::JobObjects::{
        JOB_OBJECT_LIMIT_JOB_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, QueryInformationJobObject,
    };
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut avail = u64::MAX;
    let mut short = false;
    // SAFETY: `MEMORYSTATUSEX` and `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` are zero-initialisable
    // Win32 POD structs passed with their exact sizes; a null job handle queries the current
    // process's job.
    unsafe {
        let mut status: MEMORYSTATUSEX = core::mem::zeroed();
        status.dwLength = core::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&raw mut status) != 0 {
            avail = status.ullAvailPageFile;
            if status.ullAvailPageFile < (512 << 20) {
                short = true;
            }
        }
        let mut job: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = core::mem::zeroed();
        let size = core::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        if QueryInformationJobObject(
            core::ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut job).cast(),
            size,
            core::ptr::null_mut(),
        ) != 0
            && (job.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_JOB_MEMORY) != 0
        {
            let job_left = (job.JobMemoryLimit as u64).saturating_sub(job.PeakJobMemoryUsed as u64);
            avail = avail.min(job_left);
            if job.PeakJobMemoryUsed.saturating_add(64 << 20) >= job.JobMemoryLimit {
                short = true;
            }
        }
    }
    (short, avail)
}

pub(in super::super) fn open_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
}

pub(in super::super) fn into_raw_fd(file: std::fs::File) -> isize {
    use std::os::windows::io::IntoRawHandle as _;
    file.into_raw_handle() as isize
}

pub(in super::super) fn open_raw_emergency() -> isize {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_ALWAYS,
    };
    let Some(paths) = PATHS.get() else { return -1 };
    // SAFETY: `paths.record_wide` is a NUL-terminated UTF-16 path stored in the `'static` `PATHS`
    // lock.
    let h = unsafe {
        CreateFileW(
            paths.record_wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            core::ptr::null(),
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            core::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() { -1 } else { h as isize }
}

pub(in super::super) fn write_raw_truncate_emergency(buf: &[u8; RECORD_BYTES]) {
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, WriteFile,
    };
    let Some(paths) = PATHS.get() else { return };
    let mut written = 0u32;
    // SAFETY: `paths.record_wide` is a `'static` NUL-terminated UTF-16 path; `buf` holds
    // `RECORD_BYTES` initialized bytes; `h` is validated before writing and closed once.
    unsafe {
        let h = CreateFileW(
            paths.record_wide.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            core::ptr::null(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            core::ptr::null_mut(),
        );
        if h != INVALID_HANDLE_VALUE && !h.is_null() {
            let _ = WriteFile(
                h,
                buf.as_ptr(),
                RECORD_BYTES as u32,
                &raw mut written,
                core::ptr::null_mut(),
            );
            let _ = CloseHandle(h);
        }
    }
}

pub(in super::super) fn read_raw(fd: isize, buf: &mut [u8; RECORD_BYTES]) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{FILE_BEGIN, ReadFile, SetFilePointerEx};
    let handle = fd as windows_sys::Win32::Foundation::HANDLE;
    let mut got = 0u32;
    // SAFETY: `handle` is an open file handle from `open_raw_emergency`, `buf` is writable for
    // `RECORD_BYTES`, and `got` is a valid aligned `u32`.
    unsafe {
        SetFilePointerEx(handle, 0, core::ptr::null_mut(), FILE_BEGIN) != 0
            && ReadFile(
                handle,
                buf.as_mut_ptr(),
                RECORD_BYTES as u32,
                &raw mut got,
                core::ptr::null_mut(),
            ) != 0
            && got as usize == RECORD_BYTES
    }
}

pub(in super::super) fn close_raw(fd: isize) {
    // SAFETY: called once on a temporary handle returned by `open_raw_emergency` or
    // `try_lock_profile_lease`.
    unsafe {
        let _ = windows_sys::Win32::Foundation::CloseHandle(
            fd as windows_sys::Win32::Foundation::HANDLE,
        );
    }
}

pub(in super::super) fn try_lock_profile_lease() -> LeaseProbe {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, GetLastError, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, OPEN_ALWAYS, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_SHARING_VIOLATION: u32 = 32;
    const ERROR_LOCK_VIOLATION: u32 = 33;

    let Some(paths) = PATHS.get() else { return LeaseProbe::Unchecked };
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    // SAFETY: `paths.lease_wide` is a `'static` NUL-terminated UTF-16 path; `at` is a zeroed
    // `OVERLAPPED` (offset 0, no event) alive for `LockFileEx`; any valid handle is either closed
    // before returning or owned by `LeaseGuard` which closes it on drop.
    unsafe {
        let mut h = CreateFileW(
            paths.lease_wide.as_ptr(),
            GENERIC_READ,
            share,
            core::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            core::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            match GetLastError() {
                ERROR_SHARING_VIOLATION => return LeaseProbe::Busy,
                ERROR_FILE_NOT_FOUND => {
                    h = CreateFileW(
                        paths.lease_wide.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        share,
                        core::ptr::null(),
                        OPEN_ALWAYS,
                        FILE_ATTRIBUTE_NORMAL,
                        core::ptr::null_mut(),
                    );
                    if h == INVALID_HANDLE_VALUE || h.is_null() {
                        return if GetLastError() == ERROR_SHARING_VIOLATION {
                            LeaseProbe::Busy
                        } else {
                            LeaseProbe::Unchecked
                        };
                    }
                }
                _ => return LeaseProbe::Unchecked,
            }
        }
        let mut at: OVERLAPPED = core::mem::zeroed();
        if LockFileEx(
            h,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &raw mut at,
        ) != 0
        {
            return LeaseProbe::Held(LeaseGuard(h as isize));
        }
        let err = GetLastError();
        let _ = CloseHandle(h);
        if err == ERROR_LOCK_VIOLATION { LeaseProbe::Busy } else { LeaseProbe::Unchecked }
    }
}

pub(in super::super) fn write_skip_sentinel(tag: u8, session_hash: u64) {
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, WriteFile,
    };
    let Some(paths) = PATHS.get() else { return };
    let mut buf = [0u8; SKIP_BYTES];
    buf[0..4].copy_from_slice(&SKIP_MAGIC.to_le_bytes());
    buf[4] = tag;
    buf[8..16].copy_from_slice(&session_hash.to_le_bytes());
    let mut written = 0u32;
    // SAFETY: `paths.skip_wide` is a `'static` NUL-terminated UTF-16 path; `buf` holds `SKIP_BYTES`
    // initialized bytes; `h` is validated before writing and closed once.
    unsafe {
        let h = CreateFileW(
            paths.skip_wide.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            core::ptr::null(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            core::ptr::null_mut(),
        );
        if h != INVALID_HANDLE_VALUE && !h.is_null() {
            let _ = WriteFile(
                h,
                buf.as_ptr(),
                SKIP_BYTES as u32,
                &raw mut written,
                core::ptr::null_mut(),
            );
            let _ = CloseHandle(h);
        }
    }
}

pub(in super::super) fn write_raw(fd: isize, buf: &[u8; RECORD_BYTES]) {
    use windows_sys::Win32::Storage::FileSystem::{FILE_BEGIN, SetFilePointerEx, WriteFile};
    if !is_valid_raw_fd(fd) {
        return;
    }
    let handle = fd as windows_sys::Win32::Foundation::HANDLE;
    let mut written = 0u32;
    // SAFETY: `handle` is an open file handle owned by `RECORD_FD` or the current emergency call;
    // `buf` holds `RECORD_BYTES` initialized bytes and `written` is valid.
    unsafe {
        if SetFilePointerEx(handle, 0, core::ptr::null_mut(), FILE_BEGIN) != 0 {
            let _ = WriteFile(
                handle,
                buf.as_ptr(),
                RECORD_BYTES as u32,
                &raw mut written,
                core::ptr::null_mut(),
            );
        }
    }
}

#[cfg(debug_assertions)]
pub(in super::super) fn wait_drill_go(go: &Path) {
    use std::os::windows::ffi::OsStrExt as _;
    let probe = go.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    loop {
        // SAFETY: `probe` is a valid NUL-terminated UTF-16 path alive for this entire loop.
        let ready = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetFileAttributesW(probe.as_ptr()) != u32::MAX
        };
        if ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

#[cfg(debug_assertions)]
pub(in super::super) fn raise_access_violation() {
    // SAFETY: debug-only crash drill invokes Win32 `RaiseException` with 0 arguments, null array,
    // and `EXCEPTION_NONCONTINUABLE` to exercise `unhandled_filter` and terminate the process.
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RaiseException(
            0xC000_0005,
            1,
            0,
            core::ptr::null(),
        );
    }
}
