//! Bounded thread-local width cache for collapsed activity group labels ([`super::fit`]).
//!
//! Caches per-track measured widths (`verb`, `chip`, `clause`), separator widths (`", "` and
//! `"\u{00b7}"`), and overflow suffix widths (`"+1"..="+99"`) behind a 32-slot, 32 KiB ring keyed
//! by [`rune::text::metrics_stamp`], `hash_activity` (SipHash `DefaultHasher`), and exact track
//! shape. Callers bypass caching when `metrics_stamp` is `None` or changes mid-call, and read/store
//! outside [`rune::text::measure`] so no `RefCell` borrow is ever held across external calls.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::activity::label::Activity;

pub(super) type MetricsStamp = (u64, u64);

const FIT_CACHE_SLOTS: usize = 32;
const MAX_FIT_CACHE_BYTES: usize = 32 * 1024;
pub(super) const PLUS_CACHE_LEN: usize = 99;

/// Cached raw widths (excluding padding/gaps) for one [`crate::activity::label::Car`].
pub(super) struct MeasuredCar {
    pub(super) verb_w: Option<f32>,
    pub(super) chip_start: usize,
    pub(super) chip_len: usize,
    pub(super) clause_start: usize,
    pub(super) clause_len: usize,
}

/// Pre-measured widths for one [`Activity`] at a single [`rune::text::metrics_stamp`].
pub(super) struct MeasuredTrack {
    pub(super) exact: f32,
    pub(super) comma_w: f32,
    pub(super) dot_w: f32,
    pub(super) cars: Box<[MeasuredCar]>,
    pub(super) chip_ws: Box<[f32]>,
    pub(super) clause_ws: Box<[f32]>,
}

/// Aggregate item and byte counts paired with `hash_activity` to guard cache lookup parity.
#[derive(Clone, Copy)]
pub(super) struct TrackCounts {
    pub(super) chips: usize,
    pub(super) clauses: usize,
    pub(super) text_bytes: usize,
}

/// Which tabular-numeral overflow suffix font a `"+N"` width was measured with.
#[derive(Clone, Copy)]
pub(super) enum PlusKind {
    Chip,
    Tail,
}

struct PlusWidths {
    more_chip: [f32; PLUS_CACHE_LEN],
    tail_more: [f32; PLUS_CACHE_LEN],
}

impl PlusWidths {
    fn table(&self, kind: PlusKind) -> &[f32; PLUS_CACHE_LEN] {
        match kind {
            PlusKind::Chip => &self.more_chip,
            PlusKind::Tail => &self.tail_more,
        }
    }

    fn table_mut(&mut self, kind: PlusKind) -> &mut [f32; PLUS_CACHE_LEN] {
        match kind {
            PlusKind::Chip => &mut self.more_chip,
            PlusKind::Tail => &mut self.tail_more,
        }
    }
}

struct FitSlot {
    activity_hash: u64,
    text_bytes: usize,
    bytes: usize,
    track: Rc<MeasuredTrack>,
}

struct FitCache {
    stamp: Option<MetricsStamp>,
    separators: Option<(f32, f32)>,
    plus: Option<Box<PlusWidths>>,
    slots: [Option<FitSlot>; FIT_CACHE_SLOTS],
    next: usize,
    used_bytes: usize,
}

impl FitCache {
    const fn new() -> Self {
        Self {
            stamp: None,
            separators: None,
            plus: None,
            slots: [const { None }; FIT_CACHE_SLOTS],
            next: 0,
            used_bytes: 0,
        }
    }

    fn clear(&mut self) {
        self.stamp = None;
        self.separators = None;
        self.plus = None;
        self.slots = [const { None }; FIT_CACHE_SLOTS];
        self.next = 0;
        self.used_bytes = 0;
    }

    fn sync_stamp(&mut self, stamp: MetricsStamp) {
        if self.stamp != Some(stamp) {
            self.clear();
            self.stamp = Some(stamp);
        }
    }

