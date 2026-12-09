//! Shared process-wide memory sampler and history built directly on `rune_perf_monitor`.
//!
//! One [`ProcessSampler`] + [`ProcessHistory`] serves every window in the process:
//! - Staggered windows share a single 1 Hz request cadence (no double OS polling).
//! - Each completed [`MemorySample`] acquisition timestamp is ingested exactly once.
//! - Rest reclaim is bracketed asynchronously through an explicit [`RestReclaimState`] machine;
//!   `procwatch::usage()` is never called synchronously on the UI thread inside `rest_all`.
//! - Dropping the last active [`ProcessLease`] resets [`ProcessHistory`] so reopening the monitor
//!   hours later never fits an OLS slope across an idle gap.
//! - On `wasm32`, no OS worker is started and snapshots report `status = "unsupported"`.

use std::sync::OnceLock;

use rune::time::Instant;
use rune_perf_monitor::ProcessHistory;

use super::snapshot::{PerfMemoryPoint, PerfProcess, ProcessStatus};

/// Common monotonic launch origin shared across frame `atMs` and memory `atMs`.
pub fn launch_origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(rune::time::now)
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use rune::time::Instant;
    use rune_perf_monitor::{MemorySample, ProcessHistory, ProcessSampler, SamplingLease};

    use super::launch_origin;
    use crate::shell::perf::snapshot::{PerfMemoryPoint, PerfProcess, ProcessStatus};

    /// Minimum interval between process-wide OS memory read requests across all open windows.
    const REQUEST_CADENCE: Duration = Duration::from_secs(1);

    /// Maximum age of a pre-rest sample still eligible to pair with a post-rest reading.
    /// Generous `30 s` window avoids racing Rune's `REST_AFTER = 10 s` threshold.
    const MAX_REST_BEFORE_AGE: Duration = Duration::from_secs(30);

    /// Explicit state machine for pairing a pre-rest resident reading with an asynchronous
    /// post-rest reading from the `rune-perf-memory` worker thread.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum RestReclaimState {
        #[default]
        Idle,
        AwaitingAfter {
            before_rss: u64,
            rest_at: Instant,
        },
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct AllocatorStats {
        committed_bytes: Option<u64>,
        reserved_bytes: Option<u64>,
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    mod mimalloc_stats {
        use super::AllocatorStats;

        #[repr(C)]
        #[derive(Clone, Copy)]
        struct MiStatCount {
            total: i64,
            peak: i64,
            current: i64,
        }

        #[repr(C)]
        #[derive(Clone, Copy)]
        struct MiStatCounter {
            total: i64,
        }

        const ZERO_COUNT: MiStatCount = MiStatCount { total: 0, peak: 0, current: 0 };
        const ZERO_COUNTER: MiStatCounter = MiStatCounter { total: 0 };
        const MI_STAT_VERSION: usize = 5;

        /// Exact mirror of `mi_stats_t` in
        /// `vendor/libmimalloc-sys/c_src/mimalloc/v3/include/mimalloc-stats.h`
        /// (`MI_STAT_VERSION = 5`, `MI_BIN_HUGE = 73`, `MI_CBIN_COUNT = 6`).
        ///
        /// `mi_stats_get` validates `size == sizeof(mi_stats_t)` and `version == MI_STAT_VERSION`
        /// before copying (`v3/src/stats.c:588`), returning `false` on any ABI mismatch without writing.
        #[repr(C, align(8))]
        #[allow(dead_code)]
        struct MiStats {
            size: usize,
            version: usize,
            // `MI_STAT_FIELDS()` (`mimalloc-stats.h:41-82`).
            pages: MiStatCount,
            reserved: MiStatCount,
            committed: MiStatCount,
            reset: MiStatCounter,
            purged: MiStatCounter,
            page_committed: MiStatCount,
            pages_abandoned: MiStatCount,
            threads: MiStatCount,
            malloc_normal: MiStatCount,
            malloc_huge: MiStatCount,
            malloc_requested: MiStatCount,
            mmap_calls: MiStatCounter,
            commit_calls: MiStatCounter,
            reset_calls: MiStatCounter,
            purge_calls: MiStatCounter,
            arena_count: MiStatCounter,
            malloc_normal_count: MiStatCounter,
            malloc_huge_count: MiStatCounter,
            malloc_guarded_count: MiStatCounter,
            arena_rollback_count: MiStatCounter,
            arena_purges: MiStatCounter,
            pages_extended: MiStatCounter,
            pages_retire: MiStatCounter,
            page_searches: MiStatCounter,
            page_searches_count: MiStatCounter,
            segments: MiStatCount,
            segments_abandoned: MiStatCount,
            segments_cache: MiStatCount,
            _segments_reserved: MiStatCount,
            heaps: MiStatCount,
            theaps: MiStatCount,
            pages_reclaim_on_alloc: MiStatCounter,
            pages_reclaim_on_free: MiStatCounter,
            pages_reabandon_full: MiStatCounter,
            pages_unabandon_busy_wait: MiStatCounter,
            heaps_delete_wait: MiStatCounter,
            _stat_reserved: [MiStatCount; 4],
            _stat_counter_reserved: [MiStatCounter; 4],
            malloc_bins: [MiStatCount; 74],
            page_bins: [MiStatCount; 74],
            chunk_bins: [MiStatCount; 6],
        }

        const _: () = assert!(std::mem::align_of::<MiStats>() >= 8);
        const _: () = assert!(
            std::mem::size_of::<MiStats>() == 2 * std::mem::size_of::<usize>() + 173 * 24 + 25 * 8
        );
        const _: () =
            assert!(std::mem::offset_of!(MiStats, reserved) == 2 * std::mem::size_of::<usize>() + 24);
        const _: () =
            assert!(std::mem::offset_of!(MiStats, committed) == 2 * std::mem::size_of::<usize>() + 48);

        impl MiStats {
            fn new_header() -> Self {
                Self {
                    size: std::mem::size_of::<Self>(),
                    version: MI_STAT_VERSION,
                    pages: ZERO_COUNT,
                    reserved: ZERO_COUNT,
                    committed: ZERO_COUNT,
                    reset: ZERO_COUNTER,
                    purged: ZERO_COUNTER,
                    page_committed: ZERO_COUNT,
                    pages_abandoned: ZERO_COUNT,
                    threads: ZERO_COUNT,
                    malloc_normal: ZERO_COUNT,
                    malloc_huge: ZERO_COUNT,
                    malloc_requested: ZERO_COUNT,
                    mmap_calls: ZERO_COUNTER,
                    commit_calls: ZERO_COUNTER,
                    reset_calls: ZERO_COUNTER,
                    purge_calls: ZERO_COUNTER,
                    arena_count: ZERO_COUNTER,
                    malloc_normal_count: ZERO_COUNTER,
                    malloc_huge_count: ZERO_COUNTER,
                    malloc_guarded_count: ZERO_COUNTER,
                    arena_rollback_count: ZERO_COUNTER,
                    arena_purges: ZERO_COUNTER,
                    pages_extended: ZERO_COUNTER,
                    pages_retire: ZERO_COUNTER,
                    page_searches: ZERO_COUNTER,
                    page_searches_count: ZERO_COUNTER,
                    segments: ZERO_COUNT,
                    segments_abandoned: ZERO_COUNT,
                    segments_cache: ZERO_COUNT,
                    _segments_reserved: ZERO_COUNT,
                    heaps: ZERO_COUNT,
                    theaps: ZERO_COUNT,
                    pages_reclaim_on_alloc: ZERO_COUNTER,
                    pages_reclaim_on_free: ZERO_COUNTER,
                    pages_reabandon_full: ZERO_COUNTER,
                    pages_unabandon_busy_wait: ZERO_COUNTER,
                    heaps_delete_wait: ZERO_COUNTER,
                    _stat_reserved: [ZERO_COUNT; 4],
                    _stat_counter_reserved: [ZERO_COUNTER; 4],
                    malloc_bins: [ZERO_COUNT; 74],
                    page_bins: [ZERO_COUNT; 74],
                    chunk_bins: [ZERO_COUNT; 6],
                }
            }
        }

        /// Samples live `mimalloc` arena stats once per 1 Hz OS sample via `mi_stats_get`.
        ///
        /// `mi_stats_get` (`v3/src/stats.c:611-622`) copies `subproc->stats`, acquires mimalloc's
        /// `subproc->heaps_lock`, and merges the calling thread's heap stats (`v3/src/stats.c:445-449`),
        /// so callers invoke it outside `SharedProcess::inner`. On Unix release builds
        /// (`!MI_DEBUG && MI_SECURE<=2`), `_mi_prim_decommit` sets `*needs_recommit = false`
        /// (`v3/src/prim/unix/prim.c:514-515`), so `committed.current` is not decremented on
        /// `madvise` purges (`v3/src/os.c:590`) and `committed_bytes` stays `None`.
        #[allow(unsafe_code)]
        pub(super) fn sample() -> Option<AllocatorStats> {
            unsafe extern "C" {
                fn mi_version() -> std::ffi::c_int;
                fn mi_stats_get(stats: *mut MiStats) -> bool;
            }
            // Guard on mimalloc 3.3.x (`MI_MALLOC_VERSION = 30302`, matching `apps/desktop/src/lib.rs`).
            // SAFETY: `mi_version` is a pure read of the compile-time constant in linked mimalloc.
            if unsafe { mi_version() } / 100 != 303 {
                return None;
            }
            let mut stats = MiStats::new_header();
            // SAFETY: `stats` carries exact `size = size_of::<MiStats>()` and `version = 5`;
            // `mi_stats_copy` (`v3/src/stats.c:588`) validates both before copying into `stats`.
            if !unsafe { mi_stats_get(&raw mut stats) } {
                return None;
            }
            // Relaxed-atomic cross-thread commit/decommit skew can momentarily read negative; map to
            // `None` rather than clamping to a misleading `0`.
            u64::try_from(stats.reserved.current).ok().map(|reserved| AllocatorStats {
                committed_bytes: None,
                reserved_bytes: Some(reserved),
            })
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    fn sample_mimalloc_stats() -> Option<AllocatorStats> {
        mimalloc_stats::sample()
    }

    /// Windows (`SegmentHeap`) and macOS (`libmalloc` / `xzone_malloc`) use `std::alloc::System`
    /// rather than `mimalloc`, so arena stats are omitted (`plugins/perf/view.js` renders the
    /// 2-segment `Heap live | Non-heap private` hairline automatically when
    /// `allocatorCommittedBytes` is `None`).
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn sample_mimalloc_stats() -> Option<AllocatorStats> {
        None
    }

    #[derive(Default)]
    struct SharedInner {
        history: ProcessHistory,
        revision: u64,
        active_leases: usize,
        last_requested_at: Option<Instant>,
        last_ingested_at: Option<Instant>,
        rest_reclaim: RestReclaimState,
        latest_allocator: Option<(Instant, AllocatorStats)>,
    }

    struct SharedProcess {
        sampler: ProcessSampler,
        inner: Mutex<SharedInner>,
    }

    fn shared() -> &'static SharedProcess {
        static INSTANCE: OnceLock<SharedProcess> = OnceLock::new();
        INSTANCE.get_or_init(|| SharedProcess {
            sampler: ProcessSampler::default(),
            inner: Mutex::new(SharedInner::default()),
        })
    }

    /// Reference-counted sampling lease that resets `ProcessHistory` when the last visible,
    /// live monitor drops it.
    pub struct ProcessLease {
        inner: SamplingLease,
    }

    impl Drop for ProcessLease {
        fn drop(&mut self) {
            let mut st = shared().inner.lock().unwrap_or_else(|e| e.into_inner());
            st.active_leases = st.active_leases.saturating_sub(1);
            if st.active_leases == 0 {
                st.history.clear();
                st.history.release_export_history();
                st.rest_reclaim = RestReclaimState::Idle;
                st.last_requested_at = None;
                st.last_ingested_at = None;
                st.latest_allocator = None;
                st.revision = st.revision.wrapping_add(1);
            }
        }
    }

    fn at_ms(at: Instant) -> f64 {
        at.saturating_duration_since(launch_origin()).as_secs_f64() * 1000.0
    }

    pub fn subscribe() -> ProcessLease {
        let sp = shared();
        let inner = sp.sampler.subscribe();
        let mut st = sp.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.active_leases = st.active_leases.saturating_add(1);
        st.history.set_export_recording(true);
        ProcessLease { inner }
    }

    /// Locks `sp.inner`, ingesting any unrecorded `MemorySample` while calling
    /// `sample_mimalloc_stats()` outside the mutex so `sp.inner` is never held across mimalloc's
    /// `subproc->heaps_lock`.
    fn lock_and_ingest(sp: &SharedProcess) -> std::sync::MutexGuard<'_, SharedInner> {
        let Some(sample) = sp.sampler.latest() else {
            return sp.inner.lock().unwrap_or_else(|e| e.into_inner());
        };
        let st = sp.inner.lock().unwrap_or_else(|e| e.into_inner());
        if st.last_ingested_at.is_some_and(|prev| sample.at <= prev) {
            return st;
        }
        drop(st);
        let alloc = sample_mimalloc_stats();
        let mut st = sp.inner.lock().unwrap_or_else(|e| e.into_inner());
        ingest_locked(&mut st, sample, alloc);
        st
    }

    pub fn poll_sample(lease: &ProcessLease, now: Instant) -> u64 {
        let sp = shared();
        let (should_request, rev) = {
            let mut st = lock_and_ingest(sp);
            let due = st
                .last_requested_at
                .is_none_or(|prev| now.saturating_duration_since(prev) >= REQUEST_CADENCE);
            if due {
                st.last_requested_at = Some(now);
            }
            (due, st.revision)
        };
        if should_request {
            lease.inner.request();
        }
        rev
    }

    pub fn note_rest(lease: Option<&ProcessLease>, now: Instant) {
        let Some(lease) = lease else { return };
        let sp = shared();
        let armed = {
            let mut st = lock_and_ingest(sp);
            let before = st.history.samples().last().copied().and_then(|s| {
                let fresh = now.saturating_duration_since(s.at) <= MAX_REST_BEFORE_AGE;
                fresh.then_some(s.usage.resident).flatten()
            });
            if let Some(before_rss) = before {
                st.rest_reclaim = RestReclaimState::AwaitingAfter { before_rss, rest_at: now };
                st.last_requested_at = Some(now);
                true
            } else {
                false
            }
        };
        if armed {
            lease.inner.request();
        }
    }

    fn ingest_locked(st: &mut SharedInner, sample: MemorySample, alloc: Option<AllocatorStats>) {
        if st.last_ingested_at.is_some_and(|prev| sample.at <= prev) {
            return;
        }
        st.last_ingested_at = Some(sample.at);
        st.latest_allocator = alloc.map(|a| (sample.at, a));
        st.history.push(sample);
        if let RestReclaimState::AwaitingAfter { before_rss, rest_at } = st.rest_reclaim
            && sample.at > rest_at
        {
            if let Some(after_rss) = sample.usage.resident {
                st.history.record_rest_reclaim(rest_at, before_rss, after_rss);
            }
            st.rest_reclaim = RestReclaimState::Idle;
        }
        st.revision = st.revision.wrapping_add(1);
    }

    fn project_snapshot_locked(st: &SharedInner) -> PerfProcess {
        let latest_alloc = st.latest_allocator;
        let samples: Vec<PerfMemoryPoint> = st
            .history
            .samples()
            .map(|s| {
                let alloc = latest_alloc.and_then(|(at, a)| (at == s.at).then_some(a));
                project_sample(s, alloc)
            })
            .collect();
        let status = if samples.is_empty() { ProcessStatus::Waiting } else { ProcessStatus::Available };
        let last_rest = st.history.last_rest_reclaim();
        PerfProcess {
            revision: st.revision,
            status,
            samples,
            rss_bytes_per_second: st.history.rss_bytes_per_second(),
            last_rest_rss_drop_bytes: last_rest.and_then(|r| i64::try_from(r.delta_bytes).ok()),
            last_rest_reclaim_at_ms: last_rest.map(|r| at_ms(r.at)),
        }
    }

    pub fn snapshot() -> PerfProcess {
        let st = lock_and_ingest(shared());
        project_snapshot_locked(&st)
    }

    /// Projects a fresh [`PerfProcess`] only when the shared history revision differs from
    /// `prev_rev`, skipping history iteration and OLS slope math on window-only publishes.
    pub fn snapshot_if_changed(prev_rev: u64) -> Option<PerfProcess> {
        let st = lock_and_ingest(shared());
        (st.revision != prev_rev).then(|| project_snapshot_locked(&st))
    }

    pub fn clone_history() -> Option<ProcessHistory> {
        let sp = shared();
        let st = lock_and_ingest(sp);
        Some(st.history.clone())
    }

    pub fn with_history<R>(f: impl FnOnce(Option<&ProcessHistory>, &'static str) -> R) -> R {
        let sp = shared();
        let st = lock_and_ingest(sp);
        let status = if st.history.export_sample_count() == 0
            && st.history.samples().next().is_none()
        {
            ProcessStatus::Waiting.as_str()
        } else {
            ProcessStatus::Available.as_str()
        };
        f(Some(&st.history), status)
    }

    fn project_sample(s: &MemorySample, alloc: Option<AllocatorStats>) -> PerfMemoryPoint {
        PerfMemoryPoint {
            at_ms: at_ms(s.at),
            resident_bytes: s.usage.resident,
            resident_peak_bytes: s.usage.resident_peak,
            private_commit_bytes: s.usage.private_commit,
            anonymous_resident_bytes: s.usage.anonymous_resident,
            footprint_bytes: s.usage.footprint,
            footprint_peak_bytes: s.usage.footprint_peak,
            heap_live_bytes: s.heap_live_bytes,
            allocator_committed_bytes: alloc.and_then(|a| a.committed_bytes),
            allocator_reserved_bytes: alloc.and_then(|a| a.reserved_bytes),
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use rune::time::Instant;

    use crate::shell::perf::snapshot::PerfProcess;

    /// Zero-sized lease placeholder on `wasm32` (no OS memory sampler worker).
    pub struct ProcessLease;

    pub fn subscribe() -> ProcessLease {
        ProcessLease
    }

    pub fn poll_sample(_lease: &ProcessLease, _now: Instant) -> u64 {
        0
    }

    pub fn note_rest(_lease: Option<&ProcessLease>, _now: Instant) {}

    pub fn snapshot() -> PerfProcess {
        PerfProcess::unsupported()
    }

    pub fn snapshot_if_changed(prev_rev: u64) -> Option<PerfProcess> {
        (prev_rev != 0).then(PerfProcess::unsupported)
    }

    pub fn clone_history() -> Option<rune_perf_monitor::ProcessHistory> {
        None
    }

    pub fn with_history<R>(
        f: impl FnOnce(Option<&rune_perf_monitor::ProcessHistory>, &'static str) -> R,
    ) -> R {
        f(None, crate::shell::perf::snapshot::ProcessStatus::Unsupported.as_str())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    ProcessLease, clone_history, note_rest, poll_sample, snapshot, snapshot_if_changed, subscribe,
    with_history,
};
#[cfg(target_arch = "wasm32")]
pub use web::{
    ProcessLease, clone_history, note_rest, poll_sample, snapshot, snapshot_if_changed, subscribe,
    with_history,
};

/// Projects an arbitrary `ProcessHistory` with an explicit origin (used by headless scenes).
pub fn project_history(history: &ProcessHistory, origin: Instant, revision: u64) -> PerfProcess {
    let samples: Vec<PerfMemoryPoint> = history
        .samples()
        .map(|s| PerfMemoryPoint {
            at_ms: s.at.saturating_duration_since(origin).as_secs_f64() * 1000.0,
            resident_bytes: s.usage.resident,
            resident_peak_bytes: s.usage.resident_peak,
            private_commit_bytes: s.usage.private_commit,
            anonymous_resident_bytes: s.usage.anonymous_resident,
            footprint_bytes: s.usage.footprint,
            footprint_peak_bytes: s.usage.footprint_peak,
            heap_live_bytes: s.heap_live_bytes,
            allocator_committed_bytes: None,
            allocator_reserved_bytes: None,
        })
        .collect();
    let status = if samples.is_empty() { ProcessStatus::Waiting } else { ProcessStatus::Available };
    let last_rest = history.last_rest_reclaim();
    PerfProcess {
        revision,
        status,
        samples,
        rss_bytes_per_second: history.rss_bytes_per_second(),
        last_rest_rss_drop_bytes: last_rest.and_then(|r| i64::try_from(r.delta_bytes).ok()),
        last_rest_reclaim_at_ms: last_rest
            .map(|r| r.at.saturating_duration_since(origin).as_secs_f64() * 1000.0),
    }
}
