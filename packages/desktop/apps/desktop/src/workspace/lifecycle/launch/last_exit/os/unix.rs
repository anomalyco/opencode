//! Async-signal-safe POSIX `sigaction` fault handlers and allocation-free raw file I/O for
//! `last_exit` on macOS and Linux.
//!
//! All NUL-terminated path byte buffers, process PID, main-thread stack bounds, and the baseline
//! 64-byte `last-exit.bin` payload are pre-computed into static storage once during `init_hooks()`
//! before `sigaction` arms `on_fatal_signal`. The signal handler performs zero heap allocations,
//! zero mutex locks, zero Rust formatting, zero `pthread_*` or `flock` calls, and only strictly
//! POSIX async-signal-safe syscalls (`open` with `O_NOFOLLOW | O_CLOEXEC`, `lseek`, `read`,
//! `write`, `ftruncate`, `close`, `clock_gettime`, `kill`, `sigaction`, `sigprocmask`, `raise`,
//! `_exit`).
#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use super::super::imp::record_fault_signal;
use super::super::{
    FLAG_OS_EXCEPTION, RECORD_BYTES, SKIP_BYTES, SKIP_MAGIC, TAG_FATAL, TAG_OUT_OF_MEMORY,
    TAG_STACK_OVERFLOW, encode_record,
};
use super::{LeaseGuard, LeaseProbe};

/// Fixed capacity for pre-computed NUL-terminated POSIX path byte buffers (`PATH_MAX`).
const MAX_PATH_BYTES: usize = 4096;

/// Frozen `'static` NUL-terminated POSIX path buffer populated once in `init_hooks()` before any
/// signal handler is installed, then read lock-free via Release/Acquire gating.
struct StaticPathBuf {
    ready: AtomicBool,
    buf: UnsafeCell<[u8; MAX_PATH_BYTES]>,
}

// SAFETY: `buf` is written at most once inside `init_hooks()` (guarded by `std::sync::Once`)
// before `ready` is stored with `Ordering::Release`, and only read immutably after
// `ready.load(Ordering::Acquire)` observes `true`.
unsafe impl Sync for StaticPathBuf {}

impl StaticPathBuf {
    const fn new() -> Self {
        Self { ready: AtomicBool::new(false), buf: UnsafeCell::new([0u8; MAX_PATH_BYTES]) }
    }

    fn init(&self, path: &Path) {
        use std::os::unix::ffi::OsStrExt as _;
        let bytes = path.as_os_str().as_bytes();
        if bytes.is_empty() || bytes.len() >= MAX_PATH_BYTES || bytes.contains(&0) {
            return;
        }
        // SAFETY: called once during `init_hooks()` before `ready` is published `true` and before
        // `install_os_hooks()` arms any signal handler, so this write has exclusive access.
        unsafe {
            let dst = &mut *self.buf.get();
            dst[..bytes.len()].copy_from_slice(bytes);
            dst[bytes.len()] = 0;
        }
        self.ready.store(true, Ordering::Release);
    }

    fn as_ptr(&self) -> Option<*const libc::c_char> {
        if !self.ready.load(Ordering::Acquire) {
            return None;
        }
        Some(self.buf.get().cast::<libc::c_char>())
    }
}

/// Pre-computed 64-byte baseline `last-exit.bin` payload (`TAG_FATAL`, `FLAG_OS_EXCEPTION`, PID,
/// valid CRC32) initialized once in `init_hooks()`.
struct StaticRecordBuf {
    ready: AtomicBool,
    buf: UnsafeCell<[u8; RECORD_BYTES]>,
}

// SAFETY: written once during `init_hooks()` before `ready` is published with `Ordering::Release`
// and only read immutably after `ready.load(Ordering::Acquire)` observes `true`.
unsafe impl Sync for StaticRecordBuf {}

impl StaticRecordBuf {
    const fn new() -> Self {
        Self { ready: AtomicBool::new(false), buf: UnsafeCell::new([0u8; RECORD_BYTES]) }
    }

