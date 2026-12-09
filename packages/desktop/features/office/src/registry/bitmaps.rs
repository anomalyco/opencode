//! Host-RAM RGBA bitmap budget and idle off-page eviction for open Office documents.
//!
//! Keeps each document's active displayed pages (including multi-page viewport seams) instant
//! even when a single zoomed 4K page exceeds the budget on its own, allows one prefetched page on
//! each side of the painted range while scrolling, enforces a **global** [`MAX_TOTAL_BITMAP_BYTES`]
//! (`32 MiB`) ceiling across all open Office documents (evicting other docs' off-page slots, then
//! stale background docs, then the active doc's unprotected prefetch), and releases off-page
//! bitmaps once a document stops painting or when `App::on_rest` runs.

use std::cmp::Reverse;
use std::collections::HashMap;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use office_protocol::Request;
use rune::time::Instant;

use super::{KEPT_AROUND, MAX_PAGE_DIM, MAX_PAGE_PIXELS, Open, PageSlot, REGISTRY, Registry, State, Target};
use crate::engine;

/// Maximum resident host-RAM RGBA8 bitmap bytes kept per open paginated Office document (`32 MiB`).
/// Currently painted pages (and one immediate neighbor on each side while scrolling) remain exempt
/// so visible seams stay instant and HiDPI forward prefetch is never starved.
pub const MAX_OPEN_BITMAP_BYTES: usize = 32 * 1024 * 1024;

/// Maximum combined resident bitmap bytes across ALL open Office documents (`32 MiB`).
pub const MAX_TOTAL_BITMAP_BYTES: usize = MAX_OPEN_BITMAP_BYTES;

/// Minimum interval between automatic idle sweeps inside [`super::poll`].
const IDLE_SWEEP_INTERVAL: Duration = Duration::from_secs(5);

/// Evict off-page RGBA bitmaps once an open document has not been painted for this long.
const IDLE_EVICT_AFTER: Duration = Duration::from_secs(30);

/// Grace window protecting simultaneously visible split-pane / multi-window documents during
/// global-budget fallback eviction of background tabs.
const RECENTLY_PAINTED_GRACE: Duration = Duration::from_secs(1);

/// Set whenever a macOS GPU-backed `Bitmap` is dropped so `OfficeCompositor::prepare` runs a
/// non-blocking `device.poll(Poll)` and returns the `IOSurface` slot credit promptly.
#[cfg(target_os = "macos")]
static MAC_GPU_EVICTED: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
pub(super) fn note_mac_gpu_evicted() {
    MAC_GPU_EVICTED.store(true, Ordering::Release);
}

#[cfg(target_os = "macos")]
pub(crate) fn take_mac_gpu_evicted() -> bool {
    MAC_GPU_EVICTED.swap(false, Ordering::AcqRel)
}

#[cfg(target_os = "macos")]
fn is_gpu_slot(slot: &PageSlot) -> bool {
    slot.bitmap.as_ref().is_some_and(|b| {
        matches!(b.pixels, super::BitmapPixels::GpuPending(_) | super::BitmapPixels::GpuImported { .. })
    })
}

/// Explicit state machine gating automatic background idle sweeps in [`super::poll`].
#[derive(Default)]
pub(super) enum IdleSweep {
    #[default]
    Idle,
    Armed { last: Instant },
}

enum SweepEvent {
    DocsEmpty,
    Tick(Instant),
}

enum SweepEffect {
    None,
    EvictIdle(Instant),
}

fn step_sweep(state: &mut IdleSweep, event: SweepEvent) -> SweepEffect {
    match (&*state, event) {
        (_, SweepEvent::DocsEmpty) => {
            *state = IdleSweep::Idle;
            SweepEffect::None
        }
        (IdleSweep::Idle, SweepEvent::Tick(now)) => {
            *state = IdleSweep::Armed { last: now };
            SweepEffect::EvictIdle(now)
        }
        (IdleSweep::Armed { last }, SweepEvent::Tick(now))
            if now.saturating_duration_since(*last) >= IDLE_SWEEP_INTERVAL =>
        {
            *state = IdleSweep::Armed { last: now };
            SweepEffect::EvictIdle(now)
        }
        (IdleSweep::Armed { .. }, SweepEvent::Tick(_)) => SweepEffect::None,
    }
}

