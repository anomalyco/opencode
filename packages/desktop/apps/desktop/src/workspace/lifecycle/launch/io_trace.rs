//! `--launch-trace-io`: every file open, attribute read, directory scan, delete and rename, every
//! process start, socket connect and name lookup the app's own code makes, and every DLL the
//! process loads, with the thread, the time (ns since the process was created), how long the call
//! took, and the first frames of the app's or Rune's code that made it (file:line, from the
//! exe's line tables). The list goes into the `--launch-trace` line as `io`, for the boot and quit
//! inventories (`harness\perf\launch-bench.ts inventory`).
//!
//! It records by pointing this exe's import table at wrappers, so it sees what the app and every
//! crate linked into it call, not what system DLLs do on their own (DirectWrite, Direct3D and the
//! GPU driver open their files through their own imports; their DLL loads still show). Recording
//! captures each call's return addresses, so a run with it is for the inventory, never for timing.
//!
//! **Nothing in a hook takes a lock, allocates, or calls the loader or the symbol engine**, on any
//! thread: a hook can run while another thread holds the loader lock (a DLL loading, a COM thread
//! starting), and a backtrace or a mutex there stopped the app at quit (the GPU thread's driver
//! loads, then the taskbar's and toasts' threads). Each call goes into a slot of a ring made at
//! [`start`], claimed with one atomic add, its path copied in and its frames taken raw
//! (`RtlCaptureStackBackTrace`); [`take`] resolves the frames to `file:line` (dbghelp) after the run.

#![allow(unsafe_code)]

use std::cell::{Cell, UnsafeCell};
use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use rune::time::Instant;

/// One call the app made.
pub struct Call {
    pub at: Instant,
    pub took_ns: u64,
    pub tid: u32,
    pub op: &'static str,
    pub path: String,
    pub ok: bool,
}

/// Calls a run keeps; later ones are counted in [`stats`] and dropped.
const SLOTS: usize = 16_384;
/// UTF-16 units of a path kept per call.
const PATH: usize = 300;
/// Return addresses kept per call.
const FRAMES: usize = 24;

/// A call as a hook writes it: plain data, no heap.
#[derive(Clone, Copy)]
struct Entry {
    at: Instant,
    took_ns: u64,
    tid: u32,
    op: &'static str,
    ok: bool,
    path_len: u16,
    path: [u16; PATH],
    frames_len: u8,
    frames: [*mut c_void; FRAMES],
}

struct Ring {
    slots: Box<[UnsafeCell<MaybeUninit<Entry>>]>,
    ready: Box<[AtomicBool]>,
    next: AtomicUsize,
}

// SAFETY: each slot is written by the one thread that claimed its index (`next`), and read only
// after its `ready` flag is published (Release/Acquire).
unsafe impl Send for Ring {}
// SAFETY: concurrent readers synchronize slot publication through `ready[i]` Release/Acquire.
unsafe impl Sync for Ring {}

static RING: OnceLock<Ring> = OnceLock::new();
/// The hooks' own cost: calls timed and nanoseconds spent recording them (beyond the real call).
static COST_CALLS: AtomicU64 = AtomicU64::new(0);
static COST_NS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Inside a wrapper: calls the recorder itself makes go straight through.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

/// Restores `BUSY` on normal exit or unwind so a panicking callback or symbol lookup never leaves
/// this thread's recorder permanently suppressed.
struct BusyGuard {
    prev: bool,
}

impl BusyGuard {
    #[inline]
    fn enter() -> Self {
        Self { prev: BUSY.with(|b| b.replace(true)) }
    }

    #[inline]
    fn try_enter() -> Option<Self> {
        BUSY.with(|b| (!b.replace(true)).then(|| Self { prev: false }))
    }
}

impl Drop for BusyGuard {
    #[inline]
    fn drop(&mut self) {
        BUSY.with(|b| b.set(self.prev));
    }
}