    fn init(&self, bytes: [u8; RECORD_BYTES]) {
        // SAFETY: called once during `init_hooks()` before `ready` is published and before
        // `install_os_hooks()` arms any signal handler.
        unsafe {
            *self.buf.get() = bytes;
        }
        self.ready.store(true, Ordering::Release);
    }

    fn get(&self) -> Option<[u8; RECORD_BYTES]> {
        if !self.ready.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: `ready` was published with `Ordering::Release` after `buf` was frozen.
        Some(unsafe { *self.buf.get() })
    }
}

static RECORD_PATH: StaticPathBuf = StaticPathBuf::new();
static SKIP_PATH: StaticPathBuf = StaticPathBuf::new();
static LEASE_PATH: StaticPathBuf = StaticPathBuf::new();
static FAULT_LOG_PATH: StaticPathBuf = StaticPathBuf::new();
static LOGS_DIR_PATH: StaticPathBuf = StaticPathBuf::new();
static LOGS_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
static FAULT_LOG_WROTE: AtomicBool = AtomicBool::new(false);
static FALLBACK_RECORD: StaticRecordBuf = StaticRecordBuf::new();
static CACHED_PID: AtomicU32 = AtomicU32::new(0);

static mut ALT_STACK: [u8; 65_536] = [0; 65_536];

static MAIN_STACK_BOUNDS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

pub(in super::super) struct EncodedPaths {
    pub(in super::super) record: PathBuf,
    pub(in super::super) skip: PathBuf,
}

impl EncodedPaths {
    pub(in super::super) fn new(record: PathBuf, skip: PathBuf, lease: PathBuf) -> Self {
        RECORD_PATH.init(&record);
        SKIP_PATH.init(&skip);
        LEASE_PATH.init(&lease);
        let pid = raw_pid_syscall();
        CACHED_PID.store(pid, Ordering::Release);
        FALLBACK_RECORD.init(encode_record(
            TAG_FATAL,
            FLAG_OS_EXCEPTION,
            0,
            pid,
            0,
            u64::MAX,
            1,
            0,
            1,
        ));
        Self { record, skip }
    }
}

pub(in super::super) fn is_valid_raw_fd(fd: isize) -> bool {
    fd >= 0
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
) -> [u8; RECORD_BYTES] {
    if tag == TAG_FATAL
        && flags == FLAG_OS_EXCEPTION
        && code == 0
        && requested_bytes == 0
        && avail_commit_bytes == u64::MAX
        && seq == 1
        && session_hash == 0
        && consecutive == 1
        && let Some(precomputed) = FALLBACK_RECORD.get()
    {
        return precomputed;
    }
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
    )
}

fn raw_pid_syscall() -> u32 {
    // SAFETY: `getpid` takes no parameters and is POSIX async-signal-safe.
    unsafe { libc::getpid() as u32 }
}

pub(in super::super) fn raw_pid() -> u32 {
    let cached = CACHED_PID.load(Ordering::Acquire);
    if cached != 0 {
        return cached;
    }
    raw_pid_syscall()
}

/// Current UTC wall-clock time in Unix milliseconds, or `0` on error or pre-epoch clocks.
/// Uses POSIX async-signal-safe `clock_gettime(CLOCK_REALTIME)` with zero heap allocation.
pub(in super::super) fn now_unix_ms() -> u64 {
    // SAFETY: `ts` is a zero-initialisable `libc::timespec` POD struct on this stack;
    // `clock_gettime` is POSIX async-signal-safe and writes only `ts`.
    unsafe {
        let mut ts: libc::timespec = core::mem::zeroed();
        if libc::clock_gettime(libc::CLOCK_REALTIME, &raw mut ts) == 0 && ts.tv_sec >= 0 {
            let sec = ts.tv_sec as u64;
            let nsec = if ts.tv_nsec >= 0 { ts.tv_nsec as u64 } else { 0 };
            sec.saturating_mul(1_000).saturating_add(nsec / 1_000_000)
        } else {
            0
        }
    }
}

