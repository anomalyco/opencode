//! Cold-start image-page prefetcher: asks the OS for the exe's own code and constants before
//! launch faults on them one by one, then snapshots the pages actually used up to the first
//! frame into `<cache>/launch-pages.bin` (`RLP2`).
//!
//! Shared codec, run-list algebra, probe sampler, first-frame gate, and explicit worker state
//! machine; OS-specific image discovery, prefetch, optional touch, thread priority, and working
//! set queries live in `win` (Windows), `linux` (Linux), and `macos` (macOS).
//!
//! `OPENCODE_RUNE_IMAGE_PAGES=off` skips all of it; `=all` asks for the whole code and constants
//! and `=listed` for a list's pages, both without looking first (a bench's arms).

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod win;

#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "macos")]
use macos as os;
#[cfg(target_os = "windows")]
use win as os;

#[cfg(target_os = "windows")]
pub(crate) use win::base;
#[cfg(target_os = "windows")]
pub use win::warm;

use std::io::Read;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// The list file's first four bytes (`RLP2`: exact contiguous runs, bounded first-frame snapshot;
/// replaces unbounded monotonic `RLP1` files).
const MAGIC: u32 = u32::from_le_bytes(*b"RLP2");
/// Hard cap on stored warm-launch prefetch pages (24 MiB = 6,144 4 KiB pages).
/// Caps resident working set (prevents unbounded monotonic growth across sessions).
const MAX_LIST_BYTES: usize = 24 * 1024 * 1024;
/// How many of a list's pages are read to learn whether they are in memory, how long a read
/// of one that isn't takes at least, and how many such reads say the exe is away.
pub(super) const SAMPLES: u32 = 16;
const AWAY: Duration = Duration::from_micros(25);
pub(super) const AWAY_SAMPLES: u32 = 2;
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

/// Runs of pages, as `(first page from the image's base, pages)`, in address order.
pub(super) type Runs = Vec<(u32, u32)>;

/// Provenance-preserving base pointer of the process-lifetime mapped executable or library image.
#[derive(Clone, Copy)]
pub(super) struct ImageBase(*const u8);

// SAFETY: Points to the process-lifetime immutable mapped executable/DLL image in this address space.
#[allow(unsafe_code)]
unsafe impl Send for ImageBase {}
// SAFETY: Shared readers only compute byte offsets inside the process-lifetime mapped image.
#[allow(unsafe_code)]
unsafe impl Sync for ImageBase {}

impl ImageBase {
    #[inline]
    pub(super) const fn from_ptr(ptr: *const u8) -> Self {
        Self(ptr)
    }

    #[cfg(target_os = "linux")]
    #[inline]
    pub(super) fn addr(self) -> usize {
        self.0.addr()
    }

    #[inline]
    pub(super) fn at(self, byte_offset: usize) -> *const u8 {
        self.0.wrapping_byte_add(byte_offset)
    }
}

/// The exe as loaded: where, page size, which build (`stamp` + `size` stored in `RLP2`), total
/// addressable page span (`pages`), and readable non-writable non-discardable code/constants
/// sections as `(first page, pages)` from its base.
pub(super) struct Image {
    pub(super) base: ImageBase,
    pub(super) page: usize,
    pub(super) stamp: u32,
    pub(super) size: u32,
    pub(super) pages: u32,
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    pub(super) exec: Runs,
    #[cfg(target_os = "macos")]
    pub(super) text: Runs,
    pub(super) sections: Runs,
    #[cfg(target_os = "macos")]
    extra_layers: Vec<macos::ExtraImage>,
}

impl Image {
    fn max_list_pages(&self) -> u32 {
        (MAX_LIST_BYTES / self.page).max(1) as u32
    }

    fn max_list_file_bytes(&self) -> usize {
        16 + self.max_list_pages() as usize * 8
    }