/// Starts recording when `--launch-trace-io` is given. First thing in `main`, before any other
/// thread runs: the ring is allocated here, never in a hook.
pub fn start() {
    if !crate::flag("--launch-trace-io") {
        return;
    }
    RING.set(Ring {
        slots: (0..SLOTS).map(|_| UnsafeCell::new(MaybeUninit::uninit())).collect(),
        ready: (0..SLOTS).map(|_| AtomicBool::new(false)).collect(),
        next: AtomicUsize::new(0),
    })
    .ok();
    // SAFETY: patches this module's own import table before any other thread runs.
    unsafe {
        hook_imports();
        watch_dll_loads();
    }
}

/// Calls dropped because the ring was full, and the hooks' mean cost per call in ns.
pub fn stats() -> (usize, u64) {
    let dropped = RING.get().map_or(0, |r| r.next.load(Ordering::Relaxed).saturating_sub(SLOTS));
    let calls = COST_CALLS.load(Ordering::Relaxed);
    (dropped, COST_NS.load(Ordering::Relaxed).checked_div(calls).unwrap_or(0))
}

/// Every call so far, oldest first, each with the app frames that made it (resolved now).
pub fn take() -> Vec<(Call, Vec<String>)> {
    let Some(ring) = RING.get() else { return Vec::new() };
    let _busy = BusyGuard::enter();
    let n = ring.next.load(Ordering::Acquire).min(SLOTS);
    let entries: Vec<Entry> = (0..n)
        .filter(|&i| ring.ready[i].load(Ordering::Acquire))
        // SAFETY: a ready slot was fully initialized in place before its flag was published.
        .map(|i| unsafe { (*ring.slots[i].get()).assume_init() })
        .collect();
    let symbols = Symbols::new();
    entries
        .iter()
        .map(|e| {
            let call = Call { at: e.at, took_ns: e.took_ns, tid: e.tid, op: e.op, path: String::from_utf16_lossy(&e.path[..e.path_len as usize]), ok: e.ok };
            (call, symbols.sites(&e.frames[..e.frames_len as usize]))
        })
        .collect()
}

/// What a call names, read from the wrapped API's own arguments when the slot is written.
#[derive(Clone, Copy)]
enum Name {
    Wide(*const u16),
    Rename(*const u16, *const u16),
    Unicode(*const c_void),
    Ansi(*const u8),
    Socket(*const u8, i32),
}

/// Writes a call into the next slot in place: one atomic add, direct field writes, and a raw stack
/// capture. No lock, no allocation, no ~832 B stack `Entry` copy, and no loader or symbol call, so
/// it may run safely on tight stacks while any thread holds the loader lock.
fn record(op: &'static str, name: Name, started: Instant, ok: bool) {
    let took_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let Some(ring) = RING.get() else { return };
    let i = ring.next.fetch_add(1, Ordering::Relaxed);
    if i >= SLOTS {
        return;
    }
    // SAFETY: no arguments; it reads the calling thread's id.
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    // SAFETY: slot `i` is uniquely claimed by this thread (`fetch_add`), `MaybeUninit<Entry>` is
    // `#[repr(transparent)]` over `Entry`, every field (including full `path` and `frames` arrays)
    // is initialized via `&raw mut` before `ready[i]` is Release-stored, and each `name` pointer is
    // the wrapped API's argument read unaligned.
    unsafe {
        let slot = ring.slots[i].get().cast::<Entry>();
        (&raw mut (*slot).at).write(started);
        (&raw mut (*slot).took_ns).write(took_ns);
        (&raw mut (*slot).tid).write(tid);
        (&raw mut (*slot).op).write(op);
        (&raw mut (*slot).ok).write(ok);
        let path_ptr = (&raw mut (*slot).path).cast::<u16>();
        path_ptr.write_bytes(0, PATH);
        let path_len = copy_name_raw(name, path_ptr) as u16;
        (&raw mut (*slot).path_len).write(path_len);
        let frames_ptr = (&raw mut (*slot).frames).cast::<*mut c_void>();
        frames_ptr.write_bytes(0, FRAMES);
        let captured = windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            2,
            FRAMES as u32,
            frames_ptr,
            std::ptr::null_mut(),
        );
        (&raw mut (*slot).frames_len).write(captured.min(FRAMES as u16) as u8);
    }
    ring.ready[i].store(true, Ordering::Release);
}