pub(in super::super) fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    if pid <= 0 {
        return false;
    }
    // SAFETY: `pid > 0` targets a single process with signal `0` (existence check only); `kill` is
    // POSIX async-signal-safe and delivers no signal.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub(in super::super) fn reserve_main_stack_guarantee() {
    // SAFETY: called once on the main thread from `init_hooks`; `cur` and `attr` are
    // zero-initialisable C POD structs, `ALT_STACK` is `'static` storage never touched by Rust
    // code (used only by the kernel as this thread's alternate signal stack), and `attr` is
    // destroyed whenever `pthread_getattr_np` succeeds.
    unsafe {
        let mut cur: libc::stack_t = core::mem::zeroed();
        if libc::sigaltstack(core::ptr::null(), &raw mut cur) != 0
            || (cur.ss_flags & libc::SS_DISABLE) != 0
            || cur.ss_size < 32_768
        {
            let ss = libc::stack_t {
                ss_sp: (&raw mut ALT_STACK).cast(),
                ss_flags: 0,
                ss_size: 65_536,
            };
            let _ = libc::sigaltstack(&raw const ss, core::ptr::null_mut());
        }
        #[cfg(target_os = "macos")]
        {
            let th = libc::pthread_self();
            let high = libc::pthread_get_stackaddr_np(th).addr();
            let size = libc::pthread_get_stacksize_np(th);
            if high > 0 && size > 0 {
                MAIN_STACK_BOUNDS[0].store(high.saturating_sub(size), Ordering::Release);
                MAIN_STACK_BOUNDS[1].store(high, Ordering::Release);
            }
        }
        #[cfg(target_os = "linux")]
        {
            let mut attr: libc::pthread_attr_t = core::mem::zeroed();
            if libc::pthread_getattr_np(libc::pthread_self(), &raw mut attr) == 0 {
                let mut addr: *mut core::ffi::c_void = core::ptr::null_mut();
                let mut size: usize = 0;
                if libc::pthread_attr_getstack(&raw const attr, &raw mut addr, &raw mut size) == 0
                    && !addr.is_null()
                    && size > 0
                {
                    let low = addr.addr();
                    MAIN_STACK_BOUNDS[0].store(low, Ordering::Release);
                    MAIN_STACK_BOUNDS[1].store(low.saturating_add(size), Ordering::Release);
                }
                let _ = libc::pthread_attr_destroy(&raw mut attr);
            }
        }
    }
}

const FATAL_SIGS: [libc::c_int; 6] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGABRT,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGTRAP,
];

pub(in super::super) fn install_os_hooks() {
    // SAFETY: `act` is a zero-initialisable `sigaction` struct initialized with `on_fatal_signal`
    // (whose `extern "C"` signature matches `SA_SIGINFO` and which uses only lock-free atomics and
    // POSIX async-signal-safe syscalls); `SA_RESETHAND | SA_NODEFER` atomically restores `SIG_DFL`
    // on entry so a nested fault terminates immediately instead of recursing; `sigemptyset` and
    // `sigaction` receive valid stack pointers.
    unsafe {
        for &sig in &FATAL_SIGS {
            let mut act: libc::sigaction = core::mem::zeroed();
            act.sa_sigaction = (on_fatal_signal as *const ()).addr();
            libc::sigemptyset(&raw mut act.sa_mask);
            act.sa_flags =
                libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESETHAND | libc::SA_NODEFER;
            let _ = libc::sigaction(sig, &raw const act, core::ptr::null_mut());
        }
    }
}

fn is_stack_overflow_addr(addr: usize) -> bool {
    if addr < 4096 {
        return false;
    }
    let low = MAIN_STACK_BOUNDS[0].load(Ordering::Acquire);
    let high = MAIN_STACK_BOUNDS[1].load(Ordering::Acquire);
    low > 0 && high > low && addr >= low.saturating_sub(65_536) && addr <= low.saturating_add(32_768)
}

