//! Bounded reusable BGRA plane-buffer pool and coherent per-tab SHM staging for
//! `NativeSurface` software fallback frames (`pixels_mode == false`).
//!
//! `NativeSurface` takes owned `Vec<u8>` plane buffers and returns them via
//! [`PlaneRecycler`] once the last `Arc<Frame>` drops (after replacement, clear, or surface
//! drop, outside the mailbox lock). Keeping a private canonical `baseline` plus a bounded pool
//! of recycled `Vec<u8>` buffers tagged with the SHM sequence number they last held lets us:
//! - move published buffers into `NativeSurface` with zero per-frame allocation or full-frame
//!   `Arc::unwrap_or_clone` churn across `desktop.browser` and `desktop.ui`,
//! - sync recycled buffers on partial-delta frames by copying only the dirty sub-rectangles
//!   recorded since their last sequence number (falling back to a full copy when fresh or stale),
//! - drop idle buffers outside the pool mutex on resize, reset, tab hide/close, or disconnect,
//!   and immediately discard late recycled frames after drop via a `Weak` pool reference.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use rune::native_surface::PlaneRecycler;

use super::{
    CPU_SHM_MAX_DIRTY_RECTS, CPU_SHM_MAX_SLOT_BYTES, HostShmSlot, copy_bgra_rects,
    copy_bgra_subrects,
};

/// Maximum idle recycled BGRA buffers retained per pool (matches Rune's 3-slot byte-ring depth
/// for zero-alloc steady-state pooling on active tabs: 1 staging + 1 in the `NativeSurface`
/// mailbox + 1 retained by the UI importer/submission; resting and inactive pools are reclaimed
/// by `SharedCpuSlots::try_release_tab` and `SharedCpuSlots::trim_idle_pools`).
const MAX_POOLED_BUFFERS: usize = 3;
/// Maximum total heap capacity (bytes) retained across idle buffers in one pool (64 MiB).
const MAX_POOLED_BYTES: usize = CPU_SHM_MAX_SLOT_BYTES;
/// Maximum ratio between a recycled buffer's capacity and the current frame byte length before
/// the buffer is dropped instead of retained.
const MAX_OVERSIZE_FACTOR: usize = 2;
/// Maximum recent partial-delta rect batches retained for incremental resync of recycled buffers.
const MAX_DELTA_HISTORY: usize = 8;
/// Cap on tracked in-flight `(ptr_addr, seq)` entries so an unrecycled buffer cannot grow the map.
const MAX_IN_FLIGHT: usize = 8;

struct PooledBgra {
    buf: Vec<u8>,
    seq: u64,
}

#[derive(Default)]
struct BgraPoolInner {
    generation: u64,
    frame_bytes: usize,
    closed: bool,
    idle: Vec<PooledBgra>,
    pooled_bytes: usize,
    in_flight: Vec<(usize, u64)>,
    recycler: Option<Arc<dyn PlaneRecycler>>,
}

impl BgraPoolInner {
    fn reset(&mut self, frame_bytes: usize) -> Vec<PooledBgra> {
        self.generation = self.generation.wrapping_add(1);
        self.frame_bytes = frame_bytes;
        self.pooled_bytes = 0;
        self.in_flight = Vec::new();
        self.recycler = None;
        std::mem::take(&mut self.idle)
    }

    fn record_in_flight(&mut self, addr: usize, seq: u64) {
        if seq == 0 {
            return;
        }
        if let Some(entry) = self.in_flight.iter_mut().find(|entry| entry.0 == addr) {
            entry.1 = seq;
            return;
        }
        if self.in_flight.len() >= MAX_IN_FLIGHT {
            self.in_flight.remove(0);
        }
        self.in_flight.push((addr, seq));
    }

    fn take_in_flight_seq(&mut self, addr: usize) -> u64 {
        self.in_flight
            .iter()
            .position(|&(entry_addr, _)| entry_addr == addr)
            .map_or(0, |idx| self.in_flight.swap_remove(idx).1)
    }
}

struct WeakBgraRecycler {
    pool: Weak<Mutex<BgraPoolInner>>,
    generation: u64,
}