/// Runs `f` as a recorded call unless this thread is already recording, and keeps the
/// recording's own cost.
fn traced<R>(f: impl FnOnce() -> R, done: impl FnOnce(&R, Instant)) -> R {
    let Some(_busy) = BusyGuard::try_enter() else {
        return f();
    };
    let started = Instant::now();
    let r = f();
    let returned = Instant::now();
    done(&r, started);
    COST_NS.fetch_add(u64::try_from(returned.elapsed().as_nanos()).unwrap_or(0), Ordering::Relaxed);
    COST_CALLS.fetch_add(1, Ordering::Relaxed);
    r
}

/// Copies what `name` points at into `out` (`PATH` UTF-16 units); returns the units written.
unsafe fn copy_name_raw(name: Name, out: *mut u16) -> usize {
    let mut n = 0;
    let mut put = |u: u16| {
        if n < PATH {
            // SAFETY: `n < PATH` and `out` points to `PATH` writable `u16` slots.
            unsafe { out.add(n).write(u) };
            n += 1;
        }
    };
    // SAFETY: the caller's pointers, as `record` documents; multi-byte fields are read unaligned
    // so failed syscalls on misaligned caller buffers cannot trigger Rust alignment UB.
    unsafe {
        match name {
            Name::Wide(p) => wide_into(p, &mut put),
            Name::Rename(from, to) => {
                wide_into(from, &mut put);
                " -> ".encode_utf16().for_each(&mut put);
                wide_into(to, &mut put);
            }
            Name::Unicode(s) => {
                if !s.is_null() {
                    // A UNICODE_STRING: u16 Length (bytes), u16 MaximumLength, pointer Buffer.
                    let buf_off = if cfg!(target_pointer_width = "64") { 8 } else { 4 };
                    let len = usize::from(s.cast::<u16>().read_unaligned()) / 2;
                    let buf = s.cast::<u8>().add(buf_off).cast::<*const u16>().read_unaligned();
                    if !buf.is_null() {
                        (0..len).for_each(|i| put(buf.add(i).read_unaligned()));
                    }
                }
            }
            Name::Ansi(p) => {
                if !p.is_null() {
                    (0..).map(|i| *p.add(i)).take_while(|&b| b != 0).for_each(|b| put(u16::from(b)));
                }
            }
            Name::Socket(addr, len) => socket_into(addr, len, &mut put),
        }
    }
    n
}

/// A NUL-terminated UTF-16 string, unit by unit.
unsafe fn wide_into(p: *const u16, put: &mut impl FnMut(u16)) {
    if p.is_null() {
        return;
    }
    // SAFETY: the caller passes a NUL-terminated string; read unaligned in case the wrapped call rejected alignment.
    unsafe { (0..).map(|i| p.add(i).read_unaligned()).take_while(|&u| u != 0).for_each(put) }
}