fn siginfo_fault_addr(info: *mut libc::siginfo_t) -> usize {
    if info.is_null() {
        return 0;
    }
    #[cfg(target_os = "linux")]
    // SAFETY: private helper called only from `on_fatal_signal` (`SA_SIGINFO`) with the kernel's
    // `siginfo_t` pointer, checked non-null above; `si_addr` reads a POD pointer field.
    unsafe {
        (*info).si_addr().addr()
    }
    #[cfg(not(target_os = "linux"))]
    // SAFETY: private helper called only from `on_fatal_signal` (`SA_SIGINFO`) with the kernel's
    // `siginfo_t` pointer, checked non-null above.
    unsafe {
        (*info).si_addr.addr()
    }
}

pub(in super::super) fn arm_fault_log(logs: Option<PathBuf>) {
    let Some(logs) = logs else { return };
    FAULT_LOG_PATH.init(&logs.join("last-fault.txt"));
    LOGS_DIR_PATH.init(&logs);
    LOGS_DIR.set(logs).ok();
}

fn open_fault_log_raw(try_mkdir: bool) -> libc::c_int {
    let Some(path) = FAULT_LOG_PATH.as_ptr() else { return -1 };
    let fresh = !FAULT_LOG_WROTE.swap(true, Ordering::AcqRel);
    let flags = libc::O_WRONLY
        | libc::O_CREAT
        | if fresh { libc::O_TRUNC } else { libc::O_APPEND }
        | libc::O_NOFOLLOW
        | libc::O_CLOEXEC;
    // SAFETY: `path` and `LOGS_DIR_PATH` are frozen `'static` NUL-terminated paths published in
    // `init_hooks()`; `open` and `mkdir` are POSIX async-signal-safe syscalls.
    unsafe {
        let mut fd = libc::open(path, flags, 0o600);
        if fd < 0 && try_mkdir && let Some(dir) = LOGS_DIR_PATH.as_ptr() {
            let _ = libc::mkdir(dir, 0o700);
            fd = libc::open(path, flags, 0o600);
        }
        if fd < 0 && fresh {
            FAULT_LOG_WROTE.store(false, Ordering::Release);
        }
        fd
    }
}

/// Pre-creates `<logs>` once off the UI thread during `open_once()` so panic and signal
/// handlers never call `create_dir_all` or touch `OnceLock`.
pub(in super::super) fn prepare_fault_log_dir() {
    if let Some(dir) = LOGS_DIR.get() {
        std::fs::create_dir_all(dir).ok();
    }
}

pub(in super::super) fn fault_log_written_this_process() -> bool {
    FAULT_LOG_WROTE.load(Ordering::Acquire)
}

/// Writes the panic header without calling `backtrace`/`dladdr`, keeping `last-fault.txt` writes
/// free of dynamic-loader locks on Unix.
pub(in super::super) fn write_panic_stack(header: &[u8]) {
    write_fault_log_file(header);
}

fn write_fault_log_file(text: &[u8]) {
    let fd = open_fault_log_raw(true);
    if fd >= 0 {
        write_all_raw(fd, text);
        // SAFETY: `fd` was just opened by `open_fault_log_raw` and is closed once here.
        unsafe {
            let _ = libc::close(fd);
        }
    }
}

fn signal_name(sig: libc::c_int) -> &'static [u8] {
    match sig {
        libc::SIGSEGV => b"SIGSEGV",
        libc::SIGBUS => b"SIGBUS",
        libc::SIGABRT => b"SIGABRT",
        libc::SIGILL => b"SIGILL",
        libc::SIGFPE => b"SIGFPE",
        libc::SIGTRAP => b"SIGTRAP",
        _ => b"SIG",
    }
}

