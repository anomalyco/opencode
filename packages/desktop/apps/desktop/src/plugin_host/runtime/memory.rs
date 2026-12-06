//! The app process's memory for `Diagnostics:Memory`: what the OS counts and what the app's
//! counting allocator holds.

use serde_json::{Value, json};

/// The report as JSON: `footprint`, `footprintPeak`, `resident` and `heap`.
pub fn report() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let usage = procwatch::usage();
        let heap = procwatch::alloc::heap().map_or(Value::Null, |h| {
            let tags: serde_json::Map<String, Value> = h.tags.iter().map(|(name, bytes)| ((*name).to_owned(), json!(bytes))).collect();
            json!({ "live": h.live, "peak": h.peak, "allocations": h.allocations, "largest": h.largest, "tags": tags })
        });
        json!({
            "footprint": usage.footprint,
            "footprintPeak": usage.footprint_peak,
            "resident": usage.resident,
            "heap": heap,
        })
        .to_string()
    }
    #[cfg(target_arch = "wasm32")]
    {
        json!({
            "footprint": Value::Null,
            "footprintPeak": Value::Null,
            "resident": Value::Null,
            "heap": Value::Null,
        })
        .to_string()
    }
}

/// What each plugin's JS VMs hold, as of the last poll, for a measuring build's heap dumps.
#[cfg(feature = "alloc-sites")]
static VMS: std::sync::Mutex<Vec<(String, usize)>> = std::sync::Mutex::new(Vec::new());

/// Explicit per-window round-robin state machine for staggered incremental PsychoScript JS GC
/// during active 30-second sweeps: steps each running window half with a bounded
/// `Session::gc_step()` once per cycle, then advances the shared UI-thread app-half cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GcCursor {
    /// Fresh cycle or just completed a full rest GC.
    #[default]
    Idle,
    /// Next active sweep steps running window-half `index`.
    WindowHalf { index: usize },
    /// Next active sweep steps the next process-wide app half via [`APP_HALF_GC`]; `taken`
    /// counts how many app-half turns this window has yielded in the current cycle.
    AppHalfTurn { taken: usize },
}

/// Explicit UI-thread-shared cursor over process-wide plugin app halves so multiple open windows
/// rotate cleanly across distinct app halves instead of stepping the same VM redundantly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AppHalfCursor {
    #[default]
    Idle,
    At { index: usize },
}

