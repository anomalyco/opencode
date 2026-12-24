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
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use rune::time::Instant;

mod hooks;
mod symbols;

use self::symbols::Symbols;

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
        hooks::hook_imports();
        hooks::watch_dll_loads();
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

/// ReadFile totals over the app's own calls.
pub static READ_BYTES: AtomicUsize = AtomicUsize::new(0);
pub static READ_CALLS: AtomicUsize = AtomicUsize::new(0);
