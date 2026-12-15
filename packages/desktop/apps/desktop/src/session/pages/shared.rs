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
        Arc::new(Self {
            state: Mutex::new(state),
            epoch: AtomicU64::new(epoch),
            stalled: AtomicBool::new(stalled),
            in_flight: Arc::new(AtomicUsize::new(0)),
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
    }

    #[inline] pub(super) fn epoch(&self) -> u64 { self.epoch.load(Ordering::Acquire) }
    #[inline] pub(super) fn is_stalled(&self) -> bool { self.stalled.load(Ordering::Acquire) }
}
