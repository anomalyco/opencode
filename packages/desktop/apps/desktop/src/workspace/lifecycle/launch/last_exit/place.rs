//! Where a fatal exception happened, said by the process that had it (Windows).
//!
//! `last-exit.bin` records that a session ended with an exception, and its code. This adds the
//! place: the faulting instruction and the frames above it as `library+offset`, written to
//! `<logs>/last-fault.txt` (the newest fault only) and to stderr before the process ends. It needs
//! no debugger and no report from Windows: a launch from a script inherits an error mode in which
//! Windows writes none, and a fault in a launch's first half second comes before the profile's
//! own record can be written. A headless run writes it too.
//!
//! It runs inside the unhandled-exception filter of a process that may be short of stack or heap
//! and may hold any lock: one faulting thread only, fixed buffers, no allocation, no lock of the
//! app's, and no call that takes the loader's lock. A library is found with `RtlPcToFileHeader`
//! (the table exception dispatch read to get here) and named by the file its image is mapped from
//! (`NtQueryVirtualMemory`), of which only the last path component is written: never a folder,
//! so never a user's name. An offset is turned into a function with the build's debug file.
//!
//! The unhandled-exception filter is the last frame handler on a thread's stack, so Windows calls
//! it only when it can walk that stack down to the thread's start. A fault that leaves the stack
//! unwalkable (a jump through a bad pointer into the middle of code, a smashed stack) ends the
//! process with its code and no call. `OPENCODE_RUNE_FAULT_FIRST_CHANCE=1` is a diagnostic arm for
//! that: a vectored handler, which Windows calls before it walks anything, writes the same fields
//! marked `first chance` for the codes that are fatal when unhandled, at most eight a process. It
//! is off unless set, because a first-chance exception may be one that some frame then handles.
#![allow(unsafe_code)]

use core::cell::UnsafeCell;
use core::ffi::c_void;
#[cfg(target_arch = "x86_64")]
use core::mem::MaybeUninit;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_APPEND_DATA,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetFileAttributesW, GetFileInformationByHandle, INVALID_FILE_ATTRIBUTES, OPEN_ALWAYS,
    SetEndOfFile, WriteFile,
};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{RtlCaptureStackBackTrace, RtlPcToFileHeader};
#[cfg(target_arch = "x86_64")]
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_AMD64, CONTEXT_XSTATE_AMD64, IMAGE_RUNTIME_FUNCTION_ENTRY,
    KNONVOLATILE_CONTEXT_POINTERS, RTL_VIRTUAL_UNWIND_HANDLER_TYPE, RtlLookupFunctionEntry,
    UNW_FLAG_NHANDLER,
};
#[cfg(target_arch = "x86_64")]
use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryVirtualMemory(
        process: HANDLE,
        base: *const c_void,
        class: u32,
        information: *mut c_void,
        length: usize,
        returned: *mut usize,
    ) -> i32;
}

/// `EXCEPTION_POINTERS`.
#[repr(C)]
struct Pointers {
    record: *const c_void,
    context: *const c_void,
}

type Vectored = unsafe extern "system" fn(*const Pointers) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AddVectoredExceptionHandler(first: u32, handler: Option<Vectored>) -> *mut c_void;
    // Declared directly (like `AddVectoredExceptionHandler` above) because `windows-sys` gates
    // `RtlVirtualUnwind` on `Win32_System_Kernel` solely for its unused `EXCEPTION_ROUTINE`
    // return type.
    #[cfg(target_arch = "x86_64")]
    fn RtlVirtualUnwind(
        handler_type: RTL_VIRTUAL_UNWIND_HANDLER_TYPE,
        image_base: u64,
        control_pc: u64,
        function_entry: *const IMAGE_RUNTIME_FUNCTION_ENTRY,
        context_record: *mut CONTEXT,
        handler_data: *mut *mut c_void,
        establisher_frame: *mut u64,
        context_pointers: *mut KNONVOLATILE_CONTEXT_POINTERS,
    ) -> *mut c_void;
}