fn slot_bitmap_bytes(slot: &PageSlot) -> usize {
    slot.bitmap.as_ref().map_or(0, |bmp| bmp.retained_bytes())
}

fn slot_estimated_bytes(slot: &PageSlot) -> usize {
    let actual = slot_bitmap_bytes(slot);
    if slot.failed {
        return actual;
    }
    let asked = slot
        .asked_size
        .map_or(0, |[w, h]| (w as usize).saturating_mul(h as usize).saturating_mul(4));
    actual.max(asked)
}

fn page_bitmap_bytes(open: &Open) -> usize {
    open.bitmaps.values().map(slot_bitmap_bytes).fold(0usize, usize::saturating_add)
}

fn page_estimated_bytes(open: &Open) -> usize {
    open.bitmaps.values().map(slot_estimated_bytes).fold(0usize, usize::saturating_add)
}

fn is_stale_background(id: u64, open: &Open, active_doc_id: Option<u64>, now: Instant) -> bool {
    active_doc_id != Some(id) && now.saturating_duration_since(open.last_painted) >= RECENTLY_PAINTED_GRACE
}

/// Counts all page bitmaps plus evictable stale-background sheet frames (excluding active /
/// recently-painted sheet viewports so a single 4K sheet cannot trigger perpetual eviction loops).
fn total_registry_budget_bytes(r: &Registry, active_doc_id: Option<u64>, now: Instant) -> usize {
    r.docs
        .iter()
        .filter_map(|(&id, doc)| match &doc.state {
            State::Open(open) => {
                let mut bytes = page_bitmap_bytes(open);
                if is_stale_background(id, open, active_doc_id, now)
                    && let Some(frame) = &open.sheet.frame
                {
                    bytes = bytes.saturating_add(frame.bitmap.retained_bytes());
                }
                Some(bytes)
            }
            _ => None,
        })
        .fold(0usize, usize::saturating_add)
}

fn total_registry_estimated_bytes(r: &Registry, active_doc_id: Option<u64>, now: Instant) -> usize {
    r.docs
        .iter()
        .filter_map(|(&id, doc)| match &doc.state {
            State::Open(open) => {
                let mut bytes = page_estimated_bytes(open);
                if is_stale_background(id, open, active_doc_id, now)
                    && let Some(frame) = &open.sheet.frame
                {
                    bytes = bytes.saturating_add(frame.bitmap.retained_bytes());
                }
                Some(bytes)
            }
            _ => None,
        })
        .fold(0usize, usize::saturating_add)
}

fn is_adjacent_to_painted(open: &Open, page: usize) -> bool {
    let Some((lo, hi)) = open.painted_range else { return false };
    page.checked_add(1) == Some(lo) || hi.checked_add(1) == Some(page)
}

fn is_protected(
    open: &Open,
    page: usize,
    slot: &PageSlot,
    keep_all_painted: bool,
    keep_adjacent: bool,
) -> bool {
    if open.anchor_page == Some(page) {
        return true;
    }
    if keep_all_painted && open.paint_epoch > 0 && slot.paint_epoch == open.paint_epoch {
        return true;
    }
    keep_adjacent && is_adjacent_to_painted(open, page)
}

fn evict_slot(bitmaps: &mut HashMap<usize, PageSlot>, page: usize) -> usize {
    let Some(slot) = bitmaps.get_mut(&page) else { return 0 };
    #[cfg(target_os = "macos")]
    let was_gpu = is_gpu_slot(slot);
    let freed = slot_bitmap_bytes(slot);
    if slot.failed {
        // Keep the failure badge flag visible while freeing any stale bitmap bytes.
        slot.bitmap = None;
        slot.asked_size = None;
    } else {
        bitmaps.remove(&page);
    }
    #[cfg(target_os = "macos")]
    if was_gpu {
        note_mac_gpu_evicted();
    }
    freed
}

