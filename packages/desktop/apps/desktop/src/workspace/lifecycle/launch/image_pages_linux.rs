//! Linux: the exe's own pages, asked for before the launch faults on them one by one (what
//! `image_pages.rs` does on Windows, with Linux's calls).
//!
//! When the exe's pages are not in the page cache (the first start after an install or an
//! update, or memory pressure has dropped them) each page fault of the launch waits on the
//! disk. [`ask`], first thing in `main`, starts a thread that asks the kernel for them at once
//! while the launch goes on:
//!
//! - the pages the prior launch of this very exe used up to its first frame, from
//!   `<cache>/launch-pages.bin` (capped at [`MAX_LIST_BYTES`]);
//! - with no list for this exe yet (its first start): on `x86_64` (where `startup-order-linux.txt`
//!   packs startup functions contiguously at the front of `.text`), the head of executable `PF_X`
//!   up to `MAX_COLD_BYTES` (32 MiB); on other architectures (no link-order packing), all readable
//!   non-writable segments (`madvise(MADV_WILLNEED)` fills only the page cache).
//!
//! It asks only when the pages are away, and learns that as Windows does: it reads one byte of
//! sixteen of them and times each read (a page in the cache answers in a microsecond or two, one
//! on the disk in fifty or more), stopping as soon as [`AWAY_SAMPLES`] reads are slow. `mincore`
//! and `cachestat` would say it without a read, but they answer "in memory" for a file the user
//! may not write, which is every installed exe.
//!
//! The asking is `madvise(MADV_WILLNEED)`. One call reads no more than the device's read-ahead
//! window or its largest read, whichever is larger (`force_page_cache_ra`), so a run is asked for
//! in pieces of [`ASK`] bytes.
//!
//! Windows' second step, mapping the listed pages into the process ahead of the launch's own
//! threads, is not here: on Linux (`MADV_POPULATE_READ`) it made a launch with the exe in memory
//! 1,100 us slower to its first frame, twice in two blocks of nine launches, and one without it
//! no faster or slower than with nothing at all. A fault on a page in the cache maps its
//! neighbours too, so there is little to save.
//!
//! As soon as the first frame is presented (`first_frame`, called from `launch::ready` before
//! `plugin_host::first_frame` boots deferred plugins via `start_one_later`), the same thread reads
//! which of the exe's pages the process has mapped (`/proc/self/pagemap`) and writes a **fresh**
//! bounded snapshot (`<= MAX_LIST_BYTES`, exact contiguous runs only, prioritizing longest runs)
//! when its symmetric difference vs the stored list reaches [`WORTH_WRITING_BYTES`]. If opening or
//! reading `/proc/self/pagemap` fails or yields no pages, the previous list is kept unchanged.
//! Because Linux never calls `touch()`, stale pages from previous launches drop automatically on
//! the next launch. The list names the exe by its file's size and time, so a new build never uses
//! an old one's.
//!
//! `OPENCODE_RUNE_IMAGE_PAGES=off` skips all of it; `=all` asks for the whole code and constants
//! and `=listed` for a list's pages, both without looking first (a bench's arms).
// Reading this process's own program headers and advising the kernel about its own mapping is
// libc; each block says what it relies on.
#![allow(unsafe_code)]

use std::io::Read;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// The list file's first four bytes (`RLP2`: exact contiguous runs, bounded first-frame snapshot;
/// replaces unbounded monotonic `RLP1` files).
const MAGIC: u32 = u32::from_le_bytes(*b"RLP2");
/// Hard cap on stored warm-launch prefetch pages (24 MiB, aligned with `image_pages.rs`).
const MAX_LIST_BYTES: usize = 24 * 1024 * 1024;
/// Hard cap on unprofiled first-launch cold prefetch on `x86_64` (32 MiB of executable segment
/// head, matching `apps/desktop/pgo/startup-order-linux.txt`).
#[cfg(target_arch = "x86_64")]
const MAX_COLD_BYTES: usize = 32 * 1024 * 1024;
/// Runs at most this far apart are asked for as one `madvise(MADV_WILLNEED)` range (page cache
/// only; does not store gap pages in `launch-pages.bin`).
const ASK_JOIN: u32 = 16;
/// One `madvise(MADV_WILLNEED)` call's bytes: the kernel reads no more per call than the larger
/// of the device's largest read and its read-ahead window, and 128 KiB is the least either is.
const ASK: usize = 128 * 1024;
/// How many of the wanted pages are read to learn whether they are in memory, how long a read
/// of one that isn't takes at least, and how many such reads say the exe is away.
const SAMPLES: u32 = 16;
const AWAY: Duration = Duration::from_micros(25);
const AWAY_SAMPLES: u32 = 2;
/// Longest the thread waits for [`first_frame`] before exiting without writing a snapshot.
const WAIT_MAX: Duration = Duration::from_secs(60);
/// The list is rewritten when the symmetric difference vs the stored list reaches this (1 MiB).
const WORTH_WRITING_BYTES: usize = 1024 * 1024;