/// MEMORY_INFORMATION_CLASS `MemoryMappedFilenameInformation`: a `UNICODE_STRING`, then its text.
const MAPPED_FILE_NAME: u32 = 2;

/// `EXCEPTION_RECORD` on 64-bit Windows.
#[repr(C)]
struct Record {
    code: u32,
    _flags: u32,
    _chained: *const Record,
    address: *const c_void,
    parameters: u32,
    information: [usize; 15],
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    _maximum: u16,
    buffer: *const u16,
}

const TEXT: usize = 4096;
/// `RtlCaptureStackBackTrace` takes fewer than 63 frames on the oldest Windows it runs on.
const FRAMES: usize = 62;
/// Frames written, from the faulting one outwards.
const SHOWN: usize = 24;
const _: () = assert!(SHOWN <= FRAMES);
/// The mapped file's name with its device path: 1,120 bytes, aligned for the `UNICODE_STRING`.
const NAME_WORDS: usize = 140;

/// `windows-sys` defines x86_64 `CONTEXT` with 8-byte alignment, while `RtlVirtualUnwind`
/// expects `DECLSPEC_ALIGN(16)` when restoring XMM6–XMM15.
#[cfg(target_arch = "x86_64")]
#[repr(C, align(16))]
struct AlignedContext(CONTEXT);

#[cfg(target_arch = "x86_64")]
const _: () = assert!(
    core::mem::size_of::<CONTEXT>() == 1232 && core::mem::align_of::<AlignedContext>() == 16
);

struct Scratch {
    text: [u8; TEXT],
    frames: [*mut c_void; FRAMES],
    name: [u64; NAME_WORDS],
    /// Copy of the faulting `CONTEXT` for `unwind_context`, kept off the stack so a low-stack
    /// fault (including `STATUS_STACK_OVERFLOW` entering `describe`) does not grow the handler's
    /// frame by 1,232 bytes.
    #[cfg(target_arch = "x86_64")]
    context: MaybeUninit<AlignedContext>,
}

struct Shared(UnsafeCell<Scratch>);
// SAFETY: only the thread that holds `BUSY` (`take`) touches the scratch.
unsafe impl Sync for Shared {}

static SCRATCH: Shared = Shared(UnsafeCell::new(Scratch {
    text: [0; TEXT],
    frames: [core::ptr::null_mut(); FRAMES],
    name: [0; NAME_WORDS],
    #[cfg(target_arch = "x86_64")]
    context: MaybeUninit::zeroed(),
}));
/// One writer at a time holds the scratch (`take`).
static BUSY: AtomicBool = AtomicBool::new(false);
/// Serializes concurrent `last-fault.txt` opens/writes so `WROTE` and truncate/append never race.
static FILE_BUSY: AtomicBool = AtomicBool::new(false);
/// The unhandled exception's record is written: the process ends on it and nothing follows.
static DONE: AtomicBool = AtomicBool::new(false);
/// First-chance records so far (`OPENCODE_RUNE_FAULT_FIRST_CHANCE=1`), of at most `FIRST_CHANCE_MOST`.
static FIRST_CHANCE: AtomicU32 = AtomicU32::new(0);
const FIRST_CHANCE_MOST: u32 = 8;
/// This process has written the file once: what it writes later is added to it.
static WROTE: AtomicBool = AtomicBool::new(false);

pub(super) fn has_written() -> bool {
    WROTE.load(Ordering::Acquire)
}

struct FlagGuard(&'static AtomicBool);

impl FlagGuard {
    fn acquire(flag: &'static AtomicBool) -> Option<Self> {
        for _ in 0..50_000 {
            if flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return Some(Self(flag));
            }
            core::hint::spin_loop();
        }
        None
    }
}

impl Drop for FlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
/// `last-fault.txt` in the log folder, and that folder with the folders above it (outermost
/// first), as NUL-terminated UTF-16, made when the hooks are armed.
static PATHS: OnceLock<(Vec<u16>, Vec<Vec<u16>>)> = OnceLock::new();