/// `127.0.0.1:4096` or `[::1]:4096`, written without allocating.
unsafe fn socket_into(addr: *const u8, len: i32, put: &mut impl FnMut(u16)) {
    if addr.is_null() || len < 8 {
        return;
    }
    let num = |v: u32, put: &mut dyn FnMut(u16)| {
        let mut digits = [0u16; 10];
        let (mut k, mut v) = (0, v);
        loop {
            digits[k] = b'0' as u16 + (v % 10) as u16;
            k += 1;
            v /= 10;
            if v == 0 { break; }
        }
        (0..k).rev().for_each(|i| put(digits[i]));
    };
    // SAFETY: the caller's SOCKADDR is `len` bytes; `sa_family` is read unaligned because `connect`
    // can fail with `SOCKET_ERROR` (`-1`) on an unaligned buffer.
    unsafe {
        let family = addr.cast::<u16>().read_unaligned();
        let port = u16::from_be_bytes([*addr.add(2), *addr.add(3)]);
        match family {
            2 => {
                for k in 0..4 {
                    if k > 0 { put(u16::from(b'.')); }
                    num(u32::from(*addr.add(4 + k)), put);
                }
            }
            23 if len >= 24 => {
                put(u16::from(b'['));
                for k in 0..8 {
                    if k > 0 { put(u16::from(b':')); }
                    let group = u16::from_be_bytes([*addr.add(8 + 2 * k), *addr.add(9 + 2 * k)]);
                    for shift in [12, 8, 4, 0] {
                        let d = ((group >> shift) & 0xf) as u8;
                        put(u16::from(if d < 10 { b'0' + d } else { b'a' + d - 10 }));
                    }
                }
                put(u16::from(b']'));
            }
            _ => return,
        }
        put(u16::from(b':'));
        num(u32::from(port), put);
    }
}

/// dbghelp for this process, opened in [`take`] after the run and closed when dropped.
struct Symbols {
    process: windows_sys::Win32::Foundation::HANDLE,
    ok: bool,
}

impl Symbols {
    fn new() -> Symbols {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::Diagnostics::Debug::{SYMOPT_DEFERRED_LOADS, SYMOPT_LOAD_LINES, SymInitializeW, SymSetOptions};
        // SAFETY: this process's pseudo-handle; dbghelp finds its modules and their PDBs itself.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            SymSetOptions(SYMOPT_LOAD_LINES | SYMOPT_DEFERRED_LOADS);
            // The exe's own folder (a copied exe with its PDB beside it), then the path the linker
            // wrote. A process std's backtrace already set up answers false and still resolves.
            let dir: Vec<u16> = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.as_os_str().encode_wide().chain([0]).collect())).unwrap_or_else(|| vec![0]);
            let ok = SymInitializeW(process, dir.as_ptr(), 1) != 0 || std::io::Error::last_os_error().raw_os_error() == Some(87);
            Symbols { process, ok }
        }
    }

    /// The innermost frames in the app's or Rune's code (at most four), as `crate/src/file.rs:line`.
    fn sites(&self, frames: &[*mut c_void]) -> Vec<String> {
        use windows_sys::Win32::System::Diagnostics::Debug::{IMAGEHLP_LINEW64, SymGetLineFromAddrW64};
        if !self.ok {
            return Vec::new();
        }
        let mut out = Vec::new();
        for &pc in frames {
            // SAFETY: an IMAGEHLP_LINEW64 with its size set, filled by dbghelp for address `pc - 1`
            // (inside the call, not after it); its FileName lives until the next dbghelp call.
            let (file, line) = unsafe {
                let mut info: IMAGEHLP_LINEW64 = std::mem::zeroed();
                info.SizeOfStruct = std::mem::size_of::<IMAGEHLP_LINEW64>() as u32;
                let mut displacement = 0u32;
                if SymGetLineFromAddrW64(self.process, (pc.addr() as u64).saturating_sub(1), &raw mut displacement, &raw mut info) == 0 || info.FileName.is_null() {
                    continue;
                }
                let len = (0..).take_while(|&i| *info.FileName.add(i) != 0).count();
                (String::from_utf16_lossy(std::slice::from_raw_parts(info.FileName, len)), info.LineNumber)
            };
            let ours = (file.contains(r"apps\desktop\src") || file.contains(r"\crates\") || file.contains(r"anomalyco\rune") || file.contains("rune-") && file.contains(r"\checkouts\"))
                && !file.contains("io_trace.rs");
            if ours {
                let short = file.rsplit_once(r"\src\").map_or_else(|| file.clone(), |(head, tail)| format!("{}/src/{}", head.rsplit('\\').next().unwrap_or(""), tail.replace('\\', "/")));
                out.push(format!("{short}:{line}"));
                if out.len() == 4 {
                    break;
                }
            }
        }
        out
    }
}

impl Drop for Symbols {
    fn drop(&mut self) {
        // SAFETY: the handle `new` initialised.
        unsafe { windows_sys::Win32::System::Diagnostics::Debug::SymCleanup(self.process) };
    }
}

const INVALID: isize = -1;

macro_rules! original {
    ($slot:ident, $ty:ty) => {
        // SAFETY: the slot holds the import's unpatched IAT function pointer of type `$ty`.
        unsafe { std::mem::transmute::<*mut c_void, $ty>($slot.load(Ordering::Relaxed)) }
    };
}

static CREATE_FILE_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type CreateFileW = unsafe extern "system" fn(*const u16, u32, u32, *const c_void, u32, u32, *mut c_void) -> isize;
unsafe extern "system" fn create_file_w(name: *const u16, access: u32, share: u32, sa: *const c_void, disposition: u32, flags: u32, template: *mut c_void) -> isize {
    let real = original!(CREATE_FILE_W, CreateFileW);
    // SAFETY: the arguments go to the real CreateFileW unchanged.
    traced(|| unsafe { real(name, access, share, sa, disposition, flags, template) }, |&h, t| {
        let op = if disposition == 1 || disposition == 2 || disposition == 4 { "file.create" } else { "file.open" };
        // SAFETY: `name` is CreateFileW's NUL-terminated path.
        record(op, Name::Wide(name), t, h != INVALID);
    })
}

static GET_FILE_ATTRIBUTES_EX_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type GetFileAttributesExW = unsafe extern "system" fn(*const u16, i32, *mut c_void) -> i32;
unsafe extern "system" fn get_file_attributes_ex_w(name: *const u16, level: i32, info: *mut c_void) -> i32 {
    let real = original!(GET_FILE_ATTRIBUTES_EX_W, GetFileAttributesExW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name, level, info) }, |&ok, t| record("file.stat", Name::Wide(name), t, ok != 0))
}