/// Explicit state of the first-frame notification gate.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GateState {
    Waiting,
    Presented,
}

static FIRST_FRAME: (Mutex<GateState>, Condvar) = (Mutex::new(GateState::Waiting), Condvar::new());

/// Signals that the first window's first frame has been presented (`launch::ready`), before
/// deferred plugins (`start_one_later`) and background post-launch tasks start. Idempotent.
pub(crate) fn first_frame() {
    let mut state = FIRST_FRAME.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if *state == GateState::Presented {
        return;
    }
    *state = GateState::Presented;
    FIRST_FRAME.1.notify_all();
}

/// The exe as loaded: where, the machine's page size, which build, how many pages it spans, and
/// readable non-writable segments (`PF_R && !PF_W`) as `(first page, pages)` from its base. On
/// `x86_64`, `exec` holds the executable subset (`PF_X`) ordered by `startup-order-linux.txt`.
struct Image {
    base: usize,
    page: usize,
    stamp: u32,
    size: u32,
    pages: u32,
    #[cfg(target_arch = "x86_64")]
    exec: Runs,
    sections: Runs,
}

impl Image {
    fn max_list_pages(&self) -> u32 {
        (MAX_LIST_BYTES / self.page).max(1) as u32
    }

    fn max_list_file_bytes(&self) -> usize {
        16 + self.max_list_pages() as usize * 8
    }

    #[cfg(target_arch = "x86_64")]
    fn max_cold_pages(&self) -> u32 {
        (MAX_COLD_BYTES / self.page).max(1) as u32
    }

    fn worth_writing_pages(&self) -> u32 {
        (WORTH_WRITING_BYTES / self.page).max(1) as u32
    }
}

/// Runs of pages, as `(first page from the image's base, pages)`, in address order.
type Runs = Vec<(u32, u32)>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// A list's pages (`<= MAX_LIST_BYTES`), else cold sections (`x86_64`: 32 MiB `.text` head;
    /// other arches: full readable non-writable segments), when away.
    Auto,
    /// Full code and constants unconditionally (benchmark arm).
    All,
    /// Stored list unconditionally without probing (benchmark arm).
    Listed,
}

/// Explicit lifecycle state of the `image-pages` worker thread.
enum State {
    Init { mode: Mode, listed: Option<Runs> },
    Probing { listed: Option<Runs>, wanted: Runs },
    Prefetching { listed: Option<Runs>, sampled: Vec<u32> },
    WaitingFirstFrame { listed: Option<Runs>, sampled: Vec<u32> },
    Capturing { listed: Option<Runs>, sampled: Vec<u32> },
    Done,
}

enum Event {
    Started,
    Probed { away: bool, sampled: Vec<u32> },
    Prefetched,
    FirstFrame { presented: bool },
    Captured { used: Option<Runs> },
}