fn evict_sheet_frame(open: &mut Open) -> usize {
    let Some(frame) = open.sheet.frame.take() else { return 0 };
    let dropped = frame.bitmap.retained_bytes();
    open.sheet.asked = None;
    #[cfg(target_os = "macos")]
    if matches!(
        frame.bitmap.pixels,
        super::BitmapPixels::GpuPending(_) | super::BitmapPixels::GpuImported { .. }
    ) {
        note_mac_gpu_evicted();
    }
    dropped
}

/// Drops farthest off-screen RGBA bitmaps until `open` fits within [`MAX_OPEN_BITMAP_BYTES`].
/// Never evicts `open.anchor_page`, pages painted in the latest compositor frame, or the single
/// immediate neighbor on each side of the painted range while scrolling.
pub(super) fn enforce_budget(open: &mut Open) -> usize {
    let mut freed = 0usize;
    let mut total = page_bitmap_bytes(open);
    // Before the compositor paints its first frame, keep a single pre-rendered initial page so an
    // oversized zoomed first page is not discarded before it can appear on screen.
    if total > MAX_OPEN_BITMAP_BYTES
        && !(open.anchor_page.is_none()
            && open.bitmaps.values().filter(|s| s.bitmap.is_some()).count() <= 1)
    {
        let anchor = open.anchor_page.unwrap_or(0);
        let mut candidates: Vec<(usize, usize, usize, u64)> = open
            .bitmaps
            .iter()
            .filter(|(page, slot)| slot.bitmap.is_some() && !is_protected(open, **page, slot, true, true))
            .map(|(&page, slot)| (page, slot_bitmap_bytes(slot), page.abs_diff(anchor), slot.paint_epoch))
            .collect();
        // Evict farthest from the active page first; prefer dropping speculative unpainted neighbors
        // before recently painted ones, then larger bitmaps.
        candidates.sort_unstable_by_key(|&(page, bytes, dist, epoch)| (Reverse(dist), epoch, Reverse(bytes), Reverse(page)));

        for (page, _, _, _) in candidates {
            if total <= MAX_OPEN_BITMAP_BYTES {
                break;
            }
            let dropped = evict_slot(&mut open.bitmaps, page);
            total = total.saturating_sub(dropped);
            freed = freed.saturating_add(dropped);
        }
    }
    #[cfg(target_os = "macos")]
    {
        freed = freed.saturating_add(enforce_mac_gpu_slot_budget(open));
    }
    freed
}