static GET_FILE_ATTRIBUTES_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type GetFileAttributesW = unsafe extern "system" fn(*const u16) -> u32;
unsafe extern "system" fn get_file_attributes_w(name: *const u16) -> u32 {
    let real = original!(GET_FILE_ATTRIBUTES_W, GetFileAttributesW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name) }, |&a, t| record("file.stat", Name::Wide(name), t, a != u32::MAX))
}

static FIND_FIRST_FILE_EX_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type FindFirstFileExW = unsafe extern "system" fn(*const u16, i32, *mut c_void, i32, *const c_void, u32) -> isize;
unsafe extern "system" fn find_first_file_ex_w(name: *const u16, level: i32, data: *mut c_void, search: i32, filter: *const c_void, flags: u32) -> isize {
    let real = original!(FIND_FIRST_FILE_EX_W, FindFirstFileExW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name, level, data, search, filter, flags) }, |&h, t| record("dir.scan", Name::Wide(name), t, h != INVALID))
}

static FIND_FIRST_FILE_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type FindFirstFileW = unsafe extern "system" fn(*const u16, *mut c_void) -> isize;
unsafe extern "system" fn find_first_file_w(name: *const u16, data: *mut c_void) -> isize {
    let real = original!(FIND_FIRST_FILE_W, FindFirstFileW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name, data) }, |&h, t| record("dir.scan", Name::Wide(name), t, h != INVALID))
}

static DELETE_FILE_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type DeleteFileW = unsafe extern "system" fn(*const u16) -> i32;
unsafe extern "system" fn delete_file_w(name: *const u16) -> i32 {
    let real = original!(DELETE_FILE_W, DeleteFileW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name) }, |&ok, t| record("file.delete", Name::Wide(name), t, ok != 0))
}