/// Names the file a fault is written to. No file I/O: the folder is made, if it must be, by the fault.
pub(super) fn arm(logs: Option<PathBuf>) {
    use std::os::windows::ffi::OsStrExt as _;
    if std::env::var_os("OPENCODE_RUNE_FAULT_FIRST_CHANCE").is_some_and(|v| v == "1") {
        // SAFETY: `first_chance` has the vectored handler's ABI and lives as long as the process.
        unsafe { AddVectoredExceptionHandler(1, Some(first_chance)) };
    }
    let Some(logs) = logs else { return };
    let wide = |path: &Path| path.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    // A launch's first moments, or a headless run: the log folder may not be there yet, nor the
    // one above it. The drive itself is left out.
    let mut folders: Vec<Vec<u16>> = logs.ancestors().filter(|folder| folder.parent().is_some()).map(wide).collect();
    folders.reverse();
    PATHS.set((wide(&logs.join("last-fault.txt")), folders)).ok();
}

/// Text into a fixed buffer; what does not fit is dropped.
struct Out<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl Out<'_> {
    fn bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if let Some(slot) = self.buf.get_mut(self.len) {
                *slot = b;
                self.len += 1;
            }
        }
    }

    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    /// `v` in upper-case hex, at least `digits` long.
    fn hex(&mut self, v: u64, digits: usize) {
        let mut started = false;
        for i in (0..16usize).rev() {
            let nibble = ((v >> (i * 4)) & 0xF) as usize;
            if nibble != 0 || started || i < digits {
                started = true;
                self.bytes(&[b"0123456789ABCDEF"[nibble]]);
            }
        }
    }

    fn dec(&mut self, v: u64) {
        let mut digits = [0u8; 20];
        let mut left = v;
        let mut at = digits.len();
        loop {
            at -= 1;
            digits[at] = b'0' + (left % 10) as u8;
            left /= 10;
            if left == 0 {
                break;
            }
        }
        self.bytes(&digits[at..]);
    }
}

/// `library.dll+0xOFFSET` for an address inside a mapped image, else the bare address.
fn place(out: &mut Out<'_>, name: &mut [u64; NAME_WORDS], pc: *const c_void) {
    let mut base: *mut c_void = core::ptr::null_mut();
    // SAFETY: any address may be asked for; `base` is a valid out-pointer on this stack.
    unsafe { RtlPcToFileHeader(pc, &raw mut base) };
    if base.is_null() {
        out.str("0x");
        out.hex(pc as u64, 16);
        return;
    }
    let bytes = core::mem::size_of_val(name);
    let mut returned = 0usize;
    // SAFETY: `base` is the start of an image mapped in this process; `name` is writable for
    // `bytes` bytes and aligned for the `UNICODE_STRING` the call puts at its start.
    let status = unsafe {
        NtQueryVirtualMemory(GetCurrentProcess(), base, MAPPED_FILE_NAME, name.as_mut_ptr().cast(), bytes, &raw mut returned)
    };
    let mut named = false;
    if status >= 0 {
        // SAFETY: on success `name` begins with a `UNICODE_STRING`; `name` is aligned for it.
        let header = unsafe { &*name.as_ptr().cast::<UnicodeString>() };
        let start = name.as_ptr() as usize;
        let text = header.buffer as usize;
        let len = usize::from(header.length);
        if text >= start && text.checked_add(len).is_some_and(|end| end <= start + bytes) {
            // SAFETY: checked above: `len` bytes of UTF-16 that lie inside `name`.
            let chars = unsafe { core::slice::from_raw_parts(header.buffer, len / 2) };
            // The file's own name: nothing of the folder it is in.
            let tail = chars.iter().rposition(|&c| c == u16::from(b'\\')).map_or(0, |i| i + 1);
            for &c in chars.iter().skip(tail) {
                out.bytes(&[if (0x20..0x7F).contains(&c) { c as u8 } else { b'?' }]);
                named = true;
            }
        }
    }
    if !named {
        out.str("?");
    }
    out.str("+0x");
    out.hex((pc as u64).wrapping_sub(base as u64), 1);
}