enum Effect {
    Probe { runs: Runs },
    Prefetch { runs: Runs },
    LowerPriority,
    WaitFirstFrame,
    Capture,
    Write { runs: Runs },
    Mark(&'static str),
}

fn wait_or_done(listed: Option<Runs>, sampled: Vec<u32>, can_save: bool) -> (State, Vec<Effect>) {
    if !can_save {
        return (State::Done, Vec::new());
    }
    (State::WaitingFirstFrame { listed, sampled }, vec![Effect::LowerPriority, Effect::WaitFirstFrame])
}

/// Pure transition function for the `image-pages` worker thread.
fn step(state: &mut State, event: Event, image: &Image, can_save: bool) -> Vec<Effect> {
    match (std::mem::replace(state, State::Done), event) {
        (State::Init { mode, listed }, Event::Started) => {
            let wanted = match (&listed, mode) {
                (Some(runs), Mode::Auto | Mode::Listed) => Some(runs.clone()),
                (None, Mode::Listed) => None,
                (_, Mode::All) => Some(image.sections.clone()),
                (None, Mode::Auto) => Some(cold_runs(image)),
            };
            match wanted.filter(|r| !r.is_empty()) {
                Some(runs) if mode == Mode::Auto => {
                    *state = State::Probing { listed, wanted: runs.clone() };
                    vec![Effect::Probe { runs }]
                }
                Some(runs) => {
                    *state = State::Prefetching { listed, sampled: Vec::new() };
                    vec![Effect::Prefetch { runs }, Effect::Mark("image.pages.asked")]
                }
                None => {
                    let (next, effects) = wait_or_done(listed, Vec::new(), can_save);
                    *state = next;
                    effects
                }
            }
        }
        (State::Probing { listed, wanted }, Event::Probed { away, sampled }) => {
            if away {
                *state = State::Prefetching { listed, sampled };
                vec![Effect::Prefetch { runs: wanted }, Effect::Mark("image.pages.asked")]
            } else {
                let (next, mut effects) = wait_or_done(listed, sampled, can_save);
                *state = next;
                effects.insert(0, Effect::Mark("image.pages.present"));
                effects
            }
        }
        (State::Prefetching { listed, sampled }, Event::Prefetched) => {
            let (next, effects) = wait_or_done(listed, sampled, can_save);
            *state = next;
            effects
        }
        (State::WaitingFirstFrame { listed, sampled }, Event::FirstFrame { presented: true }) => {
            *state = State::Capturing { listed, sampled };
            vec![Effect::Capture]
        }
        (State::WaitingFirstFrame { .. }, Event::FirstFrame { presented: false }) => Vec::new(),
        (State::Capturing { listed, mut sampled }, Event::Captured { used: Some(raw) }) => {
            let mut used = join(raw, 0);
            if listed.is_none() && !sampled.is_empty() {
                strip_isolated_samples(&mut used, &mut sampled);
            }
            let fresh = cap_runs(used, image.max_list_pages());
            if fresh.is_empty() {
                return Vec::new();
            }
            let write = match &listed {
                None => true,
                Some(known) => diff_pages(known, &fresh) >= image.worth_writing_pages(),
            };
            if write {
                vec![Effect::Write { runs: fresh }, Effect::Mark("image.pages.listed")]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

/// First thing in `main`: starts the thread that asks for the launch's pages.
pub fn ask() {
    let mode = match std::env::var_os("OPENCODE_RUNE_IMAGE_PAGES").as_deref().and_then(|v| v.to_str()) {
        Some("off") => return,
        Some("all") => Mode::All,
        Some("listed") => Mode::Listed,
        _ => Mode::Auto,
    };
    std::thread::Builder::new().name("image-pages".into()).spawn(move || run(mode)).ok();
}

fn run(mode: Mode) {
    let Some(image) = image() else { return };
    let path = crate::dirs::cache().map(|dir| dir.join("launch-pages.bin"));
    let listed = path.as_deref().and_then(|p| read_list(p, &image));
    let can_save = path.is_some();
    let mut state = State::Init { mode, listed };
    let mut pending = Some(Event::Started);
    while let Some(event) = pending.take() {
        for effect in step(&mut state, event, &image, can_save) {
            match effect {
                Effect::Probe { runs } => {
                    let (is_away, sampled) = away(&image, &runs);
                    pending = Some(Event::Probed { away: is_away, sampled });
                }
                Effect::Prefetch { runs } => {
                    prefetch(&image, &runs);
                    pending = Some(Event::Prefetched);
                }
                Effect::LowerPriority => {
                    // The rest waits for the first frame and must not compete with the launch: on
                    // Linux a thread has a niceness of its own.
                    // SAFETY: this thread's own id; a refusal leaves the thread as it was.
                    unsafe { libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 10) };
                }
                Effect::WaitFirstFrame => {
                    pending = Some(Event::FirstFrame { presented: wait_first_frame() });
                }
                Effect::Capture => {
                    pending = Some(Event::Captured { used: held(&image) });
                }
                Effect::Write { runs } => {
                    if let Some(p) = &path {
                        write_list(p, &runs, &image);
                    }
                }
                Effect::Mark(name) => rune::marks::mark(name),
            }
        }
    }
}

fn wait_first_frame() -> bool {
    let deadline = Instant::now() + WAIT_MAX;
    let mut state = FIRST_FRAME.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    while *state == GateState::Waiting {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        let (next, res) = FIRST_FRAME.1.wait_timeout(state, left).unwrap_or_else(std::sync::PoisonError::into_inner);
        state = next;
        if res.timed_out() {
            return *state == GateState::Presented;
        }
    }
    true
}

/// Reads and decodes `launch-pages.bin`, rejecting oversized files before allocating.
fn read_list(path: &std::path::Path, image: &Image) -> Option<Runs> {
    let max_bytes = image.max_list_file_bytes();
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len < 16 || len > max_bytes as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(max_bytes as u64 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > max_bytes {
        return None;
    }
    decode(&bytes, image)
}

fn write_list(path: &std::path::Path, runs: &[(u32, u32)], image: &Image) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    // Written beside under a PID-tagged name and renamed so concurrent launches never collide on
    // the temp file and readers see either the old list or the new.
    let partial = path.with_file_name(format!("launch-pages.bin.{}.new", std::process::id()));
    if std::fs::write(&partial, encode(runs, image)).is_ok() {
        if std::fs::rename(&partial, path).is_err() {
            std::fs::remove_file(&partial).ok();
        }
    } else {
        std::fs::remove_file(&partial).ok();
    }
}

/// First-launch cold prefetch range on `x86_64`: the head of executable `.text` capped at
/// [`MAX_COLD_BYTES`], where `startup-order-linux.txt` packs startup functions contiguously.
#[cfg(target_arch = "x86_64")]
fn cold_runs(image: &Image) -> Runs {
    let source = if image.exec.is_empty() { &image.sections } else { &image.exec };
    let mut out = Runs::new();
    let mut rem = image.max_cold_pages();
    for &(first, len) in source {
        if rem == 0 {
            break;
        }
        let take = len.min(rem);
        if take > 0 {
            out.push((first, take));
            rem -= take;
        }
    }
    out
}

/// Without link-order symbol packing (non-`x86_64`), startup pages span the entire image; ask for
/// all readable non-writable segments into the page cache (zero process RSS cost).
#[cfg(not(target_arch = "x86_64"))]
fn cold_runs(image: &Image) -> Runs {
    image.sections.clone()
}

/// This process's exe, from its program headers in memory.
fn image() -> Option<Image> {
    struct Load {
        at: usize,
        len: usize,
        flags: u32,
    }
    struct Found {
        base: usize,
        loads: Vec<Load>,
    }
    /// The first object the loader reports is the program itself.
    unsafe extern "C" fn first(info: *mut libc::dl_phdr_info, _size: libc::size_t, data: *mut libc::c_void) -> libc::c_int {
        // SAFETY: the loader passes a valid object description for the length of the call, with
        // `dlpi_phnum` program headers at `dlpi_phdr`; `data` is the `Found` this call was given.
        unsafe {
            let (info, found) = (&*info, &mut *data.cast::<Found>());
            found.base = info.dlpi_addr as usize;
            if !info.dlpi_phdr.is_null() {
                found.loads = std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize)
                    .iter()
                    .filter(|header| header.p_type == libc::PT_LOAD)
                    .map(|header| Load { at: header.p_vaddr as usize, len: header.p_memsz as usize, flags: header.p_flags })
                    .collect();
            }
        }
        1
    }
    let mut found = Found { base: 0, loads: Vec::new() };
    // SAFETY: the callback only reads what the loader hands it and writes to `found`, which
    // outlives the call.
    unsafe { libc::dl_iterate_phdr(Some(first), (&raw mut found).cast()) };
    // SAFETY: no pointers; the answer is a number.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok().filter(|page| page.is_power_of_two())?;
    let end = found.loads.iter().map(|load| load.at + load.len).max()?;
    #[cfg(target_arch = "x86_64")]
    let mut exec = Runs::new();
    let mut sections = Runs::new();
    for load in &found.loads {
        if load.len == 0 || load.flags & libc::PF_R == 0 || load.flags & libc::PF_W != 0 {
            continue;
        }
        let run = ((load.at / page) as u32, (load.at % page + load.len).div_ceil(page) as u32);
        #[cfg(target_arch = "x86_64")]
        if load.flags & libc::PF_X != 0 {
            exec.push(run);
        }
        sections.push(run);
    }
    let file = std::fs::metadata("/proc/self/exe").ok()?;
    Some(Image {
        base: found.base,
        page,
        stamp: (file.mtime() as u32) ^ (file.mtime_nsec() as u32).rotate_left(16),
        size: file.len() as u32,
        pages: u32::try_from(end.div_ceil(page)).ok()?,
        #[cfg(target_arch = "x86_64")]
        exec,
        sections,
    })
}

/// Whether `runs`' pages wait on the disk: up to [`SAMPLES`] of them, evenly spread, read one byte
/// each until [`AWAY_SAMPLES`] reads are slow.
fn away(image: &Image, runs: &[(u32, u32)]) -> (bool, Vec<u32>) {
    let total: u64 = runs.iter().map(|&(_, pages)| u64::from(pages)).sum();
    let count = u64::from(SAMPLES).min(total);
    if count == 0 {
        return (false, Vec::new());
    }
    let mut sampled = Vec::with_capacity(count as usize);
    let mut slow = 0;
    for i in 0..count {
        let mut nth = total * (2 * i + 1) / (2 * count);
        let Some(page) = runs.iter().find_map(|&(first, pages)| {
            if nth < u64::from(pages) {
                return Some(first + nth as u32);
            }
            nth -= u64::from(pages);
            None
        }) else {
            continue;
        };
        if !readable(image, page) {
            continue;
        }
        sampled.push(page);
        let started = Instant::now();
        // SAFETY: a page of this process's own readable, non-writable segment (`readable`), which
        // stays mapped and readable for the life of the process.
        std::hint::black_box(unsafe { std::ptr::read_volatile((image.base + page as usize * image.page) as *const u8) });
        if started.elapsed() >= AWAY {
            slow += 1;
            if slow >= AWAY_SAMPLES {
                return (true, sampled);
            }
        }
    }
    (false, sampled)
}

/// Drops isolated 1-page runs that match a page probed by [`away`]. Expects `runs` to be coalesced
/// (`join(runs, 0)`).
fn strip_isolated_samples(runs: &mut Runs, sampled: &mut Vec<u32>) {
    sampled.sort_unstable();
    sampled.dedup();
    runs.retain(|&(first, len)| len > 1 || sampled.binary_search(&first).is_err());
}

/// Whether `page` lies in a readable, non-writable segment of the image.
fn readable(image: &Image, page: u32) -> bool {
    image.sections.iter().any(|&(first, pages)| page >= first && page - first < pages)
}

/// `runs` cut down to the image's code and constants, with near neighbours joined at `gap`.
fn within(image: &Image, runs: &[(u32, u32)], gap: u32) -> Runs {
    join(runs.to_vec(), gap)
        .into_iter()
        .flat_map(|(first, pages)| {
            image.sections.iter().filter_map(move |&(section, len)| {
                let (from, to) = (first.max(section), (first + pages).min(section + len));
                (from < to).then(|| (from, to - from))
            })
        })
        .collect()
}

/// Asks the kernel to start reading `runs` into the page cache.
fn prefetch(image: &Image, runs: &[(u32, u32)]) {
    for (first, pages) in within(image, runs, ASK_JOIN) {
        let (mut at, end) = (image.base + first as usize * image.page, image.base + (first + pages) as usize * image.page);
        while at < end {
            let len = ASK.min(end - at);
            // SAFETY: a page-aligned range inside this process's own code or constants
            // (`within`); the call changes no memory and its failure leaves the launch as it was.
            unsafe { libc::madvise(at as *mut libc::c_void, len, libc::MADV_WILLNEED) };
            at += len;
        }
    }
}

/// The pages of the image's code and constants this process has mapped now (exact contiguous runs),
/// or `None` if `/proc/self/pagemap` cannot be opened or read for any section (so an existing list
/// is never clobbered).
fn held(image: &Image) -> Option<Runs> {
    if image.sections.is_empty() {
        return None;
    }
    let pagemap = std::fs::File::open("/proc/self/pagemap").ok()?;
    let mut runs = Runs::new();
    for &(first, pages) in &image.sections {
        // One 64-bit entry per page of the address space; bit 63 says the page is present.
        let mut entries = vec![0u8; pages as usize * 8];
        let at = ((image.base / image.page) as u64 + u64::from(first)) * 8;
        pagemap.read_exact_at(&mut entries, at).ok()?;
        for (i, entry) in entries.as_chunks::<8>().0.iter().enumerate() {
            if entry[7] & 0x80 == 0 {
                continue;
            }
            let page = first + i as u32;
            match runs.last_mut() {
                Some((start, len)) if *start + *len == page => *len += 1,
                _ => runs.push((page, 1)),
            }
        }
    }
    Some(runs)
}

/// Caps `runs` (sorted, disjoint) to at most `max_pages`, keeping the longest contiguous runs
/// first (tie-breaking by lower address) so dense hot clusters stay and isolated cold hits drop
/// first, then re-sorting in address order.
fn cap_runs(mut runs: Runs, max_pages: u32) -> Runs {
    let total: u64 = runs.iter().map(|&(_, len)| u64::from(len)).sum();
    if total <= u64::from(max_pages) {
        return runs;
    }
    runs.sort_unstable_by_key(|&(first, len)| (std::cmp::Reverse(len), first));
    let mut kept = Runs::new();
    let mut rem = max_pages;
    for (first, len) in runs {
        if rem == 0 {
            break;
        }
        let take = len.min(rem);
        kept.push((first, take));
        rem -= take;
    }
    kept.sort_unstable();
    kept
}

/// Symmetric difference in pages between two sorted, disjoint run lists.
fn diff_pages(a: &[(u32, u32)], b: &[(u32, u32)]) -> u32 {
    let only_in = |left: &[(u32, u32)], right: &[(u32, u32)]| -> u32 {
        left.iter().map(|&(first, pages)| (first..first + pages).filter(|&p| !covers(right, p)).count() as u32).sum()
    };
    only_in(a, b).saturating_add(only_in(b, a))
}

fn covers(runs: &[(u32, u32)], page: u32) -> bool {
    let i = runs.partition_point(|&(first, _)| first <= page);
    i > 0 && page < runs[i - 1].0 + runs[i - 1].1
}

/// `runs` sorted, with neighbours and near neighbours (at most `gap` pages apart) made one.
fn join(mut runs: Runs, gap: u32) -> Runs {
    runs.sort_unstable();
    let mut out = Runs::with_capacity(runs.len());
    for (first, pages) in runs {
        match out.last_mut() {
            Some((start, len)) if first <= start.saturating_add(*len).saturating_add(gap) => *len = (*len).max(first.saturating_add(pages) - *start),
            _ => out.push((first, pages)),
        }
    }
    out
}

fn encode(runs: &[(u32, u32)], image: &Image) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + runs.len() * 8);
    for word in [MAGIC, image.stamp, image.size, runs.len() as u32] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for &(first, pages) in runs {
        out.extend_from_slice(&first.to_le_bytes());
        out.extend_from_slice(&pages.to_le_bytes());
    }
    out
}

/// The list in `bytes`, when it is this exe's, non-empty, bounded, and whole, normalized and
/// capped to `image.max_list_pages()`.
fn decode(bytes: &[u8], image: &Image) -> Option<Runs> {
    let word = |i: usize| bytes.get(i * 4..i * 4 + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if word(0)? != MAGIC || word(1)? != image.stamp || word(2)? != image.size {
        return None;
    }
    let max_pages = image.max_list_pages();
    let count = word(3)? as usize;
    if count == 0 || count > max_pages as usize {
        return None;
    }
    let expected = count.checked_mul(8)?.checked_add(16)?;
    if bytes.len() != expected {
        return None;
    }
    let runs: Runs = (0..count)
        .map(|i| Some((word(4 + i * 2)?, word(5 + i * 2)?)))
        .map(|run| run.filter(|&(first, len)| len > 0 && first.checked_add(len).is_some_and(|end| end <= image.pages)))
        .collect::<Option<_>>()?;
    Some(cap_runs(join(runs, 0), max_pages))
}