static MOVE_FILE_EX_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type MoveFileExW = unsafe extern "system" fn(*const u16, *const u16, u32) -> i32;
unsafe extern "system" fn move_file_ex_w(from: *const u16, to: *const u16, flags: u32) -> i32 {
    let real = original!(MOVE_FILE_EX_W, MoveFileExW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(from, to, flags) }, |&ok, t| record("file.rename", Name::Rename(from, to), t, ok != 0))
}

static CREATE_DIRECTORY_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type CreateDirectoryW = unsafe extern "system" fn(*const u16, *const c_void) -> i32;
unsafe extern "system" fn create_directory_w(name: *const u16, sa: *const c_void) -> i32 {
    let real = original!(CREATE_DIRECTORY_W, CreateDirectoryW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name, sa) }, |&ok, t| record("dir.create", Name::Wide(name), t, ok != 0))
}

static READ_FILE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type ReadFile = unsafe extern "system" fn(isize, *mut c_void, u32, *mut u32, *mut c_void) -> i32;
unsafe extern "system" fn read_file(h: isize, buf: *mut c_void, len: u32, read: *mut u32, ov: *mut c_void) -> i32 {
    let real = original!(READ_FILE, ReadFile);
    if BUSY.with(Cell::get) {
        // SAFETY: unchanged arguments.
        return unsafe { real(h, buf, len, read, ov) };
    }
    // Reads go into the totals of the call that opened the handle, not a row each.
    // SAFETY: unchanged arguments.
    let ok = unsafe { real(h, buf, len, read, ov) };
    // SAFETY: `read` is ReadFile's out count when given.
    let n = if read.is_null() { 0 } else { unsafe { read.read_unaligned() } };
    READ_BYTES.fetch_add(n as usize, Ordering::Relaxed);
    READ_CALLS.fetch_add(1, Ordering::Relaxed);
    ok
}

/// ReadFile totals over the app's own calls.
pub static READ_BYTES: AtomicUsize = AtomicUsize::new(0);
pub static READ_CALLS: AtomicUsize = AtomicUsize::new(0);

static CREATE_PROCESS_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type CreateProcessW = unsafe extern "system" fn(*const u16, *mut u16, *const c_void, *const c_void, i32, u32, *const c_void, *const u16, *const c_void, *mut c_void) -> i32;
unsafe extern "system" fn create_process_w(app: *const u16, cmd: *mut u16, pa: *const c_void, ta: *const c_void, inherit: i32, flags: u32, env: *const c_void, dir: *const u16, si: *const c_void, pi: *mut c_void) -> i32 {
    let real = original!(CREATE_PROCESS_W, CreateProcessW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(app, cmd, pa, ta, inherit, flags, env, dir, si, pi) }, |&ok, t| {
        record("process.spawn", Name::Wide(if cmd.is_null() { app } else { cmd }), t, ok != 0)
    })
}

static NT_CREATE_FILE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type NtCreateFile = unsafe extern "system" fn(*mut isize, u32, *const c_void, *mut c_void, *const i64, u32, u32, u32, u32, *const c_void, u32) -> i32;
unsafe extern "system" fn nt_create_file(h: *mut isize, access: u32, oa: *const c_void, io: *mut c_void, size: *const i64, attrs: u32, share: u32, disposition: u32, options: u32, ea: *const c_void, ea_len: u32) -> i32 {
    let real = original!(NT_CREATE_FILE, NtCreateFile);
    // SAFETY: unchanged arguments; OBJECT_ATTRIBUTES holds ObjectName at offset 16 (8 on 32-bit).
    traced(|| unsafe { real(h, access, oa, io, size, attrs, share, disposition, options, ea, ea_len) }, |&status, t| {
        let name_off = if cfg!(target_pointer_width = "64") { 16 } else { 8 };
        // SAFETY: OBJECT_ATTRIBUTES holds ObjectName (a PUNICODE_STRING); read unaligned.
        let name = if oa.is_null() { std::ptr::null() } else { unsafe { oa.cast::<u8>().add(name_off).cast::<*const c_void>().read_unaligned() } };
        record("file.open", Name::Unicode(name), t, status >= 0)
    })
}