/// The scratch for this thread, or false when another writer has not let go of it in time.
fn take() -> bool {
    if let Some(guard) = FlagGuard::acquire(&BUSY) {
        core::mem::forget(guard);
        true
    } else {
        false
    }
}

/// Writes where the exception of `record` (an `EXCEPTION_RECORD`) happened: once a process, by
/// the unhandled-exception filter, on the faulting thread.
///
/// # Safety
/// `record` is null or the `EXCEPTION_RECORD` Windows passed the filter; `context` is null or
/// the accompanying `CONTEXT` for the current thread (never mutated).
pub(super) unsafe fn write(record: *const c_void, context: *const c_void) {
    if record.is_null() || DONE.swap(true, Ordering::AcqRel) || !take() {
        return;
    }
    // The scratch is not given back: the process ends on this record.
    // SAFETY: `take` gave this thread the scratch; `record` and `context` are valid by the
    // caller's contract.
    unsafe { describe(record, context, false) };
}

/// The vectored handler of `OPENCODE_RUNE_FAULT_FIRST_CHANCE=1`: called for every exception
/// before any frame's handler. It writes and lets the search for a handler go on.
unsafe extern "system" fn first_chance(info: *const Pointers) -> i32 {
    const CONTINUE_SEARCH: i32 = 0;
    if info.is_null() {
        return CONTINUE_SEARCH;
    }
    // SAFETY: non-null (checked): the `EXCEPTION_POINTERS` Windows passes a vectored handler.
    let (record, context) = unsafe { ((*info).record, (*info).context) };
    if record.is_null() {
        return CONTINUE_SEARCH;
    }
    // SAFETY: non-null (checked): the system's `EXCEPTION_RECORD` for this exception.
    let code = unsafe { (*record.cast::<Record>()).code };
    // The codes that end the process when nothing handles them.
    if !matches!(code, 0xC000_0005 | 0xC000_001D | 0xC000_0409 | 0xC000_00FD) {
        return CONTINUE_SEARCH;
    }
    if DONE.load(Ordering::Acquire) || FIRST_CHANCE.fetch_add(1, Ordering::AcqRel) >= FIRST_CHANCE_MOST || !take() {
        return CONTINUE_SEARCH;
    }
    // SAFETY: `take` gave this thread the scratch; `record` and `context` are the system's valid
    // pointers for this exception.
    unsafe { describe(record, context, true) };
    BUSY.store(false, Ordering::Release);
    CONTINUE_SEARCH
}

