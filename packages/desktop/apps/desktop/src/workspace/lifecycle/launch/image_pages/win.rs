//! Windows adapter for `launch::image_pages`: PE `.text`/`.rdata` discovery (`__ImageBase`),
//! multi-thread `PrefetchVirtualMemory`, optional soft-fault `touch()`, below-normal thread
//! priority, and `QueryWorkingSetEx` working-set capture.
//!
//! `OPENCODE_RUNE_IMAGE_PAGES_TOUCH=off` leaves pages untouched, `=2` reads them on two threads;
//! `OPENCODE_RUNE_IMAGE_PAGES_ASK=1` asks from one thread (benchmark arms).
// Reading this process's own image headers and working set is Win32; each block says what it relies on.
#![allow(unsafe_code)]

use windows_sys::Win32::System::Memory::{PrefetchVirtualMemory, WIN32_MEMORY_RANGE_ENTRY};
use windows_sys::Win32::System::ProcessStatus::{PSAPI_WORKING_SET_EX_INFORMATION, QueryWorkingSetEx};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessAffinityMask, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

use super::{AWAY_SAMPLES, Image, Runs, SAMPLES, join, push_page, readable};

const PAGE: usize = 4096;
/// PE/COFF section characteristic flags (`IMAGE_SECTION_HEADER::Characteristics`).
const IMAGE_SCN_MEM_DISCARDABLE: u32 = 0x0200_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;
/// Runs at most this far apart are asked for as one read in `PrefetchVirtualMemory` (standby list
/// only; does not add gap pages to the process working set). One call reads its runs one after the
/// other (`MiPrefetchVirtualMemory` takes a hard fault per run and waits for it), so several
/// threads read at the same time with a tighter gap (`ASK_JOIN_MANY`).
const ASK_JOIN_ONE: u32 = 16;
const ASK_JOIN_MANY: u32 = 6;
/// How many threads ask at most: half the processors the process may run on, so the launch's
/// own threads keep theirs. Eight asked in 7.3 ms where four took 7.8.
const ASK_THREADS: usize = 4;
/// Probe sample count with NO list (new profile or first launch after update), retaining the
/// measured <1% miss rate at 2% evicted pages without false-positiving when the image is resident.
/// Isolated 1-page probe touches are stripped before writing `launch-pages.bin`.
const SAMPLES_NO_LIST: u32 = 512;
/// How many slow reads of [`SAMPLES_NO_LIST`] say the exe is away (avoids false positives from
/// launch-time contention in 4 of 32 resident runs seen at 2 slow reads).
const AWAY_SAMPLES_NO_LIST: u32 = 4;

unsafe extern "C" {
    /// The linker's name for the first byte of the image this code is linked into.
    static __ImageBase: u8;
}

/// Where the image that holds the app's code and constants is mapped: the exe, or in a packaged
/// build the app's library, which a thin exe loads (`apps/desktop-library`, `apps/desktop-thin`).
/// Everything here lists and asks for that image's pages.
pub(crate) fn base() -> *const u8 {
    &raw const __ImageBase
}

pub(super) struct Config {
    touch_threads: usize,
    ask_threads: usize,
}

impl Config {
    pub(super) fn from_env() -> Self {
        let touch_threads = match std::env::var_os("OPENCODE_RUNE_IMAGE_PAGES_TOUCH").as_deref().and_then(|v| v.to_str()) {
            Some("off") => 0,
            Some("2") => 2,
            _ => 1,
        };
        let ask_threads = match std::env::var_os("OPENCODE_RUNE_IMAGE_PAGES_ASK").as_deref().and_then(|v| v.to_str()) {
            Some("1") => 1,
            _ => (processors() / 2).clamp(1, ASK_THREADS),
        };
        Self { touch_threads, ask_threads }
    }

    pub(super) fn can_touch(&self) -> bool {
        // With fewer than four processors the reads would take the launch's own time.
        self.touch_threads > 0 && processors() >= 4
    }
}

pub(super) fn probe_params(has_list: bool) -> (u32, u32) {
    if has_list { (SAMPLES, AWAY_SAMPLES) } else { (SAMPLES_NO_LIST, AWAY_SAMPLES_NO_LIST) }
}