static CONNECT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type Connect = unsafe extern "system" fn(usize, *const u8, i32) -> i32;
unsafe extern "system" fn connect(s: usize, addr: *const u8, len: i32) -> i32 {
    let real = original!(CONNECT, Connect);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(s, addr, len) }, |&r, t| {
        // A non-blocking connect returns SOCKET_ERROR (WSAEWOULDBLOCK) while it proceeds.
        record("net.connect", Name::Socket(addr, len), t, r == 0 || r == -1)
    })
}

static GET_ADDR_INFO_EX_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type GetAddrInfoExW = unsafe extern "system" fn(*const u16, *const u16, u32, *const c_void, *const c_void, *mut *mut c_void, *const c_void, *const c_void, *const c_void, *mut isize) -> i32;
unsafe extern "system" fn get_addr_info_ex_w(name: *const u16, service: *const u16, ns: u32, id: *const c_void, hints: *const c_void, result: *mut *mut c_void, timeout: *const c_void, ov: *const c_void, done: *const c_void, handle: *mut isize) -> i32 {
    let real = original!(GET_ADDR_INFO_EX_W, GetAddrInfoExW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name, service, ns, id, hints, result, timeout, ov, done, handle) }, |&r, t| record("net.resolve", Name::Wide(name), t, r == 0))
}

static GET_ADDR_INFO: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type GetAddrInfo = unsafe extern "system" fn(*const u8, *const u8, *const c_void, *mut *mut c_void) -> i32;
unsafe extern "system" fn get_addr_info(name: *const u8, service: *const u8, hints: *const c_void, result: *mut *mut c_void) -> i32 {
    let real = original!(GET_ADDR_INFO, GetAddrInfo);
    // SAFETY: unchanged arguments; `name` is a NUL-terminated ANSI string when given.
    traced(|| unsafe { real(name, service, hints, result) }, |&r, t| {
        record("net.resolve", Name::Ansi(name), t, r == 0)
    })
}

/// The imports wrapped: (name, slot for the original, wrapper).
fn wrappers() -> [(&'static str, &'static AtomicPtr<c_void>, *mut c_void); 14] {
    [
        ("CreateFileW", &CREATE_FILE_W, (create_file_w as CreateFileW) as *mut c_void),
        ("GetFileAttributesExW", &GET_FILE_ATTRIBUTES_EX_W, (get_file_attributes_ex_w as GetFileAttributesExW) as *mut c_void),
        ("GetFileAttributesW", &GET_FILE_ATTRIBUTES_W, (get_file_attributes_w as GetFileAttributesW) as *mut c_void),
        ("FindFirstFileExW", &FIND_FIRST_FILE_EX_W, (find_first_file_ex_w as FindFirstFileExW) as *mut c_void),
        ("FindFirstFileW", &FIND_FIRST_FILE_W, (find_first_file_w as FindFirstFileW) as *mut c_void),
        ("DeleteFileW", &DELETE_FILE_W, (delete_file_w as DeleteFileW) as *mut c_void),
        ("MoveFileExW", &MOVE_FILE_EX_W, (move_file_ex_w as MoveFileExW) as *mut c_void),
        ("CreateDirectoryW", &CREATE_DIRECTORY_W, (create_directory_w as CreateDirectoryW) as *mut c_void),
        ("ReadFile", &READ_FILE, (read_file as ReadFile) as *mut c_void),
        ("CreateProcessW", &CREATE_PROCESS_W, (create_process_w as CreateProcessW) as *mut c_void),
        ("NtCreateFile", &NT_CREATE_FILE, (nt_create_file as NtCreateFile) as *mut c_void),
        ("connect", &CONNECT, (connect as Connect) as *mut c_void),
        ("GetAddrInfoExW", &GET_ADDR_INFO_EX_W, (get_addr_info_ex_w as GetAddrInfoExW) as *mut c_void),
        ("getaddrinfo", &GET_ADDR_INFO, (get_addr_info as GetAddrInfo) as *mut c_void),
    ]
}