/// Unwinds from a copy of `context` (an x86_64 `CONTEXT`) into `out`, leaving the OS's
/// `ContextRecord` untouched for any prior unhandled-exception filter, WER, or later handler.
///
/// `RtlCaptureStackBackTrace` walks backwards from this handler and stops when the faulting `RIP`
/// is outside every loaded image (such as an indirect `call` to an unmapped or null address) or
/// otherwise cannot be unwound without `.pdata`. Starting from `ContextRecord` lets us pop the
/// return address at `[RSP]` for a leaf frame 0 and keep walking its callers with
/// `RtlLookupFunctionEntry` and `RtlVirtualUnwind`.
///
/// # Safety
/// `context` is null or points to a readable, valid x86_64 `CONTEXT` for the current thread's
/// exception, disjoint from `slot`.
#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
unsafe fn unwind_context(
    context: *const c_void,
    slot: &mut MaybeUninit<AlignedContext>,
    out: &mut [*mut c_void],
) -> usize {
    if context.is_null() || out.is_empty() {
        return 0;
    }
    // `GetCurrentThreadStackLimits` returns the reserved range (`DeallocationStack`..`StackBase`).
    // This handler runs on the faulting thread's stack below every faulting frame, so clamping the
    // lower bound to a local here restricts reads to committed stack pages and avoids a secondary
    // fault on uncommitted or guard pages when `RSP` is corrupted.
    let mut low = 0usize;
    let mut high = 0usize;
    // SAFETY: `low` and `high` are valid, aligned `usize` out-parameters on this stack.
    unsafe { GetCurrentThreadStackLimits(&raw mut low, &raw mut high) };
    let here = (&raw const low).addr();
    let stack_bounds = (low <= here && here < high).then_some((here, high));

    // SAFETY: `slot.as_mut_ptr()` points to a valid, 16-byte-aligned `AlignedContext`; `&raw mut`
    // projects field `0` at offset 0 without creating a reference to uninitialized memory.
    let ctx: *mut CONTEXT = unsafe { &raw mut (*slot.as_mut_ptr()).0 };
    // SAFETY: `context` is a non-null, readable `CONTEXT` disjoint from `slot` (caller's
    // contract); copying as `MaybeUninit<u8>` preserves any uninitialized unused fields and does
    // not require `context` itself to be 16-byte aligned, while `ctx` is.
    unsafe {
        core::ptr::copy_nonoverlapping(
            context.cast::<MaybeUninit<u8>>(),
            ctx.cast::<MaybeUninit<u8>>(),
            core::mem::size_of::<CONTEXT>(),
        );
    }
    // Only the 1,232-byte legacy `CONTEXT` was copied into `slot`, not any trailing `CONTEXT_EX`.
    // Clear the `CONTEXT_XSTATE` bit (`0x40`) while keeping `CONTEXT_AMD64` (`0x0010_0000`) intact
    // so `RtlVirtualUnwind` does not read past `slot` to probe `CONTEXT_EX` at `ctx + 0x4D0`.
    // (`CONTEXT_XSTATE_AMD64` includes `CONTEXT_AMD64`, so do not mask with
    // `!CONTEXT_XSTATE_AMD64`.)
    // SAFETY: `ctx` points to the exclusively owned, 16-byte-aligned copy of the caller's valid
    // `CONTEXT` inside `slot`, so `ContextFlags` is initialized and aligned; raw-place access
    // avoids forming a reference to unused `CONTEXT` fields.
    unsafe {
        let flags = (&raw const (*ctx).ContextFlags).read();
        if (flags & CONTEXT_XSTATE_AMD64) == CONTEXT_XSTATE_AMD64 {
            (&raw mut (*ctx).ContextFlags).write(flags & !(CONTEXT_XSTATE_AMD64 & !CONTEXT_AMD64));
        }
    }

    let valid_slot = |rsp: u64| -> Option<usize> {
        let (lo, hi) = stack_bounds?;
        let addr = usize::try_from(rsp).ok()?;
        if !addr.is_multiple_of(core::mem::align_of::<u64>()) || addr < lo {
            return None;
        }
        addr.checked_add(core::mem::size_of::<u64>()).filter(|&end| end <= hi).map(|_| addr)
    };

    let mut count = 0usize;
    while count < out.len() {
        // SAFETY: `ctx` holds a copy of the caller's valid `CONTEXT` (updated only by
        // `RtlVirtualUnwind` or the writes below); raw-place reads avoid forming a reference to
        // unused `CONTEXT` fields.
        let (rip, rsp) = unsafe { ((&raw const (*ctx).Rip).read(), (&raw const (*ctx).Rsp).read()) };
        // On frame 0, `RIP == 0` can be an indirect call through a null function pointer when
        // `RSP` is a valid stack slot; on later frames `RIP == 0` marks the thread root.
        if rip == 0 && (count > 0 || valid_slot(rsp).is_none()) {
            break;
        }
        out[count] = core::ptr::without_provenance_mut(rip as usize);
        count += 1;
        if count == out.len() {
            break;
        }
        let Some(rsp_addr) = valid_slot(rsp) else {
            break;
        };

        let mut image_base = 0u64;
        // SAFETY: `RtlLookupFunctionEntry` accepts any `control_pc` (including unmapped
        // addresses); `image_base` is a valid out-parameter and a null history table is allowed.
        let entry = unsafe { RtlLookupFunctionEntry(rip, &raw mut image_base, core::ptr::null_mut()) };
        if !entry.is_null() {
            let mut handler_data: *mut c_void = core::ptr::null_mut();
            let mut establisher_frame = 0u64;
            // SAFETY: `entry` and `image_base` came from `RtlLookupFunctionEntry` for `rip`; `ctx`
            // is a 16-byte-aligned writable `CONTEXT` copy with `CONTEXT_XSTATE` cleared (so
            // `RtlVirtualUnwind` does not probe a trailing `CONTEXT_EX` past `slot`) and `Rsp`
            // aligned and inside this thread's committed stack; `handler_data` and
            // `establisher_frame` are valid out-parameters, and `context_pointers` may be null.
            // `RtlVirtualUnwind` does not bounds-check internal `UNWIND_INFO` offsets or a
            // `UWOP_SET_FPREG` frame register against `StackBase`; in `unhandled_filter` SEH has
            // already walked these frames, whereas in opt-in `first_chance` a corrupted frame can
            // still cause a secondary fault (leaving `BUSY` held and suppressing
            // `unhandled_filter`'s `last-fault.txt` write).
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image_base,
                    rip,
                    entry,
                    ctx,
                    &raw mut handler_data,
                    &raw mut establisher_frame,
                    core::ptr::null_mut(),
                );
            }
        } else if count == 1 {
            // Only the faulting frame can be a true x64 leaf function (or the target of an
            // indirect `call` to an unmapped address): callers must have `.pdata`, so stopping on
            // missing `.pdata` for later frames avoids popping raw stack words into the log.
            // SAFETY: `valid_slot` checked that `rsp_addr` is 8-byte aligned and that
            // `rsp_addr..rsp_addr + 8` lies within this thread's committed stack (`here..high`).
            // `with_exposed_provenance` is required because `CONTEXT.Rsp` arrives from the OS as
            // an integer register value.
            let ret = unsafe { core::ptr::with_exposed_provenance::<u64>(rsp_addr).read_volatile() };
            // SAFETY: `ctx` points to the exclusively owned `CONTEXT` inside `slot`.
            unsafe {
                (&raw mut (*ctx).Rip).write(ret);
                (&raw mut (*ctx).Rsp).write(rsp + core::mem::size_of::<u64>() as u64);
            }
        } else {
            break;
        }

        // SAFETY: `ctx` points to the exclusively owned `CONTEXT` inside `slot`.
        let next_rsp = unsafe { (&raw const (*ctx).Rsp).read() };
        // Require strictly increasing, 8-byte-aligned `RSP` within the thread stack to guard
        // against cycles or a corrupted frame pointer.
        if next_rsp <= rsp
            || next_rsp > high as u64
            || !next_rsp.is_multiple_of(core::mem::align_of::<u64>() as u64)
        {
            break;
        }
    }
    count
}