impl AppHalfCursor {
    fn index(self) -> usize {
        match self {
            Self::Idle => 0,
            Self::At { index } => index,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum AppHalfEvent {
    Stepped { visited: usize, total: usize },
    Empty,
    FullRest,
}

fn step_app_half_cursor(state: &mut AppHalfCursor, event: AppHalfEvent) {
    *state = match event {
        AppHalfEvent::Empty | AppHalfEvent::FullRest => AppHalfCursor::Idle,
        AppHalfEvent::Stepped { visited, total } if total > 0 => {
            AppHalfCursor::At { index: (visited + 1) % total }
        }
        AppHalfEvent::Stepped { .. } => AppHalfCursor::Idle,
    };
}

thread_local! {
    static APP_HALF_GC: std::cell::Cell<AppHalfCursor> = const { std::cell::Cell::new(AppHalfCursor::Idle) };
}

#[derive(Clone, Copy, Debug)]
enum GcEvent {
    Sweep { window_vms: usize },
    AppHalfDone { taken: usize, app_vms: usize, window_vms: usize },
    FullRest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GcDecision {
    None,
    StepWindowHalf(usize),
    StepAppHalf { taken: usize },
}

fn next_after_window(index: usize, window_vms: usize) -> GcCursor {
    if index + 1 < window_vms {
        GcCursor::WindowHalf { index: index + 1 }
    } else {
        GcCursor::AppHalfTurn { taken: 0 }
    }
}

fn step_gc_cursor(state: &mut GcCursor, event: GcEvent) -> GcDecision {
    match (*state, event) {
        (_, GcEvent::FullRest) => {
            *state = GcCursor::Idle;
            GcDecision::None
        }
        (GcCursor::Idle, GcEvent::Sweep { window_vms }) => {
            if window_vms > 0 {
                *state = next_after_window(0, window_vms);
                GcDecision::StepWindowHalf(0)
            } else {
                GcDecision::StepAppHalf { taken: 0 }
            }
        }
        (GcCursor::WindowHalf { index }, GcEvent::Sweep { window_vms }) => {
            if index < window_vms {
                *state = next_after_window(index, window_vms);
                GcDecision::StepWindowHalf(index)
            } else {
                GcDecision::StepAppHalf { taken: 0 }
            }
        }
        (GcCursor::AppHalfTurn { taken }, GcEvent::Sweep { .. }) => {
            GcDecision::StepAppHalf { taken }
        }
        (_, GcEvent::AppHalfDone { app_vms: 0, window_vms: 0, .. }) => {
            *state = GcCursor::Idle;
            GcDecision::None
        }
        (_, GcEvent::AppHalfDone { app_vms: 0, window_vms, .. }) => {
            *state = next_after_window(0, window_vms);
            GcDecision::StepWindowHalf(0)
        }
        (_, GcEvent::AppHalfDone { taken, app_vms, window_vms }) => {
            let next_taken = taken.saturating_add(1);
            *state = if next_taken < app_vms {
                GcCursor::AppHalfTurn { taken: next_taken }
            } else if window_vms > 0 {
                GcCursor::WindowHalf { index: 0 }
            } else {
                GcCursor::AppHalfTurn { taken: 0 }
            };
            GcDecision::None
        }
    }
}

fn gc_step_window_half(app: &crate::App, idx: usize) -> bool {
    rune::Tracked::untracked(&app.plugins)
        .list
        .iter()
        .filter_map(|p| p.script())
        .nth(idx)
        .is_some_and(|script| script.with_session(|s| s.gc_step()).is_some())
}

fn gc_step_one_app_half() -> (bool, usize) {
    let target = APP_HALF_GC.with(|c| c.get().index());
    let mut total = 0usize;
    let mut stepped = false;
    let _ = super::app_half::each(|a| {
        if total == target {
            stepped = a.script.with_session(|s| s.gc_step()).is_some();
        }
        total += 1;
        None::<()>
    });
    if total == 0 {
        APP_HALF_GC.with(|c| {
            let mut cur = c.get();
            step_app_half_cursor(&mut cur, AppHalfEvent::Empty);
            c.set(cur);
        });
        return (false, 0);
    }
    let visited = if target < total {
        target
    } else {
        // App-half list shrank past `target`; wrap to index 0 on this turn.
        let mut seen = 0usize;
        let _ = super::app_half::each(|a| {
            if seen == 0 {
                stepped = a.script.with_session(|s| s.gc_step()).is_some();
            }
            seen += 1;
            None::<()>
        });
        0
    };
    APP_HALF_GC.with(|c| {
        let mut cur = c.get();
        step_app_half_cursor(&mut cur, AppHalfEvent::Stepped { visited, total });
        c.set(cur);
    });
    (stepped, total)
}

pub(crate) static GC_CURSOR: opencode_kernel::Slot<GcCursor> = opencode_kernel::Slot::new();

/// Active 30-second sweep: runs one bounded incremental `Session::gc_step()` (without walking the
/// full reachable heap graph) on at most one running plugin VM, rotating per-window halves via
/// [`GC_CURSOR`] and shared process-wide app halves via [`APP_HALF_GC`] without marking
/// `Tracked<Plugins>`. Full stop-the-world collection stays in [`collect_garbage`] (`App::on_rest`).
/// Returns `true` when a VM executed an incremental step.
pub fn collect_garbage_one(app: &mut crate::App) -> bool {
    let window_vms = rune::Tracked::untracked(&app.plugins)
        .list
        .iter()
        .filter(|p| p.script().is_some())
        .count();
    let prev = app.kernel.slots.try_untracked(&GC_CURSOR).copied().unwrap_or_default();
    let mut next = prev;
    let ran = match step_gc_cursor(&mut next, GcEvent::Sweep { window_vms }) {
        GcDecision::None => false,
        GcDecision::StepWindowHalf(idx) => gc_step_window_half(app, idx),
        GcDecision::StepAppHalf { taken } => {
            let (stepped, app_vms) = gc_step_one_app_half();
            match step_gc_cursor(&mut next, GcEvent::AppHalfDone { taken, app_vms, window_vms }) {
                GcDecision::StepWindowHalf(idx) => gc_step_window_half(app, idx),
                GcDecision::None | GcDecision::StepAppHalf { .. } => stepped,
            }
        }
    };
    if next != prev {
        *app.kernel.slots.get_or_default(&GC_CURSOR) = next;
    }
    ran
}

/// Resets the per-window and shared app-half incremental GC cursors after a full `App::on_rest`
/// collection.
pub fn reset_gc_cursor(app: &mut crate::App) {
    let prev = app.kernel.slots.try_untracked(&GC_CURSOR).copied().unwrap_or_default();
    let mut next = prev;
    let _ = step_gc_cursor(&mut next, GcEvent::FullRest);
    if next != prev {
        *app.kernel.slots.get_or_default(&GC_CURSOR) = next;
    }
    APP_HALF_GC.with(|c| {
        let mut cur = c.get();
        step_app_half_cursor(&mut cur, AppHalfEvent::FullRest);
        c.set(cur);
    });
}

/// `App::rest`: every running VM (window halves and app halves) collects its garbage in full.
pub fn collect_garbage(app: &crate::App) {
    for p in app.plugins.list.iter() { if let Some(s) = p.script() { s.collect_garbage(); } }
    super::app_half::each(|a| { a.script.collect_garbage(); None::<()> });
}

/// Notes each running VM's JS heap (window halves and app halves), for [`register_reports`].
#[cfg(feature = "alloc-sites")]
pub fn publish_vms(app: &crate::App) {
    let mut vms: Vec<(String, usize)> = app.plugins.list.iter().filter_map(|p| p.script().map(|s| (p.half.id.to_string(), s.memory()))).collect();
    vms.extend(super::app_half::each(|a| Some((format!("{}@app", a.half.id), a.script.memory()))));
    if let Ok(mut v) = VMS.lock() {
        *v = vms;
    }
}

/// A measuring build's heap dumps (procwatch `alloc-sites`) also list each plugin VM's JS heap
/// and SQLite's own heap, which the allocator sites can't name by plugin or see at all.
#[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
pub fn register_reports() {
    opencode_storage::count_sqlite_memory();
    procwatch::alloc::sites::contribute("plugin-vms", || VMS.lock().map(|v| v.iter().map(|(id, bytes)| format!("vm {bytes} {id}\n")).collect()).unwrap_or_default());
    procwatch::alloc::sites::contribute("sqlite", || {
        let (used, high) = opencode_storage::sqlite_memory();
        format!("sqlite {used} {high}\n")
    });
    procwatch::alloc::sites::contribute("mimalloc-pages", mimalloc_pages);
}

/// mimalloc's pages by block size: `size <block> <pages> <committed> <live bytes> <OS-committed>`, the slack
/// (committed less live) largest first, then `total` and the same for abandoned pages (a thread
/// that ended; seen only with `MIMALLOC_VISIT_ABANDONED=1`). Read from the dump thread while
/// others allocate, so a measure, not an exact count.
#[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
#[allow(unsafe_code)]
fn mimalloc_pages() -> String {
    #[repr(C)]
    struct Area { blocks: *mut std::ffi::c_void, reserved: usize, committed: usize, used: usize, block_size: usize, full_block_size: usize, reserved1: *mut std::ffi::c_void }
    type Visit = unsafe extern "C" fn(*const std::ffi::c_void, *const Area, *mut std::ffi::c_void, usize, *mut std::ffi::c_void) -> bool;
    unsafe extern "C" {
        fn mi_heap_main() -> *mut std::ffi::c_void;
        fn mi_heap_visit_blocks(heap: *mut std::ffi::c_void, visit_blocks: bool, visitor: Visit, arg: *mut std::ffi::c_void) -> bool;
        fn mi_heap_visit_abandoned_blocks(heap: *mut std::ffi::c_void, visit_blocks: bool, visitor: Visit, arg: *mut std::ffi::c_void) -> bool;
    }
    unsafe extern "C" fn visit(_: *const std::ffi::c_void, area: *const Area, block: *mut std::ffi::c_void, _: usize, arg: *mut std::ffi::c_void) -> bool {
        // SAFETY: mimalloc passes a live area, and `arg` is the map below, for this call only.
        let (area, by) = unsafe { (&*area, &mut *arg.cast::<std::collections::BTreeMap<usize, [usize; 4]>>()) };
        if block.is_null() {
            let e = by.entry(area.block_size).or_default();
            e[0] += 1;
            e[1] += area.committed;
            e[2] += area.used * area.block_size;
            e[3] += os_committed(area.blocks as usize, area.reserved);
        }
        true
    }
    let mut out = String::new();
    for (name, abandoned) in [("live", false), ("abandoned", true)] {
        let mut by = std::collections::BTreeMap::<usize, [usize; 4]>::new();
        let arg = (&raw mut by).cast();
        // SAFETY: plain calls into the linked mimalloc; the visitor writes only `by`.
        unsafe { if abandoned { mi_heap_visit_abandoned_blocks(mi_heap_main(), false, visit, arg); } else { mi_heap_visit_blocks(mi_heap_main(), false, visit, arg); } }
        let mut rows: Vec<_> = by.into_iter().collect();
        rows.sort_by_key(|(_, [_, _, u, os])| std::cmp::Reverse(os.saturating_sub(*u)));
        let total = rows.iter().fold([0usize; 4], |t, (_, r)| [t[0] + r[0], t[1] + r[1], t[2] + r[2], t[3] + r[3]]);
        out.push_str(&format!("{name} total {} {} {} {}\n", total[0], total[1], total[2], total[3]));
        for (size, [pages, committed, used, os]) in rows.iter().take(30) {
            out.push_str(&format!("{name} size {size} {pages} {committed} {used} {os}\n"));
        }
    }
    unsafe extern "C" {
        fn mi_stats_print_out(out: unsafe extern "C" fn(*const std::ffi::c_char, *mut std::ffi::c_void), arg: *mut std::ffi::c_void);
    }
    unsafe extern "C" fn line(msg: *const std::ffi::c_char, arg: *mut std::ffi::c_void) {
        // SAFETY: mimalloc passes a NUL-terminated message, and `arg` is the string below.
        let (msg, out) = unsafe { (std::ffi::CStr::from_ptr(msg), &mut *arg.cast::<String>()) };
        for l in msg.to_string_lossy().lines() { out.push_str("stats "); out.push_str(l); out.push('\n'); }
    }
    // SAFETY: a plain call into the linked mimalloc; the callback writes only `out`.
    unsafe { mi_stats_print_out(line, (&raw mut out).cast()) };
    out.push_str(&arena_slices());
    out
}

/// Bytes the OS has committed in `[start, start + len)`.
#[cfg(all(feature = "alloc-sites", target_os = "windows"))]
#[allow(unsafe_code)]
fn os_committed(start: usize, len: usize) -> usize {
    #[repr(C)]
    struct Info { base: usize, alloc_base: usize, alloc_protect: u32, partition: u16, size: usize, state: u32, protect: u32, kind: u32 }
    unsafe extern "system" {
        fn VirtualQuery(addr: usize, info: *mut Info, len: usize) -> usize;
    }
    let (mut at, end, mut sum) = (start, start + len, 0);
    while at < end {
        let mut info = Info { base: 0, alloc_base: 0, alloc_protect: 0, partition: 0, size: 0, state: 0, protect: 0, kind: 0 };
        // SAFETY: VirtualQuery only reads the address space and writes `info`.
        if unsafe { VirtualQuery(at, &mut info, std::mem::size_of::<Info>()) } == 0 || info.size == 0 { break; }
        let stop = (info.base + info.size).min(end);
        if info.state == 0x1000 { sum += stop - at; }
        at = stop;
    }
    sum
}

#[cfg(all(feature = "alloc-sites", not(target_os = "windows"), not(target_arch = "wasm32")))]
fn os_committed(_start: usize, _len: usize) -> usize {
    0
}

/// mimalloc's arenas slice by slice (`mi_arenas_print`, one character per 64 KiB slice), counted
/// by kind: `arena-slices <kind> <slices>`, then the map itself as `arena-map` lines. Kinds: p/f/s
/// pages in use (P/F/S not abandoned), i arena info, m metadata, ~ free and purgeable (committed,
/// purge scheduled), _ free and committed, . free and reserved only.
#[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
#[allow(unsafe_code)]
fn arena_slices() -> String {
    unsafe extern "C" {
        fn mi_register_output(out: Option<unsafe extern "C" fn(*const std::ffi::c_char, *mut std::ffi::c_void)>, arg: *mut std::ffi::c_void);
        fn mi_arenas_print();
    }
    unsafe extern "C" fn take(msg: *const std::ffi::c_char, arg: *mut std::ffi::c_void) {
        // SAFETY: mimalloc passes a NUL-terminated message, and `arg` is the string below.
        let (msg, out) = unsafe { (std::ffi::CStr::from_ptr(msg), &mut *arg.cast::<String>()) };
        out.push_str(&msg.to_string_lossy());
    }
    let mut raw = String::new();
    // SAFETY: plain calls into the linked mimalloc; the output goes to `raw` until it's put back.
    unsafe {
        mi_register_output(Some(take), (&raw mut raw).cast());
        mi_arenas_print();
        mi_register_output(None, std::ptr::null_mut());
    }
    // Drop the colour escapes (ESC [ ... m).
    let mut plain = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\x1B' { for c in chars.by_ref() { if c == 'm' { break; } } continue; }
        plain.push(c);
    }
    let mut counts = std::collections::BTreeMap::<char, usize>::new();
    let mut out = String::new();
    for line in plain.lines() {
        let body = line.trim_start();
        // Chunk rows start with the chunk's index; their slice characters follow it.
        if body.split_whitespace().next().is_some_and(|w| w.chars().all(|c| c.is_ascii_digit())) {
            for c in body.chars().skip_while(|c| c.is_ascii_digit() || *c == ' ') {
                if "pfsPFSim~_.".contains(c) { *counts.entry(c).or_default() += 1; }
            }
        }
        out.push_str("arena-map ");
        out.push_str(line);
        out.push('\n');
    }
    let mut head: String = counts.iter().map(|(k, n)| format!("arena-slices {k} {n}\n")).collect();
    head.push_str(&out);
    head
}