/// Windows has no link-order symbol packing, so startup pages sit scattered across the full
/// image, and `PrefetchVirtualMemory` populates only the OS standby list with zero RSS cost.
pub(super) fn cold_runs(image: &Image) -> Runs {
    image.sections.clone()
}

pub(super) fn lower_priority() {
    // The rest waits for the first frame and must not compete with the launch.
    // SAFETY: the pseudo-handle of this thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

/// The update helper: asks for the whole code and constants of its own image (into the OS standby
/// list; zero RSS cost) on a thread beside its wait for the old version. Windows has no link-order
/// symbol packing, so a new version's first launch faults across the whole image without this.
pub fn warm() {
    // `helper-off`: only this is off (the launch's own asking stays), for timing one against the other.
    if std::env::var_os("OPENCODE_RUNE_IMAGE_PAGES").is_some_and(|v| v == "off" || v == "helper-off") {
        return;
    }
    std::thread::Builder::new()
        .name("image-pages".into())
        .spawn(|| {
            if let Some(image) = image() {
                prefetch_with(&image, &image.sections, 1);
            }
            crate::collect_thread_heap();
        })
        .ok();
}

/// The processors this process may run on: its affinity mask's, which a launcher or a job can
/// narrow below the machine's count (all `std::thread::available_parallelism` reads on Windows).
fn processors() -> usize {
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: the pseudo-handle of this process and two out pointers that outlive the call.
    let known = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &raw mut process, &raw mut system) } != 0;
    // Zero: the process's threads are in several processor groups (over 64 processors).
    if known && process != 0 {
        return process.count_ones() as usize;
    }
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// The app's image ([`base`]), from its headers in memory.
pub(super) fn image() -> Option<Image> {
    let base = super::ImageBase::from_ptr(base());
    // SAFETY: the image this code runs from is mapped for the life of the process; its first
    // page holds the DOS and PE headers and the section table (the loader read them from
    // there), read unaligned and inside that page.
    unsafe {
        let u16_at = |at: usize| std::ptr::read_unaligned(base.at(at).cast::<u16>());
        let u32_at = |at: usize| std::ptr::read_unaligned(base.at(at).cast::<u32>());
        let pe = u32_at(0x3c) as usize;
        if pe + 24 + 60 > PAGE || u32_at(pe) != u32::from_le_bytes(*b"PE\0\0") {
            return None;
        }
        let (count, optional) = (u16_at(pe + 6) as usize, u16_at(pe + 20) as usize);
        let table = pe + 24 + optional;
        if table + count * 40 > PAGE {
            return None;
        }
        let size = u32_at(pe + 24 + 56);
        let img_pages = size / PAGE as u32;
        let mut sections = Runs::new();
        for i in 0..count {
            let at = table + i * 40;
            let name = std::slice::from_raw_parts(base.at(at), 8);
            if !name.starts_with(b".text\0") && !name.starts_with(b".rdata\0") {
                continue;
            }
            let flags = u32_at(at + 36);
            if flags & IMAGE_SCN_MEM_READ == 0 || flags & (IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_DISCARDABLE) != 0 {
                continue;
            }
            let rva = u32_at(at + 12);
            let vsize = u32_at(at + 8);
            let first = rva / PAGE as u32;
            let pages = (rva % PAGE as u32).saturating_add(vsize).div_ceil(PAGE as u32);
            if pages > 0 && first.checked_add(pages).is_some_and(|end| end <= img_pages) {
                sections.push((first, pages));
            }
        }
        Some(Image { base, page: PAGE, stamp: u32_at(pe + 8), size, pages: img_pages, sections })
    }
}

pub(super) fn prefetch(image: &Image, runs: &[(u32, u32)], config: &Config) {
    prefetch_with(image, runs, config.ask_threads);
}