/// The record's text, written out (`emit`).
///
/// # Safety
/// `record` is a valid `EXCEPTION_RECORD`, `context` is null or the accompanying `CONTEXT` for
/// the current thread (never mutated), and the calling thread holds the scratch (`take`).
unsafe fn describe(record: *const c_void, context: *const c_void, first_chance: bool) {
    #[cfg(not(target_arch = "x86_64"))]
    let _ = context;
    // SAFETY: the caller holds the scratch: nothing else reads or writes it meanwhile.
    let scratch = unsafe { &mut *SCRATCH.0.get() };
    let text = &mut scratch.text;
    let frames = &mut scratch.frames;
    let name = &mut scratch.name;
    // SAFETY: the caller's contract: a valid `EXCEPTION_RECORD`.
    let record = unsafe { &*record.cast::<Record>() };
    let mut out = Out { buf: &mut text[..], len: 0 };
    out.str("opencode-rune ");
    out.str(crate::updater::build_version());
    out.str(": ");
    let mut iso = [0u8; 20];
    let iso_len = super::fault_log::format_utc_iso(super::os::now_unix_ms(), &mut iso);
    if iso_len > 0 {
        out.str("at=");
        out.bytes(&iso[..iso_len]);
        out.str(" ");
    }
    out.str(if first_chance { "first chance: exception 0x" } else { "fatal exception 0x" });
    out.hex(u64::from(record.code), 8);
    // An access violation or an in-page error says what it did to which address.
    if matches!(record.code, 0xC000_0005 | 0xC000_0006) && record.parameters >= 2 {
        out.str(match record.information[0] {
            0 => " (read of 0x",
            1 => " (write of 0x",
            8 => " (execute of 0x",
            _ => " (access to 0x",
        });
        out.hex(record.information[1] as u64, 16);
        out.str(")");
    }
    out.str(" on thread ");
    // SAFETY: no parameters, no preconditions.
    out.dec(u64::from(unsafe { GetCurrentThreadId() }));
    out.str(" at ");
    place(&mut out, name, record.address);
    out.str("\n");
    // This thread's stack: on x86_64 unwind directly from `ContextRecord` so an unmapped or null
    // faulting `RIP` keeps its callers; otherwise fall back to `RtlCaptureStackBackTrace` (the
    // filter and exception dispatch on top, then the faulting frames).
    // Not after a stack overflow: the walk needs stack this thread no longer has.
    let frames = if record.code == 0xC000_00FD {
        &frames[..0]
    } else {
        #[cfg(target_arch = "x86_64")]
        let unwound = {
            // SAFETY: `context` is null or the valid `CONTEXT` passed with `record` (caller's
            // contract), disjoint from `scratch.context` which is exclusively owned via `SCRATCH`.
            unsafe { unwind_context(context, &mut scratch.context, &mut frames[..SHOWN]) }
        };
        #[cfg(not(target_arch = "x86_64"))]
        let unwound = 0usize;
        if unwound > 0 {
            // `unwind_context` already starts at `ContextRecord.Rip` with no dispatch frames above.
            &frames[..unwound.min(SHOWN)]
        } else {
            // SAFETY: `frames` is writable for `FRAMES` pointers; the hash is not asked for.
            let captured = usize::from(unsafe {
                RtlCaptureStackBackTrace(0, FRAMES as u32, frames.as_mut_ptr(), core::ptr::null_mut())
            });
            let captured = &frames[..captured.min(FRAMES)];
            // From the faulting instruction on; all of it when the walk did not pass through it.
            let first =
                captured.iter().position(|&frame| frame.cast_const() == record.address).unwrap_or(0);
            &captured[first..]
        }
    };
    for (i, &frame) in frames.iter().take(SHOWN).enumerate() {
        out.str(if i < 10 { "opencode-rune:   #0" } else { "opencode-rune:   #" });
        out.dec(i as u64);
        out.str(" ");
        place(&mut out, name, frame);
        out.str("\n");
    }
    let len = out.len;
    emit(&text[..len]);
}