/// Points this module's import table entries for [`wrappers`] at the wrappers.
unsafe fn hook_imports() {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    // SAFETY: the PE image this code is in (the exe, or the app's library in a packaged build:
    // the imports the app calls through are that image's), read unaligned by its documented layout
    // (PE32+): e_lfanew at 0x3C, the import directory at optional header + 120 (NT + 24 + 120),
    // descriptors of 20 bytes, preserving pointer provenance across IAT reads and writes.
    unsafe {
        let base = super::image_pages::base();
        let nt = base.add(base.add(0x3c).cast::<u32>().read_unaligned() as usize);
        let import_rva = nt.add(24 + 120).cast::<u32>().read_unaligned() as usize;
        if import_rva == 0 {
            return;
        }
        let mut desc = base.add(import_rva);
        let list = wrappers();
        loop {
            let names_rva = desc.cast::<u32>().read_unaligned() as usize;
            let iat_rva = desc.add(16).cast::<u32>().read_unaligned() as usize;
            if iat_rva == 0 {
                break;
            }
            let names = base.add(if names_rva != 0 { names_rva } else { iat_rva }).cast::<u64>();
            let iat = base.add(iat_rva).cast_mut().cast::<*mut c_void>();
            let mut i = 0;
            loop {
                let entry = names.add(i).read_unaligned();
                if entry == 0 {
                    break;
                }
                if entry & (1 << 63) == 0 {
                    let name = std::ffi::CStr::from_ptr(base.add(entry as usize + 2).cast());
                    if let Some((_, slot, wrapper)) = list.iter().find(|(n, ..)| n.as_bytes() == name.to_bytes()) {
                        let at = iat.add(i);
                        let mut old = 0u32;
                        if VirtualProtect(at.cast(), std::mem::size_of::<*mut c_void>(), PAGE_READWRITE, &raw mut old) != 0 {
                            slot.store(at.read_unaligned(), Ordering::Relaxed);
                            at.write_unaligned(*wrapper);
                            VirtualProtect(at.cast(), std::mem::size_of::<*mut c_void>(), old, &raw mut old);
                        }
                    }
                }
                i += 1;
            }
            desc = desc.add(20);
        }
    }
}

/// Records every DLL the process loads (`LdrRegisterDllNotification`), whoever loads it.
unsafe fn watch_dll_loads() {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    type Register = unsafe extern "system" fn(u32, unsafe extern "system" fn(u32, *const c_void, *mut c_void), *mut c_void, *mut *mut c_void) -> i32;
    unsafe extern "system" fn loaded(reason: u32, data: *const c_void, _: *mut c_void) {
        if reason != 1 {
            return;
        }
        let Some(_busy) = BusyGuard::try_enter() else {
            return;
        };
        // The loader lock is held here: `record` takes no lock and loads nothing.
        let name_off = if cfg!(target_pointer_width = "64") { 8 } else { 4 };
        // SAFETY: LDR_DLL_LOADED_NOTIFICATION_DATA: Flags, then FullDllName (PCUNICODE_STRING); read unaligned.
        let name = if data.is_null() {
            std::ptr::null()
        } else {
            unsafe { data.cast::<u8>().add(name_off).cast::<*const c_void>().read_unaligned() }
        };
        record("dll.load", Name::Unicode(name), Instant::now(), true);
    }
    // SAFETY: ntdll's documented export, looked up by name and called with its signature.
    unsafe {
        let ntdll = GetModuleHandleW(windows_sys::core::w!("ntdll.dll"));
        let Some(register) = GetProcAddress(ntdll, c"LdrRegisterDllNotification".as_ptr().cast()) else { return };
        let register: Register = std::mem::transmute(register);
        let mut cookie = std::ptr::null_mut();
        register(0, loaded, std::ptr::null_mut(), &raw mut cookie);
    }
}