impl PlaneRecycler for WeakBgraRecycler {
    fn recycle(&self, [plane0, plane1]: [Vec<u8>; 2]) {
        drop(plane1);
        let Some(pool) = self.pool.upgrade() else {
            return;
        };
        let evicted = {
            let mut inner = pool.lock().unwrap_or_else(PoisonError::into_inner);
            let cap = plane0.capacity();
            let mut out: [Option<Vec<u8>>; MAX_POOLED_BUFFERS] = Default::default();
            if inner.closed || inner.generation != self.generation || cap == 0 {
                out[0] = Some(plane0);
            } else {
                let seq = inner.take_in_flight_seq(plane0.as_ptr().addr());
                let max_cap = inner.frame_bytes.saturating_mul(MAX_OVERSIZE_FACTOR);
                if plane0.len() != inner.frame_bytes || cap > max_cap || cap > MAX_POOLED_BYTES {
                    out[0] = Some(plane0);
                } else {
                    let mut out_len = 0usize;
                    let mut reject = false;
                    while inner.idle.len() >= MAX_POOLED_BUFFERS
                        || inner.pooled_bytes.saturating_add(cap) > MAX_POOLED_BYTES
                    {
                        let Some((oldest_idx, oldest_seq)) = inner
                            .idle
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, entry)| entry.seq)
                            .map(|(idx, entry)| (idx, entry.seq))
                        else {
                            break;
                        };
                        if out_len == 0 && oldest_seq >= seq {
                            reject = true;
                            break;
                        }
                        let oldest = inner.idle.swap_remove(oldest_idx);
                        inner.pooled_bytes =
                            inner.pooled_bytes.saturating_sub(oldest.buf.capacity());
                        if let Some(slot) = out.get_mut(out_len) {
                            *slot = Some(oldest.buf);
                            out_len += 1;
                        }
                    }
                    if reject {
                        out[0] = Some(plane0);
                    } else {
                        // Keep `len` and bytes intact so the next acquire can sync only dirty
                        // sub-rectangles since `seq` without redundant zero-filling.
                        inner.pooled_bytes = inner.pooled_bytes.saturating_add(cap);
                        inner.idle.push(PooledBgra { buf: plane0, seq });
                    }
                }
            }
            out
        };
        drop(evicted);
    }
}

/// Bounded cross-thread `Vec<u8>` pool backed by [`PlaneRecycler`].
#[derive(Default)]
pub(super) struct BgraPool {
    inner: Arc<Mutex<BgraPoolInner>>,
    active: AtomicBool,
    closed: bool,
}