/// Writes `header` followed by up to `SHOWN` RVA stack frames to `<logs>/last-fault.txt`.
///
/// Used by panics and `SIGABRT`; releases `BUSY` afterward so a follow-on `SIGABRT` or SEH
/// exception during unwind can still capture its own stack. Falls back to `write_file(header)`
/// when `BUSY` is contended so the header line is never dropped.
pub(super) fn write_stack_record(header: &[u8]) {
    if DONE.load(Ordering::Acquire) {
        return;
    }
    let Some(_guard) = FlagGuard::acquire(&BUSY) else {
        write_file(header);
        return;
    };
    if DONE.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: `_guard` holds `BUSY`, giving this thread exclusive access to `SCRATCH`.
    let Scratch { text, frames, name, .. } = unsafe { &mut *SCRATCH.0.get() };
    let mut out = Out { buf: &mut text[..], len: 0 };
    out.bytes(header);
    if out.len == 0 || out.buf[out.len - 1] != b'\n' {
        out.bytes(b"\n");
    }
    // Skip frame 0 (`write_stack_record`); keep `skip + capture < 63` per `FRAMES`.
    // SAFETY: `frames` is writable for `FRAMES - 1` pointers; the hash is not asked for.
    let captured = usize::from(unsafe {
        RtlCaptureStackBackTrace(
            1,
            (FRAMES - 1) as u32,
            frames.as_mut_ptr(),
            core::ptr::null_mut(),
        )
    });
    for (i, &frame) in frames.iter().take(captured.min(FRAMES - 1).min(SHOWN)).enumerate() {
        out.str(if i < 10 { "opencode-rune:   #0" } else { "opencode-rune:   #" });
        out.dec(i as u64);
        out.str(" ");
        place(&mut out, name, frame);
        out.str("\n");
    }
    let len = out.len;
    write_file(&text[..len]);
}