/// Enforces the **global** [`MAX_TOTAL_BITMAP_BYTES`] (`32 MiB`) ceiling across all open Office
/// documents:
/// 1. Pass 1: evict off-page slots from other open docs (oldest painted first).
/// 2. Pass 2: evict stale background docs' remaining page bitmaps (deterministic sorted order)
///    and stale background sheet frames (skipping any doc painted within [`RECENTLY_PAINTED_GRACE`]
///    so split-pane and multi-window views remain instant).
/// 3. Pass 3: trim unprotected prefetch slots on `active_doc_id` (preserving the pre-first-paint
///    single-page guard, painted pages, and `+/- 1` neighbors).
pub(super) fn enforce_global_budget(r: &mut Registry, active_doc_id: Option<u64>) -> usize {
    let now = Instant::now();
    let mut total = total_registry_budget_bytes(r, active_doc_id, now);
    if total <= MAX_TOTAL_BITMAP_BYTES {
        return 0;
    }
    let mut freed = 0usize;

    // Pass 1: evict off-page slots (including speculative neighbors) in other open docs first.
    let mut other_off_page: Vec<(Instant, u64, usize, usize, usize, u64)> = Vec::new();
    for (&id, doc) in &r.docs {
        if active_doc_id == Some(id) {
            continue;
        }
        let State::Open(open) = &doc.state else { continue };
        let anchor = open.anchor_page.unwrap_or(0);
        for (&page, slot) in &open.bitmaps {
            if slot.bitmap.is_some() && !is_protected(open, page, slot, true, false) {
                other_off_page.push((
                    open.last_painted,
                    id,
                    page,
                    slot_bitmap_bytes(slot),
                    page.abs_diff(anchor),
                    slot.paint_epoch,
                ));
            }
        }
    }
    other_off_page.sort_unstable_by_key(|&(painted, id, page, bytes, dist, epoch)| {
        (painted, Reverse(dist), epoch, Reverse(bytes), id, Reverse(page))
    });
    for (_, id, page, _, _, _) in other_off_page {
        if total <= MAX_TOTAL_BITMAP_BYTES {
            break;
        }
        if let Some(doc) = r.docs.get_mut(&id)
            && let State::Open(open) = &mut doc.state
        {
            let dropped = evict_slot(&mut open.bitmaps, page);
            total = total.saturating_sub(dropped);
            freed = freed.saturating_add(dropped);
        }
    }

    // Pass 2: evict stale background docs' remaining bitmaps and sheet frames before touching the
    // active document's scroll prefetch (respecting RECENTLY_PAINTED_GRACE for visible windows).
    if total > MAX_TOTAL_BITMAP_BYTES {
        let mut stale_docs: Vec<(Instant, u64)> = r
            .docs
            .iter()
            .filter_map(|(&id, doc)| {
                let State::Open(open) = &doc.state else { return None };
                if !is_stale_background(id, open, active_doc_id, now) {
                    return None;
                }
                let bytes = page_bitmap_bytes(open)
                    .saturating_add(open.sheet.frame.as_ref().map_or(0, |f| f.bitmap.retained_bytes()));
                (bytes > 0).then_some((open.last_painted, id))
            })
            .collect();
        stale_docs.sort_unstable_by_key(|&(painted, id)| (painted, id));
        for (_, id) in stale_docs {
            if total <= MAX_TOTAL_BITMAP_BYTES {
                break;
            }
            let Some(doc) = r.docs.get_mut(&id) else { continue };
            let State::Open(open) = &mut doc.state else { continue };
            let anchor = open.anchor_page.unwrap_or(0);
            let mut pages: Vec<(usize, usize, usize, u64)> = open
                .bitmaps
                .iter()
                .filter(|(_, s)| s.bitmap.is_some())
                .map(|(&p, s)| (p, slot_bitmap_bytes(s), p.abs_diff(anchor), s.paint_epoch))
                .collect();
            pages.sort_unstable_by_key(|&(p, bytes, dist, epoch)| (Reverse(dist), epoch, Reverse(bytes), Reverse(p)));
            for (page, _, _, _) in pages {
                if total <= MAX_TOTAL_BITMAP_BYTES {
                    break;
                }
                let dropped = evict_slot(&mut open.bitmaps, page);
                total = total.saturating_sub(dropped);
                freed = freed.saturating_add(dropped);
            }
            if total > MAX_TOTAL_BITMAP_BYTES {
                let dropped = evict_sheet_frame(open);
                total = total.saturating_sub(dropped);
                freed = freed.saturating_add(dropped);
            }
        }
    }

    // Pass 3: trim unprotected slots on the active doc (keeping pre-first-paint single-page guard).
    if total > MAX_TOTAL_BITMAP_BYTES
        && let Some(active_id) = active_doc_id
        && let Some(doc) = r.docs.get_mut(&active_id)
        && let State::Open(open) = &mut doc.state
        && !(open.anchor_page.is_none()
            && open.bitmaps.values().filter(|s| s.bitmap.is_some()).count() <= 1)
    {
        let anchor = open.anchor_page.unwrap_or(0);
        let mut candidates: Vec<(usize, usize, usize, u64)> = open
            .bitmaps
            .iter()
            .filter(|(page, slot)| slot.bitmap.is_some() && !is_protected(open, **page, slot, true, true))
            .map(|(&page, slot)| (page, slot_bitmap_bytes(slot), page.abs_diff(anchor), slot.paint_epoch))
            .collect();
        candidates.sort_unstable_by_key(|&(page, bytes, dist, epoch)| {
            (Reverse(dist), epoch, Reverse(bytes), Reverse(page))
        });
        for (page, _, _, _) in candidates {
            if total <= MAX_TOTAL_BITMAP_BYTES {
                break;
            }
            let dropped = evict_slot(&mut open.bitmaps, page);
            total = total.saturating_sub(dropped);
            freed = freed.saturating_add(dropped);
        }
    }

    freed
}