impl BgraPool {
    /// Pops the freshest idle buffer of exact length `frame_bytes` (or allocates a new one outside
    /// the lock), returning `(buf, last_seq, recycler)` and recording `next_seq` in flight when
    /// non-zero.
    pub(super) fn acquire(
        &self,
        frame_bytes: usize,
        next_seq: u64,
    ) -> (Vec<u8>, u64, Arc<dyn PlaneRecycler>) {
        let (generation, drained, popped, recycler) = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let drained = if inner.frame_bytes != frame_bytes {
                inner.reset(frame_bytes)
            } else {
                Vec::new()
            };
            self.active.store(frame_bytes > 0, Ordering::Release);
            let generation = inner.generation;
            let recycler = match &inner.recycler {
                Some(existing) => Arc::clone(existing),
                None => {
                    let created: Arc<dyn PlaneRecycler> = Arc::new(WeakBgraRecycler {
                        pool: Arc::downgrade(&self.inner),
                        generation,
                    });
                    inner.recycler = Some(Arc::clone(&created));
                    created
                }
            };
            let best_idx = inner
                .idle
                .iter()
                .enumerate()
                .max_by_key(|(_, entry)| entry.seq)
                .map(|(idx, _)| idx);
            let popped = best_idx.map(|idx| inner.idle.swap_remove(idx));
            if let Some(ref entry) = popped {
                inner.pooled_bytes = inner.pooled_bytes.saturating_sub(entry.buf.capacity());
                inner.record_in_flight(entry.buf.as_ptr().addr(), next_seq);
            }
            (generation, drained, popped, recycler)
        };
        drop(drained);
        if let Some(entry) = popped {
            return (entry.buf, entry.seq, recycler);
        }
        let buf = vec![0u8; frame_bytes];
        if next_seq != 0 {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.generation == generation && !inner.closed {
                inner.record_in_flight(buf.as_ptr().addr(), next_seq);
            }
        }
        (buf, 0, recycler)
    }

    pub(super) fn clear(&self) {
        let drained = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            self.active.store(false, Ordering::Release);
            inner.reset(0)
        };
        drop(drained);
    }

    pub(super) fn clear_if_active(&self) {
        if self.active.load(Ordering::Acquire) {
            self.clear();
        }
    }

    /// Non-blocking [`Self::clear_if_active`] that appends evicted pixel buffers into `out` so the
    /// caller can drop them after releasing both `self.inner` and any outer mutex guard.
    pub(super) fn try_drain_idle(&self, out: &mut Vec<Vec<u8>>) {
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        let drained = {
            let Ok(mut inner) = self.inner.try_lock() else {
                return;
            };
            self.active.store(false, Ordering::Release);
            inner.reset(0)
        };
        out.extend(drained.into_iter().map(|entry| entry.buf));
    }

    /// Non-blocking pre-close for opportunistic tab eviction: marks `inner.closed`, clears idle
    /// buffers, and records `self.closed` so [`Drop`] never acquires `self.inner.lock()`. Returns
    /// `None` without mutating state when `self.inner` is contended (or poisoned).
    pub(super) fn try_close(&mut self) -> Option<Vec<Vec<u8>>> {
        let drained = {
            let Ok(mut inner) = self.inner.try_lock() else {
                return None;
            };
            inner.closed = true;
            self.active.store(false, Ordering::Release);
            inner.reset(0)
        };
        self.closed = true;
        Some(drained.into_iter().map(|entry| entry.buf).collect())
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        if !self.active.load(Ordering::Relaxed) {
            return 0;
        }
        let Ok(inner) = self.inner.try_lock() else {
            return 0;
        };
        inner
            .pooled_bytes
            .saturating_add(
                inner
                    .idle
                    .capacity()
                    .saturating_mul(size_of::<PooledBgra>()),
            )
            .saturating_add(
                inner
                    .in_flight
                    .capacity()
                    .saturating_mul(size_of::<(usize, u64)>()),
            )
    }
}

impl Drop for BgraPool {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        let drained = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            inner.closed = true;
            self.active.store(false, Ordering::Release);
            inner.reset(0)
        };
        drop(drained);
    }
}

pub(super) struct DeltaEntry {
    prev_seq: u64,
    seq: u64,
    rects: Vec<[u32; 4]>,
}

/// Coherent per-tab BGRA staging state paired with a bounded recycled publish pool for
/// `NativeSurface` software fallback (`pixels_mode == false`) and oversized pure-CPU downscales.
#[derive(Default)]
pub(super) struct DoubleBgra {
    baseline: Vec<u8>,
    baseline_seq: u64,
    history: VecDeque<DeltaEntry>,
    pool: BgraPool,
}

impl DoubleBgra {
    pub(super) fn reset(&mut self) {
        self.baseline = Vec::new();
        self.baseline_seq = 0;
        self.history.clear();
        self.pool.clear();
    }

    /// Drains idle recycled BGRA buffers and any retained delta-history ring into caller-owned
    /// vectors for off-lock deallocation while keeping `baseline` intact for the next frame.
    pub(super) fn try_trim_idle(
        &mut self,
        bufs: &mut Vec<Vec<u8>>,
        histories: &mut Vec<VecDeque<DeltaEntry>>,
    ) {
        self.pool.try_drain_idle(bufs);
        if self.history.capacity() > 0 {
            histories.push(std::mem::take(&mut self.history));
        }
    }

    /// Non-blocking pre-close of `self.pool` so dropping this `DoubleBgra` cannot block on
    /// `BgraPool::drop`. Returns `None` without mutating state when the pool is contended.
    pub(super) fn try_close_pool(&mut self) -> Option<Vec<Vec<u8>>> {
        self.pool.try_close()
    }