    fn evict_for(&mut self, incoming: usize) -> bool {
        let plus_bytes = self
            .plus
            .as_ref()
            .map_or(0, |_| std::mem::size_of::<PlusWidths>());
        if plus_bytes.saturating_add(incoming) > MAX_FIT_CACHE_BYTES {
            return false;
        }
        let mut evicted = 0usize;
        while self.used_bytes.saturating_add(incoming) > MAX_FIT_CACHE_BYTES
            && evicted < FIT_CACHE_SLOTS
        {
            if let Some(old) = self.slots[self.next].take() {
                self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
            }
            self.next = (self.next + 1) % FIT_CACHE_SLOTS;
            evicted += 1;
        }
        self.used_bytes.saturating_add(incoming) <= MAX_FIT_CACHE_BYTES
    }

    fn insert_track(&mut self, incoming: FitSlot) {
        if let Some(dup) = self.slots.iter_mut().find(|slot| {
            slot.as_ref().is_some_and(|s| {
                s.activity_hash == incoming.activity_hash
                    && s.text_bytes == incoming.text_bytes
                    && tracks_same_shape(&s.track, &incoming.track)
            })
        }) && let Some(old) = dup.take()
        {
            self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
        }
        let bytes = incoming.bytes;
        if !self.evict_for(bytes) {
            return;
        }
        if let Some(empty) = self.slots.iter_mut().find(|slot| slot.is_none()) {
            *empty = Some(incoming);
            self.used_bytes = self.used_bytes.saturating_add(bytes);
            return;
        }
        if let Some(old) = self.slots[self.next].replace(incoming) {
            self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
        }
        self.used_bytes = self.used_bytes.saturating_add(bytes);
        self.next = (self.next + 1) % FIT_CACHE_SLOTS;
    }
}

thread_local! {
    static FIT_CACHE: RefCell<FitCache> = const { RefCell::new(FitCache::new()) };
    static REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn ensure_rest_hook() {
    REST_REGISTERED
        .try_with(|done| {
            if !done.replace(true) {
                rune::register_thread_rest_hook(rest_trim_fit_cache);
            }
        })
        .ok();
}

/// Owned heap bytes retained in the UI-thread activity-label width cache (reported in
/// `app.session_view.timeline_tls`).
pub(crate) fn fit_cache_bytes() -> usize {
    FIT_CACHE
        .try_with(|cell| cell.try_borrow().map_or(0, |c| c.used_bytes))
        .unwrap_or(0)
}

/// Releases all cached activity-label track, separator, and `"+N"` widths on rest or maintenance.
pub(crate) fn rest_trim_fit_cache() {
    FIT_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                cache.clear();
            }
        })
        .ok();
}

fn track_heap_bytes(track: &MeasuredTrack) -> usize {
    std::mem::size_of::<MeasuredTrack>()
        .saturating_add(2 * std::mem::size_of::<usize>())
        .saturating_add(
            track
                .cars
                .len()
                .saturating_mul(std::mem::size_of::<MeasuredCar>()),
        )
        .saturating_add(track.chip_ws.len().saturating_mul(std::mem::size_of::<f32>()))
        .saturating_add(
            track
                .clause_ws
                .len()
                .saturating_mul(std::mem::size_of::<f32>()),
        )
}

pub(super) fn activity_counts(a: &Activity) -> TrackCounts {
    let mut chips = 0usize;
    let mut clauses = 0usize;
    let mut text_bytes = 0usize;
    for car in &a.cars {
        chips = chips.saturating_add(car.chips.len());
        clauses = clauses.saturating_add(car.clauses.len());
        text_bytes = text_bytes.saturating_add(car.verb.len());
        for ns in &car.chips {
            text_bytes = text_bytes.saturating_add(ns.len());
        }
        for c in &car.clauses {
            text_bytes = text_bytes.saturating_add(c.text.len());
        }
    }
    TrackCounts {
        chips,
        clauses,
        text_bytes,
    }
}