fn write_signal_fault_log(sig: libc::c_int, addr: usize) {
    let fd = open_fault_log_raw(true);
    if fd < 0 {
        return;
    }
    let mut buf = [0u8; 192];
    let mut len = 0usize;
    let mut push = |bytes: &[u8]| {
        let cap = buf.len() - 1;
        let take = bytes.len().min(cap - len);
        buf[len..len + take].copy_from_slice(&bytes[..take]);
        len += take;
    };
    push(b"opencode-rune ");
    push(crate::updater::build_version().as_bytes());
    push(b": fatal signal ");
    push(signal_name(sig));
    push(b"(");
    let mut dec = [0u8; 12];
    let mut n = if sig < 0 { 0u32 } else { sig as u32 };
    let mut at = dec.len();
    loop {
        at -= 1;
        dec[at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    push(&dec[at..]);
    push(b")");
    let mut iso = [0u8; 20];
    let iso_len = super::super::fault_log::format_utc_iso(now_unix_ms(), &mut iso);
    if iso_len > 0 {
        push(b" at=");
        push(&iso[..iso_len]);
    }
    if addr != 0 {
        push(b" at 0x");
        let mut hex = [0u8; 16];
        let v = addr as u64;
        for (i, slot) in hex.iter_mut().enumerate() {
            let nibble = ((v >> ((15 - i) * 4)) & 0xF) as usize;
            *slot = b"0123456789ABCDEF"[nibble];
        }
        push(&hex);
    }
    buf[len] = b'\n';
    len += 1;
    write_all_raw(fd, &buf[..len]);
    // SAFETY: `fd` was just opened by `open_fault_log_raw` and is closed once here.
    unsafe {
        let _ = libc::close(fd);
    }
}

extern "C" fn on_fatal_signal(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    _ucontext: *mut core::ffi::c_void,
) {
    let addr = siginfo_fault_addr(info);
    let (short, avail) = commit_short_and_avail();
    let tag = if (sig == libc::SIGSEGV || sig == libc::SIGBUS) && is_stack_overflow_addr(addr) {
        if short { TAG_OUT_OF_MEMORY } else { TAG_STACK_OVERFLOW }
    } else if sig == libc::SIGABRT && short {
        TAG_OUT_OF_MEMORY
    } else {
        TAG_FATAL
    };
    record_fault_signal(tag, FLAG_OS_EXCEPTION, sig as u32, 0, avail);
    write_signal_fault_log(sig, addr);
    // Restore default disposition via async-signal-safe `sigaction(sig, SIG_DFL)` (belt-and-
    // suspenders on top of `SA_RESETHAND`). For kernel-generated synchronous faults (positive
    // `si_code`), returning re-executes the faulting instruction so macOS ReportCrash `.ips` and
    // Linux crash dumps capture the exact faulting thread state (`#2778`). For `SIGABRT`,
    // `SIGTRAP`, or `kill()`-delivered signals, unblock `sig` and `raise(sig)`.
    let kernel_fault = is_kernel_generated_fault(sig, info);
    // SAFETY: `dfl` and `set` are zero-initialisable POD structs; `sigemptyset`, `sigaction`,
    // `sigaddset`, `sigprocmask`, and `raise` are POSIX async-signal-safe syscalls.
    unsafe {
        let mut dfl: libc::sigaction = core::mem::zeroed();
        dfl.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&raw mut dfl.sa_mask);
        let _ = libc::sigaction(sig, &raw const dfl, core::ptr::null_mut());
        if !kernel_fault {
            let mut set: libc::sigset_t = core::mem::zeroed();
            libc::sigemptyset(&raw mut set);
            libc::sigaddset(&raw mut set, sig);
            let _ = libc::sigprocmask(libc::SIG_UNBLOCK, &raw const set, core::ptr::null_mut());
            let _ = libc::raise(sig);
        }
    }
    if kernel_fault {
        return;
    }
    // SAFETY: `_exit` is POSIX async-signal-safe and immediately terminates the process.
    unsafe {
        libc::_exit(128 + sig);
    }
}

/// Whether `sig` is a synchronous fault the kernel generated for this thread, so returning from
/// the handler re-executes the faulting instruction instead of leaving the handler hanging.
fn is_kernel_generated_fault(sig: libc::c_int, info: *mut libc::siginfo_t) -> bool {
    if sig != libc::SIGSEGV && sig != libc::SIGBUS && sig != libc::SIGILL && sig != libc::SIGFPE {
        return false;
    }
    if info.is_null() {
        return false;
    }
    // SAFETY: private helper called only from `on_fatal_signal` (`SA_SIGINFO`) with the kernel's
    // `siginfo_t` pointer, checked non-null above; `si_code` reads a POD integer field. Positive
    // codes come from the kernel or a synchronous hardware fault; `SI_USER`/`SI_QUEUE` are <= 0.
    let code = unsafe { (*info).si_code };
    code > 0
}

pub(in super::super) fn commit_short_and_avail() -> (bool, u64) {
    (false, u64::MAX)
}

pub(in super::super) fn open_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

pub(in super::super) fn into_raw_fd(file: std::fs::File) -> isize {
    use std::os::fd::IntoRawFd as _;
    file.into_raw_fd() as isize
}

fn write_all_raw(fd: libc::c_int, buf: &[u8]) {
    let mut offset = 0usize;
    let mut retries = 0u8;
    while offset < buf.len() {
        let slice = &buf[offset..];
        // SAFETY: `fd` is a valid open descriptor, `slice` points to initialized stack bytes, and
        // `write` is POSIX async-signal-safe.
        let n = unsafe { libc::write(fd, slice.as_ptr().cast(), slice.len()) };
        if n > 0 {
            offset = offset.saturating_add(n as usize);
            continue;
        }
        if n < 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
            && retries < 8
        {
            retries += 1;
            continue;
        }
        break;
    }
}

fn read_all_raw(fd: libc::c_int, buf: &mut [u8]) -> bool {
    let mut offset = 0usize;
    let mut retries = 0u8;
    while offset < buf.len() {
        let slice = &mut buf[offset..];
        // SAFETY: `fd` is a valid open descriptor, `slice` is writable stack storage, and
        // `read` is POSIX async-signal-safe.
        let n = unsafe { libc::read(fd, slice.as_mut_ptr().cast(), slice.len()) };
        if n > 0 {
            offset = offset.saturating_add(n as usize);
            continue;
        }
        if n < 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
            && retries < 8
        {
            retries += 1;
            continue;
        }
        return false;
    }
    true
}

pub(in super::super) fn open_raw_emergency() -> isize {
    let Some(path) = RECORD_PATH.as_ptr() else { return -1 };
    // SAFETY: `path` is a frozen `'static` NUL-terminated path published in `init_hooks()`; `open`
    // is POSIX async-signal-safe, and `O_NOFOLLOW | O_CLOEXEC` prevents symlink traversal and fd
    // inheritance.
    let fd = unsafe {
        libc::open(
            path,
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    fd as isize
}

pub(in super::super) fn write_raw_truncate_emergency(buf: &[u8; RECORD_BYTES]) {
    let Some(path) = RECORD_PATH.as_ptr() else { return };
    // SAFETY: `path` is a frozen `'static` NUL-terminated path published in `init_hooks()`; `open`,
    // `write`, and `close` are POSIX async-signal-safe syscalls. `O_WRONLY | O_CREAT | O_TRUNC |
    // O_NOFOLLOW | O_CLOEXEC` atomically truncates a non-symlink target without heap allocation.
    unsafe {
        let fd = libc::open(
            path,
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        );
        if fd >= 0 {
            write_all_raw(fd, buf);
            let _ = libc::close(fd);
        }
    }
}

pub(in super::super) fn read_raw(fd: isize, buf: &mut [u8; RECORD_BYTES]) -> bool {
    if fd < 0 {
        return false;
    }
    let raw = fd as libc::c_int;
    // SAFETY: `raw` is a valid open descriptor from `open_raw_emergency`, and `lseek` is POSIX
    // async-signal-safe.
    if unsafe { libc::lseek(raw, 0, libc::SEEK_SET) } < 0 {
        return false;
    }
    read_all_raw(raw, buf)
}

pub(in super::super) fn close_raw(fd: isize) {
    if fd < 0 {
        return;
    }
    // SAFETY: called once on a temporary file descriptor returned by `open_raw_emergency` or
    // `try_lock_profile_lease`; `close` is POSIX async-signal-safe.
    unsafe {
        let _ = libc::close(fd as libc::c_int);
    }
}

/// Non-blocking profile lease probe called strictly outside POSIX signal handlers
/// (`init_hooks`, `take_skip_restore`, panic/OOM hooks).
pub(in super::super) fn try_lock_profile_lease() -> LeaseProbe {
    let Some(path) = LEASE_PATH.as_ptr() else { return LeaseProbe::Unchecked };
    // SAFETY: `path` is a frozen `'static` NUL-terminated path published in `init_hooks()`; `open`,
    // `flock`, and `close` are raw syscalls with zero heap allocation and `O_NOFOLLOW` prevents
    // symlink traversal.
    unsafe {
        let mut fd = libc::open(
            path,
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        );
        if fd < 0 {
            fd = libc::open(path, libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
            if fd < 0 {
                return LeaseProbe::Unchecked;
            }
        }
        if libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) == 0 {
            return LeaseProbe::Held(LeaseGuard(fd as isize));
        }
        let err = std::io::Error::last_os_error().raw_os_error();
        #[allow(unreachable_patterns)]
        let busy = matches!(err, Some(libc::EWOULDBLOCK) | Some(libc::EAGAIN));
        let _ = libc::close(fd);
        if busy { LeaseProbe::Busy } else { LeaseProbe::Unchecked }
    }
}

pub(in super::super) fn write_skip_sentinel(tag: u8, session_hash: u64) {
    let Some(path) = SKIP_PATH.as_ptr() else { return };
    let mut buf = [0u8; SKIP_BYTES];
    buf[0..4].copy_from_slice(&SKIP_MAGIC.to_le_bytes());
    buf[4] = tag;
    buf[8..16].copy_from_slice(&session_hash.to_le_bytes());
    // SAFETY: `path` is a frozen `'static` NUL-terminated path published in `init_hooks()`, `buf`
    // holds `SKIP_BYTES` initialized bytes, `fd` is checked `>= 0` before writing and closed once,
    // and `open`/`write`/`close` are POSIX async-signal-safe with `O_NOFOLLOW`.
    unsafe {
        let fd = libc::open(
            path,
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        );
        if fd >= 0 {
            write_all_raw(fd, &buf);
            let _ = libc::close(fd);
        }
    }
}

pub(in super::super) fn write_raw(fd: isize, buf: &[u8; RECORD_BYTES]) {
    if fd < 0 {
        return;
    }
    let raw = fd as libc::c_int;
    // SAFETY: `raw` is a valid open descriptor owned by `RECORD_FD` or the emergency open, and
    // `lseek` is POSIX async-signal-safe.
    if unsafe { libc::lseek(raw, 0, libc::SEEK_SET) } < 0 {
        return;
    }
    write_all_raw(raw, buf);
    // SAFETY: `raw` is a valid open descriptor owned by `RECORD_FD` or the emergency open, and
    // `ftruncate` is POSIX async-signal-safe.
    unsafe {
        let _ = libc::ftruncate(raw, RECORD_BYTES as libc::off_t);
    }
}

#[cfg(debug_assertions)]
pub(in super::super) fn wait_drill_go(go: &Path) {
    loop {
        if go.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

#[cfg(debug_assertions)]
pub(in super::super) fn raise_access_violation() {
    // SAFETY: this debug-only drill faults on purpose. It maps a fresh `PROT_NONE` region that
    // nothing else refers to and reads from the middle of it, so the kernel delivers `SIGSEGV`
    // with a real fault address for `on_fatal_signal` to record. A raised signal would carry none.
    unsafe {
        #[cfg(target_os = "macos")]
        const ANON: libc::c_int = libc::MAP_ANON;
        #[cfg(not(target_os = "macos"))]
        const ANON: libc::c_int = libc::MAP_ANONYMOUS;
        let page = libc::mmap(
            core::ptr::null_mut(),
            262_144,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | ANON,
            -1,
            0,
        );
        if page != libc::MAP_FAILED {
            let _ = core::ptr::read_volatile(page.cast::<u8>().add(131_072));
        } else {
            libc::abort();
        }
    }
}