/// Evicts off-page slots from other open documents to make room for an incoming prefetch request
/// within [`MAX_TOTAL_BITMAP_BYTES`].
fn trim_other_docs_for_room(r: &mut Registry, active_doc_id: u64, need: usize, estimated: &mut usize) {
    let mut candidates: Vec<(Instant, u64, usize, usize, usize, u64)> = Vec::new();
    for (&id, doc) in &r.docs {
        if id == active_doc_id {
            continue;
        }
        let State::Open(open) = &doc.state else { continue };
        let anchor = open.anchor_page.unwrap_or(0);
        for (&page, slot) in &open.bitmaps {
            let est = slot_estimated_bytes(slot);
            if est > 0 && !is_protected(open, page, slot, true, false) {
                candidates.push((open.last_painted, id, page, est, page.abs_diff(anchor), slot.paint_epoch));
            }
        }
    }
    candidates.sort_unstable_by_key(|&(painted, id, page, est, dist, epoch)| {
        (painted, Reverse(dist), epoch, Reverse(est), id, Reverse(page))
    });
    for (_, id, page, est, _, _) in candidates {
        if estimated.saturating_add(need) <= MAX_TOTAL_BITMAP_BYTES {
            break;
        }
        if let Some(doc) = r.docs.get_mut(&id)
            && let State::Open(open) = &mut doc.state
        {
            evict_slot(&mut open.bitmaps, page);
            *estimated = estimated.saturating_sub(est);
        }
    }
}

/// Bounds resident in-place macOS `IOSurface` pages per open document to
/// `active_max_slots() - 1` (at least 1) by retiring farthest unprotected off-screen pages first
/// so scrolling past slot `N` returns a credit for page `N + 1`. Never evicts `anchor_page` or
/// currently painted pages; if more pages than `max_slots` are painted simultaneously, overflow
/// renders cleanly on the RGBA8 byte lane.
#[cfg(target_os = "macos")]
fn enforce_mac_gpu_slot_budget(open: &mut Open) -> usize {
    let mut gpu_count = open.bitmaps.values().filter(|s| is_gpu_slot(s)).count();
    let cap = (crate::gpu_lane::active_max_slots() as usize).saturating_sub(1).max(1);
    if gpu_count <= cap {
        return 0;
    }
    if open.anchor_page.is_none() && gpu_count <= 1 {
        return 0;
    }
    let anchor = open.anchor_page.unwrap_or(0);
    let mut candidates: Vec<(usize, usize, usize, u64)> = open
        .bitmaps
        .iter()
        .filter(|(page, slot)| is_gpu_slot(slot) && !is_protected(open, **page, slot, true, false))
        .map(|(&page, slot)| (page, slot_bitmap_bytes(slot), page.abs_diff(anchor), slot.paint_epoch))
        .collect();
    candidates.sort_unstable_by_key(|&(page, bytes, dist, epoch)| {
        (Reverse(dist), epoch, Reverse(bytes), Reverse(page))
    });
    let mut freed = 0usize;
    for (page, _, _, _) in candidates {
        if gpu_count <= cap {
            break;
        }
        freed = freed.saturating_add(evict_slot(&mut open.bitmaps, page));
        gpu_count = gpu_count.saturating_sub(1);
    }
    freed
}