/// Asks Windows to bring `runs` into memory, from this thread and `threads - 1` more, each with
/// a share of the runs that lie next to each other in the file.
fn prefetch_with(image: &Image, runs: &[(u32, u32)], threads: usize) {
    let gap = if threads > 1 { ASK_JOIN_MANY } else { ASK_JOIN_ONE };
    let base = image.base;
    let ranges: Vec<(usize, usize)> = join(runs.to_vec(), gap)
        .into_iter()
        .filter(|&(first, pages)| {
            u64::from(first).checked_add(u64::from(pages)).and_then(|end| end.checked_mul(PAGE as u64)).is_some_and(|bytes| bytes <= u64::from(image.size))
        })
        .map(|(first, pages)| (first as usize * PAGE, pages as usize * PAGE))
        .collect();
    for_each_chunk(&ranges, threads, move |part| {
        let mut entries: Vec<WIN32_MEMORY_RANGE_ENTRY> = part
            .iter()
            .map(|&(off, bytes)| WIN32_MEMORY_RANGE_ENTRY {
                VirtualAddress: base.at(off).cast_mut().cast(),
                NumberOfBytes: bytes,
            })
            .collect();
        // SAFETY: every range lies inside this process's own image (checked against its size above),
        // and the array outlives the call. A failure (an OS without the call's support for images)
        // leaves the launch as it was.
        unsafe { PrefetchVirtualMemory(GetCurrentProcess(), entries.len(), entries.as_mut_ptr(), 0) };
    });
}

/// Splits `items` into at most `threads` contiguous slices and runs `f` across this thread and up
/// to `threads - 1` scoped worker threads.
fn for_each_chunk<T: Sync>(items: &[T], threads: usize, f: impl Fn(&[T]) + Sync) {
    if items.is_empty() {
        return;
    }
    let f = &f;
    std::thread::scope(|scope| {
        let mut parts = items.chunks(items.len().div_ceil(threads.max(1)));
        let first = parts.next();
        for part in parts {
            scope.spawn(move || f(part));
        }
        if let Some(part) = first {
            f(part);
        }
    });
}

/// Reads one byte of each of `runs`' pages that lies in the code or constants, on this thread and
/// `threads - 1` more. A page in memory still costs the thread that first touches it a soft
/// fault, which maps it into the process for every thread: taken here, the launch's own threads
/// find the page mapped.
pub(super) fn touch(image: &Image, runs: &[(u32, u32)], config: &Config) {
    let pages: Vec<u32> = runs.iter().flat_map(|&(first, pages)| first..first + pages).filter(|&page| readable(image, page)).collect();
    let base = image.base;
    for_each_chunk(&pages, config.touch_threads, move |pages| {
        for &page in pages {
            // SAFETY: a page of this process's own readable, non-writable, non-discardable
            // `.text` / `.rdata` section (`readable`), which stays mapped for the life of the process.
            std::hint::black_box(unsafe { std::ptr::read_volatile(base.at(page as usize * PAGE)) });
        }
    });
}

/// The pages of the image's code and constants this process holds now (exact contiguous runs), or
/// `None` if `QueryWorkingSetEx` fails on any section (so an existing list is never clobbered).
pub(super) fn held(image: &Image) -> Option<Runs> {
    if image.sections.is_empty() {
        return None;
    }
    let mut runs = Runs::new();
    for &(first, pages) in &image.sections {
        let mut info: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = (0..pages as usize)
            .map(|i| PSAPI_WORKING_SET_EX_INFORMATION {
                VirtualAddress: image.base.at((first as usize + i) * PAGE).cast_mut().cast(),
                // SAFETY: a plain-data union of integers, for which zero is a value.
                VirtualAttributes: unsafe { std::mem::zeroed() },
            })
            .collect();
        // SAFETY: an array this frame owns, with its size in bytes; the call fills each entry's attributes.
        let ok = unsafe { QueryWorkingSetEx(GetCurrentProcess(), info.as_mut_ptr().cast(), (info.len() * std::mem::size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32) };
        if ok == 0 {
            return None;
        }
        for (i, entry) in info.iter().enumerate() {
            // SAFETY: the union's integer view; bit 0 says the page is in the working set.
            if unsafe { entry.VirtualAttributes.Flags } & 1 == 0 {
                continue;
            }
            push_page(&mut runs, first + i as u32);
        }
    }
    Some(runs)
}