/// To `<logs>/last-fault.txt` (replacing an older process's; added to this process's own).
pub(super) fn write_file(text: &[u8]) {
    let Some(_guard) = FlagGuard::acquire(&FILE_BUSY) else { return };
    let Some((file, folders)) = PATHS.get() else { return };
    let is_blocked_path = || {
        // SAFETY: `file` is a NUL-terminated UTF-16 path that lives as long as the process.
        let attrs = unsafe { GetFileAttributesW(file.as_ptr()) };
        attrs != INVALID_FILE_ATTRIBUTES
            && (attrs & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)) != 0
    };
    if is_blocked_path() {
        return;
    }
    let fresh = !WROTE.load(Ordering::Acquire);
    let open = || {
        // SAFETY: `file` is a NUL-terminated UTF-16 path that lives as long as the process.
        // `FILE_FLAG_OPEN_REPARSE_POINT` prevents following symlinks; `OPEN_ALWAYS` avoids
        // truncating before `GetFileInformationByHandle` verifies the opened handle.
        unsafe {
            CreateFileW(
                file.as_ptr(),
                if fresh { GENERIC_WRITE | FILE_READ_ATTRIBUTES } else { FILE_APPEND_DATA | FILE_READ_ATTRIBUTES },
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                core::ptr::null(),
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                core::ptr::null_mut(),
            )
        }
    };
    let mut handle = open();
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        // The log folder is not there yet: it is made, with what is missing above it (a
        // folder that exists answers with an error, which is ignored).
        for folder in folders {
            // SAFETY: `folder` is a NUL-terminated UTF-16 path that lives as long as the process.
            unsafe { CreateDirectoryW(folder.as_ptr(), core::ptr::null()) };
        }
        if is_blocked_path() {
            return;
        }
        handle = open();
    }
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return;
    }
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` is zero-initialisable POD; `handle` was opened above
    // with `FILE_READ_ATTRIBUTES` and `FILE_FLAG_OPEN_REPARSE_POINT`.
    let (info_ok, attrs) = unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = core::mem::zeroed();
        let ok = GetFileInformationByHandle(handle, &raw mut info) != 0;
        (ok, info.dwFileAttributes)
    };
    if !info_ok || (attrs & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)) != 0 {
        // SAFETY: `handle` is valid and closed once here without writing.
        unsafe { CloseHandle(handle) };
        return;
    }
    if fresh {
        // SAFETY: `handle` was just opened at offset 0 with `GENERIC_WRITE` and verified above.
        let truncated = unsafe { SetEndOfFile(handle) } != 0;
        if !truncated {
            // SAFETY: `handle` is valid and closed once here without latching `WROTE`.
            unsafe { CloseHandle(handle) };
            return;
        }
        WROTE.store(true, Ordering::Release);
    }
    let mut written = 0u32;
    let to_write = text.len().min(u32::MAX as usize) as u32;
    // SAFETY: `handle` is the verified regular file opened for writing; `text` is readable for
    // `to_write` bytes; the handle is closed once.
    unsafe {
        WriteFile(handle, text.as_ptr(), to_write, &raw mut written, core::ptr::null_mut());
        CloseHandle(handle);
    }
}

/// To `<logs>/last-fault.txt` (replacing an older process's; added to this process's own), then
/// to stderr when the starter gave one.
fn emit(text: &[u8]) {
    write_file(text);
    let mut written = 0u32;
    // SAFETY: asks for this process's own handle; a missing one is null or invalid and is skipped.
    let stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    if !stderr.is_null() && stderr != INVALID_HANDLE_VALUE {
        // SAFETY: `stderr` is this process's error stream; `text` is readable for its length.
        unsafe { WriteFile(stderr, text.as_ptr(), text.len() as u32, &raw mut written, core::ptr::null_mut()) };
    }
}