    #[allow(clippy::too_many_arguments)]
    fn update_baseline(
        &mut self,
        slot: &HostShmSlot,
        width: u32,
        height: u32,
        stride: u32,
        frame_bytes: usize,
        seq: u64,
        full: bool,
        rects: &[[u32; 4]],
    ) -> bool {
        if self.baseline.len() != frame_bytes {
            self.reset();
        }
        if full {
            if self.baseline.is_empty() {
                self.baseline = vec![0u8; frame_bytes];
            }
            if !copy_bgra_rects(&mut self.baseline, slot, width, height, stride, rects) {
                self.reset();
                return false;
            }
            self.baseline_seq = seq;
            self.history.clear();
            return true;
        }
        if self.baseline_seq == 0 || seq <= self.baseline_seq {
            return false;
        }
        if !copy_bgra_rects(&mut self.baseline, slot, width, height, stride, rects) {
            self.reset();
            return false;
        }
        if self.history.len() >= MAX_DELTA_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(DeltaEntry {
            prev_seq: self.baseline_seq,
            seq,
            rects: rects.to_vec(),
        });
        self.baseline_seq = seq;
        true
    }

    /// Applies a full or partial SHM BGRA frame into the private baseline and returns a borrowed
    /// slice (used for oversized pure-CPU downscaling without keeping recycled publish buffers).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn stage_baseline(
        &mut self,
        slot: &HostShmSlot,
        width: u32,
        height: u32,
        stride: u32,
        frame_bytes: usize,
        seq: u64,
        full: bool,
        rects: &[[u32; 4]],
    ) -> Option<&[u8]> {
        self.pool.clear_if_active();
        if !self.update_baseline(slot, width, height, stride, frame_bytes, seq, full, rects) {
            return None;
        }
        Some(self.baseline.as_slice())
    }

    /// Applies a full or partial SHM BGRA frame and produces an owned, full-frame coherent
    /// `Vec<u8>` plus its [`PlaneRecycler`] without cloning or allocating on steady-state frames.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn stage_frame(
        &mut self,
        slot: &HostShmSlot,
        width: u32,
        height: u32,
        stride: u32,
        frame_bytes: usize,
        seq: u64,
        full: bool,
        rects: &[[u32; 4]],
    ) -> Option<(Vec<u8>, Arc<dyn PlaneRecycler>)> {
        if !self.update_baseline(slot, width, height, stride, frame_bytes, seq, full, rects) {
            return None;
        }
        let (mut out, out_seq, recycler) = self.pool.acquire(frame_bytes, seq);
        if full || !self.sync_dirty_since(&mut out, out_seq, width, height) {
            out.copy_from_slice(&self.baseline);
        }
        Some((out, recycler))
    }

    fn sync_dirty_since(&self, dst: &mut [u8], from_seq: u64, width: u32, height: u32) -> bool {
        if from_seq == 0 || from_seq >= self.baseline_seq {
            return false;
        }
        let Some(start) = self
            .history
            .iter()
            .position(|entry| entry.prev_seq == from_seq)
        else {
            return false;
        };
        let mut expected = from_seq;
        let mut rect_count = 0usize;
        for entry in self.history.iter().skip(start) {
            if entry.prev_seq != expected {
                return false;
            }
            rect_count = rect_count.saturating_add(entry.rects.len());
            if rect_count > CPU_SHM_MAX_DIRTY_RECTS {
                return false;
            }
            expected = entry.seq;
        }
        if expected != self.baseline_seq {
            return false;
        }
        for entry in self.history.iter().skip(start) {
            if !copy_bgra_subrects(dst, &self.baseline, width, height, &entry.rects) {
                return false;
            }
        }
        true
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        let baseline = self.baseline.capacity();
        let history = self
            .history
            .capacity()
            .saturating_mul(size_of::<DeltaEntry>())
            .saturating_add(self.history.iter().fold(0usize, |acc, entry| {
                acc.saturating_add(entry.rects.capacity().saturating_mul(size_of::<[u32; 4]>()))
            }));
        baseline
            .saturating_add(history)
            .saturating_add(self.pool.estimated_bytes())
    }
}