/// Evicts unprotected off-page macOS `IOSurface` frames from other open documents when combined
/// resident GPU pages across tabs exceed `active_max_slots() - 1`, keeping every tab's
/// `anchor_page` and painted pages instant.
#[cfg(target_os = "macos")]
fn trim_other_docs_mac_gpu_slots(r: &mut Registry, active_doc_id: u64) {
    let cap = (crate::gpu_lane::active_max_slots() as usize).saturating_sub(1).max(1);
    let mut total: usize = r
        .docs
        .values()
        .filter_map(|d| match &d.state {
            State::Open(open) => Some(open.bitmaps.values().filter(|s| is_gpu_slot(s)).count()),
            _ => None,
        })
        .sum();
    if total <= cap {
        return;
    }
    for (&id, doc) in r.docs.iter_mut() {
        if id == active_doc_id || total <= cap {
            continue;
        }
        let State::Open(open) = &mut doc.state else { continue };
        let anchor = open.anchor_page.unwrap_or(0);
        let mut pages: Vec<(usize, usize, u64)> = open
            .bitmaps
            .iter()
            .filter(|(page, slot)| is_gpu_slot(slot) && !is_protected(open, **page, slot, true, false))
            .map(|(&page, slot)| (page, page.abs_diff(anchor), slot.paint_epoch))
            .collect();
        pages.sort_unstable_by_key(|&(page, dist, epoch)| (Reverse(dist), epoch, Reverse(page)));
        for (page, _, _) in pages {
            if total <= cap {
                break;
            }
            evict_slot(&mut open.bitmaps, page);
            total = total.saturating_sub(1);
        }
    }
}

/// Evicts unprotected slots strictly farther from `focus` than `req_dist` so forward/backward
/// prefetching on HiDPI screens is not starved by stale pages kept behind the viewport.
fn make_room(open: &mut Open, focus: usize, req_dist: usize, need: usize, estimated: &mut usize) {
    let mut candidates: Vec<(usize, usize, usize, u64)> = open
        .bitmaps
        .iter()
        .filter(|(page, slot)| {
            page.abs_diff(focus) > req_dist
                && slot_estimated_bytes(slot) > 0
                && !is_protected(open, **page, slot, true, true)
        })
        .map(|(&page, slot)| (page, slot_estimated_bytes(slot), page.abs_diff(focus), slot.paint_epoch))
        .collect();
    candidates.sort_unstable_by_key(|&(page, bytes, dist, epoch)| (Reverse(dist), epoch, Reverse(bytes), Reverse(page)));

    for (page, est, _, _) in candidates {
        if estimated.saturating_add(need) <= MAX_TOTAL_BITMAP_BYTES {
            break;
        }
        evict_slot(&mut open.bitmaps, page);
        *estimated = estimated.saturating_sub(est);
    }
}

/// Evicts every off-page RGBA bitmap for `open`, leaving all pages painted in the latest
/// compositor frame (including two-page viewport seams) instant.
fn evict_off_page(open: &mut Open) -> usize {
    if open.bitmaps.is_empty() {
        return 0;
    }
    let evictable: Vec<usize> = open
        .bitmaps
        .iter()
        .filter(|(page, slot)| slot.bitmap.is_some() && !is_protected(open, **page, slot, true, false))
        .map(|(&page, _)| page)
        .collect();
    let mut freed = 0usize;
    for page in evictable {
        freed = freed.saturating_add(evict_slot(&mut open.bitmaps, page));
    }
    freed
}