    fn worth_writing_pages(&self) -> u32 {
        (WORTH_WRITING_BYTES / self.page).max(1) as u32
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// A list's pages (`<= MAX_LIST_BYTES`), else cold sections (`os::cold_runs`), when away.
    Auto,
    /// Full code and constants unconditionally (benchmark arm).
    All,
    /// Stored list unconditionally without probing (benchmark arm).
    Listed,
    /// Update handoff already warmed the executable in the page cache (macOS `F_RDADVISE` on
    /// `__TEXT` + `__DATA_CONST`, or Linux `OPENCODE_UPDATE_WARMED=1`): skip pre-frame cold-page
    /// probing and `madvise(MADV_WILLNEED)`, going straight to `WaitingFirstFrame` so the OS
    /// working-set query still snapshots Frame 1 for subsequent cold launches.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    WarmedCaptureOnly,
}

/// Explicit lifecycle state of the `image-pages` worker thread.
enum State {
    Init { mode: Mode, listed: Option<Runs> },
    Probing { mode: Mode, listed: Option<Runs>, wanted: Runs },
    Prefetching { mode: Mode, listed: Option<Runs>, sampled: Vec<u32> },
    Touching { listed: Option<Runs>, sampled: Vec<u32> },
    WaitingFirstFrame { listed: Option<Runs>, sampled: Vec<u32> },
    Capturing { listed: Option<Runs>, sampled: Vec<u32> },
    Done,
}

enum Event {
    Started,
    Probed { away: bool, sampled: Vec<u32> },
    Prefetched,
    Touched,
    FirstFrame { presented: bool },
    Captured { used: Option<Runs> },
}

enum Effect {
    Probe { runs: Runs, samples: u32, slow: u32 },
    Prefetch { runs: Runs },
    Touch { runs: Runs },
    LowerPriority,
    WaitFirstFrame,
    Capture,
    Write { runs: Runs },
    Mark(&'static str),
}

fn finish_prefetch(mode: Mode, listed: Option<Runs>, sampled: Vec<u32>, can_touch: bool, can_save: bool) -> (State, Vec<Effect>) {
    if can_touch && mode != Mode::All && let Some(runs) = listed.as_ref().filter(|r| !r.is_empty()) {
        let touch_runs = runs.clone();
        return (State::Touching { listed, sampled }, vec![Effect::Touch { runs: touch_runs }, Effect::Mark("image.pages.touched")]);
    }
    wait_or_done(listed, sampled, can_save)
}

fn wait_or_done(listed: Option<Runs>, sampled: Vec<u32>, can_save: bool) -> (State, Vec<Effect>) {
    if !can_save {
        return (State::Done, Vec::new());
    }
    (State::WaitingFirstFrame { listed, sampled }, vec![Effect::LowerPriority, Effect::WaitFirstFrame])
}

/// Pure transition function for the `image-pages` worker thread.
fn step(state: &mut State, event: Event, image: &Image, can_touch: bool, can_save: bool) -> Vec<Effect> {
    match (std::mem::replace(state, State::Done), event) {
        (State::Init { mode, listed }, Event::Started) => {
            let wanted = match (&listed, mode) {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                (_, Mode::WarmedCaptureOnly) => {
                    let (next, mut effects) = wait_or_done(listed, Vec::new(), can_save);
                    *state = next;
                    effects.insert(0, Effect::Mark("image.pages.update_warmed"));
                    return effects;
                }
                (Some(runs), Mode::Auto | Mode::Listed) => Some(runs.clone()),
                (None, Mode::Listed) => None,
                (_, Mode::All) => Some(image.sections.clone()),
                (None, Mode::Auto) => Some(os::cold_runs(image)),
            };
            match wanted.filter(|r| !r.is_empty()) {
                Some(runs) if mode == Mode::Auto => {
                    let (samples, slow) = os::probe_params(listed.is_some());
                    *state = State::Probing { mode, listed, wanted: runs.clone() };
                    vec![Effect::Probe { runs, samples, slow }]
                }
                Some(runs) => {
                    *state = State::Prefetching { mode, listed, sampled: Vec::new() };
                    vec![Effect::Prefetch { runs }, Effect::Mark("image.pages.asked")]
                }
                None => {
                    let (next, effects) = wait_or_done(listed, Vec::new(), can_save);
                    *state = next;
                    effects
                }
            }
        }
        (State::Probing { mode, listed, wanted }, Event::Probed { away, sampled }) => {
            if away {
                *state = State::Prefetching { mode, listed, sampled };
                vec![Effect::Prefetch { runs: wanted }, Effect::Mark("image.pages.asked")]
            } else {
                let (next, mut effects) = finish_prefetch(mode, listed, sampled, can_touch, can_save);
                *state = next;
                effects.insert(0, Effect::Mark("image.pages.present"));
                effects
            }
        }
        (State::Prefetching { mode, listed, sampled }, Event::Prefetched) => {
            let (next, effects) = finish_prefetch(mode, listed, sampled, can_touch, can_save);
            *state = next;
            effects
        }
        (State::Touching { listed, sampled }, Event::Touched) => {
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
        _ => {
            #[cfg(target_os = "macos")]
            if super::update_ready::update_warmed() {
                Mode::WarmedCaptureOnly
            } else {
                Mode::Auto
            }
            #[cfg(target_os = "linux")]
            if std::env::var_os("OPENCODE_UPDATE_WARMED").is_some_and(|v| v == "1") {
                Mode::WarmedCaptureOnly
            } else {
                Mode::Auto
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            {
                Mode::Auto
            }
        }
    };
    let config = os::Config::from_env();
    // macOS: discover `_mh_execute_header` and already-loaded layer dylibs synchronously while
    // single-threaded so dyld image tables are never walked concurrently from a background thread.
    #[cfg(target_os = "macos")]
    let Some(image) = os::image() else { return };
    std::thread::Builder::new()
        .name("image-pages".into())
        .spawn(move || {
            #[cfg(not(target_os = "macos"))]
            let Some(image) = os::image() else { return };
            run(mode, config, image)
        })
        .ok();
}

fn run(mode: Mode, config: os::Config, image: Image) {
    let path = crate::dirs::cache().map(|dir| dir.join("launch-pages.bin"));
    let listed = path.as_deref().and_then(|p| read_list(p, &image));
    let can_touch = config.can_touch();
    let can_save = path.is_some();
    let mut state = State::Init { mode, listed };
    let mut pending = Some(Event::Started);
    while let Some(event) = pending.take() {
        for effect in step(&mut state, event, &image, can_touch, can_save) {
            match effect {
                Effect::Probe { runs, samples, slow } => {
                    let (is_away, sampled) = away(&image, &runs, samples, slow);
                    pending = Some(Event::Probed { away: is_away, sampled });
                }
                Effect::Prefetch { runs } => {
                    os::prefetch(&image, &runs, &config);
                    pending = Some(Event::Prefetched);
                }
                Effect::Touch { runs } => {
                    os::touch(&image, &runs, &config);
                    pending = Some(Event::Touched);
                }
                Effect::LowerPriority => os::lower_priority(),
                Effect::WaitFirstFrame => {
                    pending = Some(Event::FirstFrame { presented: wait_first_frame() });
                }
                Effect::Capture => {
                    pending = Some(Event::Captured { used: os::held(&image) });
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
    if std::fs::write(&partial, encode(runs, image)).is_err() || std::fs::rename(&partial, path).is_err() {
        discard_partial(&partial);
    }
}

/// Removes the temp list a failed write or rename left behind (the rare path, kept out of line).
#[cold]
#[inline(never)]
fn discard_partial(partial: &std::path::Path) {
    std::fs::remove_file(partial).ok();
}

/// Whether `page` lies in a readable, non-writable, non-discardable section of `image`.
pub(super) fn readable(image: &Image, page: u32) -> bool {
    image.sections.iter().any(|&(first, pages)| page >= first && page - first < pages)
}

/// Whether `runs`' pages wait on the disk: up to `samples` of them, evenly spread, read one byte
/// each, until `enough` of them were slow. Also returns the pages read so isolated single-page
/// probe hits on a first launch are not baked into `launch-pages.bin`.
#[allow(unsafe_code)]
fn away(image: &Image, runs: &[(u32, u32)], samples: u32, enough: u32) -> (bool, Vec<u32>) {
    let total: u64 = runs.iter().map(|&(_, pages)| u64::from(pages)).sum();
    let count = u64::from(samples).min(total);
    if count == 0 {
        return (false, Vec::new());
    }
    let mut sampled = Vec::with_capacity(count as usize);
    let mut slow = 0;
    for i in 0..count {
        let mut nth = total * (2 * i + 1) / (2 * count);
        let Some(page) = runs.iter().find_map(|&(first, pages)| {
            if nth < u64::from(pages) {
                return Some(u64::from(first) + nth);
            }
            nth -= u64::from(pages);
            None
        }) else {
            continue;
        };
        let Ok(page) = u32::try_from(page) else {
            continue;
        };
        if page >= image.pages || !readable(image, page) {
            continue;
        }
        sampled.push(page);
        let started = Instant::now();
        // SAFETY: `page` is verified against `image.pages` and `readable(image, page)` (a readable,
        // non-writable, non-discardable code/constants section of this image), which stays mapped
        // and readable for the life of the process.
        std::hint::black_box(unsafe { std::ptr::read_volatile(image.base.at(page as usize * image.page)) });
        if started.elapsed() >= AWAY {
            slow += 1;
            // Enough to say so: each further sample of an exe that is away waits on the disk
            // (a read of its own, 200-400 us), before the ask that would bring it in.
            if slow >= enough {
                return (true, sampled);
            }
        }
    }
    (false, sampled)
}

/// Drops isolated 1-page runs that match a page probed by [`away`], keeping any sampled page whose
/// immediate neighbor was also faulted by real launch activity. Expects `runs` to be coalesced
/// (`join(runs, 0)`).
fn strip_isolated_samples(runs: &mut Runs, sampled: &mut Vec<u32>) {
    sampled.sort_unstable();
    sampled.dedup();
    runs.retain(|&(first, len)| len > 1 || sampled.binary_search(&first).is_err());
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

/// Appends a single resident `page` (in ascending order) to `runs`, extending the trailing run
/// when contiguous.
pub(super) fn push_page(runs: &mut Runs, page: u32) {
    match runs.last_mut() {
        Some((start, len)) if *start + *len == page => *len += 1,
        _ => runs.push((page, 1)),
    }
}

/// `runs` sorted, with neighbours and near neighbours (at most `gap` pages apart) made one.
pub(super) fn join(mut runs: Runs, gap: u32) -> Runs {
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