fn matches_shape(track: &MeasuredTrack, a: &Activity, counts: TrackCounts) -> bool {
    track.cars.len() == a.cars.len()
        && track.chip_ws.len() == counts.chips
        && track.clause_ws.len() == counts.clauses
        && track.cars.iter().zip(a.cars.iter()).all(|(mc, car)| {
            mc.verb_w.is_none() == car.verb.is_empty()
                && mc.chip_len == car.chips.len()
                && mc.clause_len == car.clauses.len()
        })
}

fn tracks_same_shape(a: &MeasuredTrack, b: &MeasuredTrack) -> bool {
    a.cars.len() == b.cars.len()
        && a.chip_ws.len() == b.chip_ws.len()
        && a.clause_ws.len() == b.clause_ws.len()
        && a.cars.iter().zip(b.cars.iter()).all(|(x, y)| {
            x.verb_w.is_some() == y.verb_w.is_some()
                && x.chip_len == y.chip_len
                && x.clause_len == y.clause_len
        })
}

pub(super) fn lookup_track(
    stamp: MetricsStamp,
    a: &Activity,
    activity_hash: u64,
    counts: TrackCounts,
) -> Option<Rc<MeasuredTrack>> {
    FIT_CACHE
        .try_with(|cell| {
            let cache = cell.try_borrow().ok()?;
            if cache.stamp != Some(stamp) {
                return None;
            }
            cache.slots.iter().flatten().find_map(|slot| {
                (slot.activity_hash == activity_hash
                    && slot.text_bytes == counts.text_bytes
                    && matches_shape(&slot.track, a, counts))
                .then(|| Rc::clone(&slot.track))
            })
        })
        .ok()
        .flatten()
}

pub(super) fn store_track(
    stamp: MetricsStamp,
    activity_hash: u64,
    text_bytes: usize,
    track: Rc<MeasuredTrack>,
) {
    let bytes = track_heap_bytes(&track);
    if bytes > MAX_FIT_CACHE_BYTES {
        return;
    }
    ensure_rest_hook();
    FIT_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                cache.sync_stamp(stamp);
                cache.insert_track(FitSlot {
                    activity_hash,
                    text_bytes,
                    bytes,
                    track,
                });
            }
        })
        .ok();
}

pub(super) fn lookup_separators(stamp: MetricsStamp) -> Option<(f32, f32)> {
    FIT_CACHE
        .try_with(|cell| {
            let cache = cell.try_borrow().ok()?;
            if cache.stamp != Some(stamp) {
                return None;
            }
            cache.separators
        })
        .ok()
        .flatten()
}

pub(super) fn store_separators(stamp: MetricsStamp, seps: (f32, f32)) {
    ensure_rest_hook();
    FIT_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                cache.sync_stamp(stamp);
                cache.separators = Some(seps);
            }
        })
        .ok();
}

pub(super) fn lookup_plus(stamp: MetricsStamp, idx: usize, kind: PlusKind) -> Option<f32> {
    FIT_CACHE
        .try_with(|cell| {
            let cache = cell.try_borrow().ok()?;
            if cache.stamp != Some(stamp) {
                return None;
            }
            cache
                .plus
                .as_deref()?
                .table(kind)
                .get(idx)
                .copied()
                .filter(|w| !w.is_nan())
        })
        .ok()
        .flatten()
}

pub(super) fn store_plus(stamp: MetricsStamp, idx: usize, kind: PlusKind, width: f32) {
    ensure_rest_hook();
    FIT_CACHE
        .try_with(|cell| {
            let Ok(mut cache) = cell.try_borrow_mut() else {
                return;
            };
            cache.sync_stamp(stamp);
            if cache.plus.is_none() {
                let bytes = std::mem::size_of::<PlusWidths>();
                if !cache.evict_for(bytes) {
                    return;
                }
                cache.plus = Some(Box::new(PlusWidths {
                    more_chip: [f32::NAN; PLUS_CACHE_LEN],
                    tail_more: [f32::NAN; PLUS_CACHE_LEN],
                }));
                cache.used_bytes = cache.used_bytes.saturating_add(bytes);
            }
            if let Some(plus) = cache.plus.as_deref_mut()
                && let Some(slot) = plus.table_mut(kind).get_mut(idx)
            {
                *slot = width;
            }
        })
        .ok();
}