/// Records which Office effect marks the compositor is painting this frame, advancing each visible
/// document's paint epoch and immediately trimming any scrolled-off bitmaps past the global budget.
pub fn note_painted(marks: &[u32]) {
    if marks.is_empty() {
        return;
    }
    let now = Instant::now();
    REGISTRY.with_borrow_mut(|r| {
        let mut pages_by_doc: Vec<(u64, usize)> = Vec::new();
        let mut sheet_docs: Vec<u64> = Vec::new();
        for mark in marks {
            let Some(&(id, target)) = r.marks.get(mark) else { continue };
            match target {
                Target::Page(page) => pages_by_doc.push((id, page)),
                Target::Sheet => sheet_docs.push(id),
            }
        }
        let mut last_active_doc = None;
        for id in sheet_docs {
            if let Some(doc) = r.docs.get_mut(&id)
                && let State::Open(open) = &mut doc.state
            {
                open.last_painted = now;
                last_active_doc = Some(id);
            }
        }
        if !pages_by_doc.is_empty() {
            pages_by_doc.sort_unstable();
            pages_by_doc.dedup();
            let mut i = 0;
            while i < pages_by_doc.len() {
                let id = pages_by_doc[i].0;
                let start = i;
                while i < pages_by_doc.len() && pages_by_doc[i].0 == id {
                    i += 1;
                }
                let slice = &pages_by_doc[start..i];
                if let Some(doc) = r.docs.get_mut(&id)
                    && let State::Open(open) = &mut doc.state
                {
                    let next_epoch = open.paint_epoch.wrapping_add(1).max(1);
                    open.paint_epoch = next_epoch;
                    open.last_painted = now;
                    // Anchor strictly from compositor-observed pages (never `pages::near`'s estimate,
                    // which excludes speaker notes height and can otherwise drift from what is drawn).
                    open.painted_range = Some((slice[0].1, slice[slice.len() - 1].1));
                    open.anchor_page = Some(slice[(slice.len() - 1) / 2].1);
                    for &(_, page) in slice {
                        if let Some(slot) = open.bitmaps.get_mut(&page) {
                            slot.paint_epoch = next_epoch;
                        }
                    }
                    enforce_budget(open);
                    last_active_doc = Some(id);
                }
            }
        }
        if last_active_doc.is_some() {
            enforce_global_budget(r, last_active_doc);
        }
    });
}

/// Time-gated background sweep called from [`super::poll`]. Returns total RGBA bytes freed without
/// triggering redraws.
pub(super) fn evict_idle_if_due(r: &mut Registry) -> usize {
    let event = if r.docs.is_empty() {
        SweepEvent::DocsEmpty
    } else {
        SweepEvent::Tick(Instant::now())
    };
    match step_sweep(&mut r.idle_sweep, event) {
        SweepEffect::None => 0,
        SweepEffect::EvictIdle(now) => evict_idle_at(r, now),
    }
}

fn evict_idle_at(r: &mut Registry, now: Instant) -> usize {
    let mut freed = 0usize;
    for doc in r.docs.values_mut() {
        if let State::Open(open) = &mut doc.state
            && now.saturating_duration_since(open.last_painted) >= IDLE_EVICT_AFTER
        {
            freed = freed.saturating_add(evict_off_page(open));
        }
    }
    freed.saturating_add(enforce_global_budget(r, None))
}

/// Evicts off-page RGBA bitmaps for any open Office document that has not been painted recently,
/// keeping currently painted pages instant. Returns the total RGBA bytes released.
pub fn evict_idle() -> usize {
    let now = Instant::now();
    REGISTRY.with_borrow_mut(|r| evict_idle_at(r, now))
}

/// Immediately evicts off-page RGBA bitmaps across every open Office document (for idle / rest
/// reclaim), trims stale background documents over [`MAX_TOTAL_BITMAP_BYTES`], and keeps currently
/// painted pages instant. Returns the total RGBA bytes released.
pub fn on_rest() -> usize {
    let freed = REGISTRY.with_borrow_mut(|r| {
        let mut freed = 0usize;
        for doc in r.docs.values_mut() {
            if let State::Open(open) = &mut doc.state {
                freed = freed.saturating_add(evict_off_page(open));
            }
        }
        freed.saturating_add(enforce_global_budget(r, None))
    });
    if crate::gpu_lane::is_any_epoch_active() {
        engine::send(Request::TrimGpuPool, None);
    }
    freed
}

