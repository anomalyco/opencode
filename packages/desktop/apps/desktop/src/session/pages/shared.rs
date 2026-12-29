//! Mutex-guarded reader queue paired with lock-free atomic mirrors refreshed inside the critical
//! section on every mutating lock drop so quiet 165 Hz frames read `epoch`, `stalled`, and
//! `in_flight` with zero `Mutex::lock` overhead. Read locks return a read-only `QueueReadGuard`
//! (no `DerefMut`) so mutations are statically forced through `QueueWriteGuard` and can never
//! bypass mirror sync.

#![forbid(unsafe_code)]

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{LaneHealth, QueueState};

/// Linear (non-`Clone`) RAII token accounting for one queued, worker-active, or channel-buffered
/// page read from before enqueue until the UI thread finishes adopting or discarding the result.
pub(super) struct PageFlight(Arc<AtomicUsize>);

impl Drop for PageFlight {
    #[inline]
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) struct SharedQueue {
    state: Mutex<QueueState>,
    epoch: AtomicU64,
    stalled: AtomicBool,
    in_flight: Arc<AtomicUsize>,
    #[cfg(not(target_arch = "wasm32"))]
    flight_sig: AtomicU64,
}

/// Read-only mutex guard for `QueueState` (intentionally omits `DerefMut`).
pub(super) struct QueueReadGuard<'a>(MutexGuard<'a, QueueState>);

impl Deref for QueueReadGuard<'_> {
    type Target = QueueState;
    #[inline]
    fn deref(&self) -> &QueueState { &self.0 }
}

/// Mutating mutex guard for `QueueState` that refreshes atomic mirrors before releasing the lock.
pub(super) struct QueueWriteGuard<'a> {
    shared: &'a SharedQueue,
    guard: MutexGuard<'a, QueueState>,
}

impl Deref for QueueWriteGuard<'_> {
    type Target = QueueState;
    #[inline]
    fn deref(&self) -> &QueueState { &self.guard }
}

impl DerefMut for QueueWriteGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut QueueState { &mut self.guard }
}

impl Drop for QueueWriteGuard<'_> {
    #[inline]
    fn drop(&mut self) { self.shared.sync_mirrors(&self.guard); }
}

impl SharedQueue {
    pub(super) fn new(state: QueueState) -> Arc<Self> {
        let (epoch, stalled) = match &state {
            QueueState::Running(q) => (q.epoch, matches!(q.health, LaneHealth::Stalled { .. })),
            QueueState::Stopped => (0, false),
        };
        #[cfg(not(target_arch = "wasm32"))]
        let flight_sig = compute_flight_sig(&state);
        Arc::new(Self {
            state: Mutex::new(state),
            epoch: AtomicU64::new(epoch),
            stalled: AtomicBool::new(stalled),
            in_flight: Arc::new(AtomicUsize::new(0)),
            #[cfg(not(target_arch = "wasm32"))]
            flight_sig: AtomicU64::new(flight_sig),
        })
    }

    #[inline]
    pub(super) fn begin_flight(&self) -> PageFlight {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        PageFlight(Arc::clone(&self.in_flight))
    }

    #[inline]
    pub(super) fn has_in_flight_pages(&self) -> bool {
        self.in_flight.load(Ordering::Acquire) > 0
    }

    #[inline]
    pub(super) fn lock(&self) -> QueueReadGuard<'_> {
        QueueReadGuard(self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }

    #[inline]
    pub(super) fn lock_mut(&self) -> QueueWriteGuard<'_> {
        QueueWriteGuard {
            shared: self,
            guard: self.state.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }

    #[inline]
    #[cfg(feature = "perf-monitor")]
    pub(super) fn try_lock(&self) -> Option<QueueReadGuard<'_>> {
        self.state.try_lock().ok().map(QueueReadGuard)
    }

    fn sync_mirrors(&self, state: &QueueState) {
        let (epoch, stalled) = match state {
            QueueState::Running(q) => (q.epoch, matches!(q.health, LaneHealth::Stalled { .. })),
            QueueState::Stopped => (0, false),
        };
        if self.epoch.load(Ordering::Relaxed) != epoch {
            self.epoch.store(epoch, Ordering::Release);
        }
        if self.stalled.load(Ordering::Relaxed) != stalled {
            self.stalled.store(stalled, Ordering::Release);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let flight_sig = compute_flight_sig(state);
            if self.flight_sig.load(Ordering::Relaxed) != flight_sig {
                self.flight_sig.store(flight_sig, Ordering::Release);
            }
        }
    }

    #[inline] pub(super) fn epoch(&self) -> u64 { self.epoch.load(Ordering::Acquire) }
    #[inline] pub(super) fn is_stalled(&self) -> bool { self.stalled.load(Ordering::Acquire) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(super) fn flight_sig(&self) -> u64 { self.flight_sig.load(Ordering::Acquire) }
}

#[cfg(not(target_arch = "wasm32"))]
fn compute_flight_sig(state: &QueueState) -> u64 {
    use std::hash::{Hash, Hasher};
    let QueueState::Running(q) = state else { return 0 };
    if q.jobs.is_empty() && q.active.is_empty() && q.ready.deliveries.is_empty() {
        return 0;
    }
    let mut sum = 0u64;
    let mut count = 0u64;
    let mut mix = |id: &str| {
        let mut h = rustc_hash::FxHasher::default();
        id.hash(&mut h);
        sum = sum.wrapping_add(h.finish().wrapping_add(0x9e37_79b9_7f4a_7c15));
        count = count.wrapping_add(1);
    };
    for j in &q.jobs { mix(&j.key.id); }
    for (_, k, _, _) in &q.active { mix(&k.id); }
    for d in q.ready.deliveries.values() { mix(&d.entry.page.key.id); }
    (sum.wrapping_mul(0xff51_afd7_ed55_8ccd) ^ count.rotate_left(17)) | 1
}

#[cfg(not(target_arch = "wasm32"))]
impl super::State {
    /// Lock-free digest of queued, active, and awaiting-delivery page reads (`0` when empty).
    #[inline]
    pub(crate) fn in_flight_sig(&self) -> u64 {
        self.pool.as_ref().map_or(0, |p| p.shared.flight_sig())
    }

    /// Visits every session ID currently queued, fetching, or awaiting delivery in the page pool.
    pub(crate) fn visit_in_flight_ids(&self, mut visit: impl FnMut(&str)) {
        let Some(pool) = &self.pool else { return };
        if pool.shared.flight_sig() == 0 {
            return;
        }
        pool.with_queue((), |q| {
            for j in &q.jobs { visit(&j.key.id); }
            for (_, k, _, _) in &q.active { visit(&k.id); }
            for d in q.ready.deliveries.values() { visit(&d.entry.page.key.id); }
        });
    }
}