/// Pages `from..to` are on screen or near it: pre-requests missing pages nearest the compositor's
/// active page within the global [`MAX_TOTAL_BITMAP_BYTES`] budget (evicting farther unprotected
/// slots in other documents and the active document to make room, and always permitting one
/// neighbor on each side of the painted range), and evicts far-away page bitmaps.
pub fn show_pages(id: u64, from: usize, to: usize) {
    let now = Instant::now();
    REGISTRY.with_borrow_mut(|r| {
        let (focus, missing, ratio, doc_width, doc_zoom) = {
            let Some(doc) = r.docs.get_mut(&id) else { return };
            let State::Open(open) = &mut doc.state else { return };
            let to = to.min(open.pages.len());
            if from >= to {
                return;
            }
            // Keep `open.anchor_page` compositor-owned; fall back to `from` only before first paint.
            let focus = open.anchor_page.unwrap_or(from);

            let (keep_from, keep_to) = (from.saturating_sub(KEPT_AROUND), to + KEPT_AROUND);
            let anchor_page = open.anchor_page;
            let paint_epoch = open.paint_epoch;
            let painted_range = open.painted_range;
            open.bitmaps.retain(|&page, slot| {
                let is_painted = anchor_page == Some(page) || (paint_epoch > 0 && slot.paint_epoch == paint_epoch);
                let is_adj = painted_range.is_some_and(|(lo, hi)| page.checked_add(1) == Some(lo) || hi.checked_add(1) == Some(page));
                let keep = (keep_from..keep_to).contains(&page) || slot.failed || is_painted || is_adj;
                #[cfg(target_os = "macos")]
                if !keep && is_gpu_slot(slot) {
                    note_mac_gpu_evicted();
                }
                keep
            });
            enforce_budget(open);

            let ratio = if open.page_ratio > 0.0 { open.page_ratio } else { 1.0 };
            let mut missing: Vec<usize> = (from..to).filter(|page| !open.bitmaps.contains_key(page)).collect();
            missing.sort_unstable_by_key(|&page| (page.abs_diff(focus), page));
            (focus, missing, ratio, doc.width, doc.zoom)
        };
        enforce_global_budget(r, Some(id));

        let mut estimated = total_registry_estimated_bytes(r, Some(id), now);
        for page in missing {
            let (pw, ph, need) = {
                let Some(doc) = r.docs.get(&id) else { return };
                let State::Open(open) = &doc.state else { return };
                let info = &open.pages[page];
                let scale = f64::from(super::super::pages::fit(doc_width, doc_zoom, info.width).max(0.1));
                let w = (info.width * scale * ratio).max(1.0);
                let h = (info.height * scale * ratio).max(1.0);
                let fit = (MAX_PAGE_PIXELS / (w * h)).sqrt().min(MAX_PAGE_DIM / w.max(h)).min(1.0);
                let pw = (w * fit).round().max(1.0) as u32;
                let ph = (h * fit).round().max(1.0) as u32;
                let need = (pw as usize).saturating_mul(ph as usize).saturating_mul(4);
                (pw, ph, need)
            };
            if estimated.saturating_add(need) > MAX_TOTAL_BITMAP_BYTES {
                trim_other_docs_for_room(r, id, need, &mut estimated);
            }
            let Some(doc) = r.docs.get_mut(&id) else { return };
            let State::Open(open) = &mut doc.state else { return };
            if estimated.saturating_add(need) > MAX_TOTAL_BITMAP_BYTES {
                make_room(open, focus, page.abs_diff(focus), need, &mut estimated);
            }
            // Only genuinely painted pages, their immediate +/-1 neighbors, or the single initial
            // `from` page before first paint bypass the global 32 MiB host-RAM budget.
            let bypass = open.anchor_page == Some(page)
                || (open.anchor_page.is_none() && page == from)
                || is_adjacent_to_painted(open, page);
            if !bypass && estimated.saturating_add(need) > MAX_TOTAL_BITMAP_BYTES {
                continue;
            }
            estimated = estimated.saturating_add(need);
            open.page_ticket += 1;
            let ticket = open.page_ticket;
            open.bitmaps.insert(
                page,
                PageSlot { bitmap: None, asked_size: Some([pw, ph]), ticket, paint_epoch: 0, failed: false },
            );
            engine::send(
                Request::RenderPage { doc_id: id, page, pixel_width: pw, pixel_height: ph, ticket },
                None,
            );
        }
        #[cfg(target_os = "macos")]
        trim_other_docs_mac_gpu_slots(r, id);
    });
}
