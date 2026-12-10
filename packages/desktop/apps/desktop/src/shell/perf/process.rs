//! Shared process-wide memory feed built on [`rune_perf_monitor::ui::PerfProcessFeed`].
//!
//! One shared feed serves every open window in the process:
//! - Staggered windows share a single 1 Hz request cadence via `PerfProcessFeed`.
//! - Rest reclaim is bracketed asynchronously through an explicit [`RestReclaimState`] machine;
//!   `procwatch::usage()` is never called synchronously on the UI thread inside `on_rest`.
//! - Conditional `mimalloc` arena counters (Linux builds using patched mimalloc v3.3) are read
//!   outside the shared mutex at `<= 1 Hz` and exposed as [`PerfByteGauge`] rows via
//!   [`rune_perf_monitor::ui::PerfAttribution`] (Windows/macOS use `std::alloc::System`, where
//!   arena counters remain `None` — missing is never coerced to zero).
//! - Dropping the last active [`rune_perf_monitor::SamplingLease`] clears retained history and
//!   releases export memory so reopening hours later never fits an OLS slope across an idle gap.

use std::sync::{Mutex, OnceLock};

use rune::time::Instant;
use rune_perf_monitor::ui::{PerfByteGauge, PerfProcessFeed, launch_origin};

#[cfg(not(target_arch = "wasm32"))]
const MAX_REST_BEFORE_AGE: std::time::Duration = std::time::Duration::from_secs(30);

/// Optional allocator arena counters sampled alongside the latest OS memory sample.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllocatorStats {
    /// Live allocator committed arena bytes (`None` on Unix mimalloc release builds where
    /// `madvise` purges leave `committed.current` undecremented, `System` allocators, and web).
    pub committed_bytes: Option<u64>,
    /// Live allocator reserved arena bytes (`Some` on native mimalloc builds; `None` otherwise).
    pub reserved_bytes: Option<u64>,
}

/// Fixed-capacity stack buffer of optional allocator [`PerfByteGauge`] rows (zero heap alloc).
#[derive(Clone, Copy, Debug)]
pub struct AllocatorGauges {
    items: [PerfByteGauge<'static>; 3],
    len: usize,
}

impl AllocatorGauges {
    const EMPTY_ITEM: PerfByteGauge<'static> = PerfByteGauge::new("", 0);

    /// Returns the empty gauge list.
    #[inline]
    pub const fn empty() -> Self {
        Self { items: [Self::EMPTY_ITEM; 3], len: 0 }
    }

    #[inline]
    fn push(&mut self, gauge: PerfByteGauge<'static>) {
        if self.len < self.items.len() {
            self.items[self.len] = gauge;
            self.len += 1;
        }
    }

    /// Borrowed slice passed to [`rune_perf_monitor::ui::PerfAttribution::gauges`].
    #[inline]
    pub fn as_slice(&self) -> &[PerfByteGauge<'static>] {
        &self.items[..self.len]
    }
}

/// Converts optional allocator arena counters and live heap bytes into honest byte gauges.
///
/// Estimated slack (`committed - heap_live`) is emitted strictly when both counters are present,
/// non-negative, and ordered (`committed >= heap_live`). Reserved-only readings still appear.
pub fn allocator_gauges(alloc: Option<AllocatorStats>, heap_live: Option<i64>) -> AllocatorGauges {
    let mut out = AllocatorGauges::empty();
    let Some(stats) = alloc else {
        return out;
    };
    if let Some(committed) = stats.committed_bytes {
        out.push(
            PerfByteGauge::new("allocator.committed", committed)
                .with_detail("Allocator committed arena bytes"),
        );
        if let Some(live) = heap_live.and_then(|b| u64::try_from(b).ok())
            && committed >= live
        {
            out.push(
                PerfByteGauge::new("allocator.slack", committed - live)
                    .with_detail("Estimated slack (allocator committed - heap live)"),
            );
        }
    }
    if let Some(reserved) = stats.reserved_bytes {
        out.push(
            PerfByteGauge::new("allocator.reserved", reserved)
                .with_detail("mimalloc reserved arena bytes"),
        );
    }
    out
}

/// Explicit state machine pairing a pre-rest resident reading with an asynchronous post-rest read.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RestReclaimState {
    #[default]
    Idle,
    AwaitingAfter {
        before_rss: u64,
        rest_at: Instant,
    },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
enum RestEvent {
    Arm {
        before_rss: u64,
        rest_at: Instant,
    },
    Sample {
        at: Instant,
        after_rss: Option<u64>,
    },
    Reset,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RestEffect {
    None,
    Record {
        rest_at: Instant,
        before_rss: u64,
        after_rss: u64,
    },
}

#[cfg(not(target_arch = "wasm32"))]
fn step_rest_reclaim(state: &mut RestReclaimState, event: RestEvent) -> RestEffect {
    match (*state, event) {
        (_, RestEvent::Reset) => {
            *state = RestReclaimState::Idle;
            RestEffect::None
        }
        (_, RestEvent::Arm { before_rss, rest_at }) => {
            *state = RestReclaimState::AwaitingAfter { before_rss, rest_at };
            RestEffect::None
        }
        (
            RestReclaimState::AwaitingAfter { before_rss, rest_at },
            RestEvent::Sample { at, after_rss },
        ) if at > rest_at => {
            *state = RestReclaimState::Idle;
            match after_rss {
                Some(after_rss) => RestEffect::Record { rest_at, before_rss, after_rss },
                None => RestEffect::None,
            }
        }
        (RestReclaimState::Idle | RestReclaimState::AwaitingAfter { .. }, RestEvent::Sample { .. }) => {
            RestEffect::None
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_arch = "wasm32")))]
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
    /// Called strictly outside the shared process mutex so our lock never nests with mimalloc's
    /// `subproc->heaps_lock`. On Unix release builds (`!MI_DEBUG && MI_SECURE<=2`), `madvise`
    /// purges leave `committed.current` undecremented, so `committed_bytes` remains `None`.
    #[allow(unsafe_code)]
    pub(super) fn sample() -> Option<AllocatorStats> {
        unsafe extern "C" {
            fn mi_version() -> std::ffi::c_int;
            fn mi_stats_get(stats: *mut MiStats) -> bool;
        }
        // SAFETY: `mi_version` reads the compile-time version constant in linked mimalloc 3.3.x.
        if unsafe { mi_version() } / 100 != 303 {
            return None;
        }
        let mut stats = MiStats::new_header();
        // SAFETY: `stats` carries exact `size = size_of::<MiStats>()` and `version = 5`;
        // `mi_stats_copy` (`v3/src/stats.c:588`) validates both before copying into `stats`.
        if !unsafe { mi_stats_get(&raw mut stats) } {
            return None;
        }
        u64::try_from(stats.reserved.current).ok().map(|reserved| AllocatorStats {
            committed_bytes: None,
            reserved_bytes: Some(reserved),
        })
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_arch = "wasm32")))]
fn sample_mimalloc_stats() -> Option<AllocatorStats> {
    mimalloc_stats::sample()
}

/// Windows (`SegmentHeap`) and macOS (`libmalloc` / `xzone_malloc`) use `std::alloc::System`,
/// so mimalloc arena counters are omitted (`None`, never fabricated as zero).
#[cfg(any(target_os = "windows", target_os = "macos"))]
const fn sample_mimalloc_stats() -> Option<AllocatorStats> {
    None
}

/// Process-wide multiplexer combining [`PerfProcessFeed`] with rest-reclaim bracketing and
/// timestamped optional allocator arena stats.
pub(super) struct SharedFeed {
    pub(super) feed: PerfProcessFeed,
    had_lease: bool,
    #[cfg(not(target_arch = "wasm32"))]
    last_ingested_at: Option<Instant>,
    latest_allocator: Option<(Instant, AllocatorStats)>,
    #[cfg(not(target_arch = "wasm32"))]
    rest_reclaim: RestReclaimState,
}

impl Default for SharedFeed {
    fn default() -> Self {
        Self {
            feed: PerfProcessFeed::new().with_origin(launch_origin()),
            had_lease: false,
            #[cfg(not(target_arch = "wasm32"))]
            last_ingested_at: None,
            latest_allocator: None,
            #[cfg(not(target_arch = "wasm32"))]
            rest_reclaim: RestReclaimState::Idle,
        }
    }
}

impl SharedFeed {
    /// Synchronizes export history recording and resets retained history when the final active
    /// sampling lease drops across all open windows.
    pub(super) fn sync_lease_state(&mut self) {
        if self.feed.active_leases() > 0 {
            if !self.had_lease {
                self.had_lease = true;
                self.feed.history_mut().set_export_recording(true);
                super::residency::sync_panel_leases(true);
            }
        } else if self.had_lease {
            self.had_lease = false;
            super::residency::sync_panel_leases(false);
            self.feed.clear();
            self.feed.history_mut().release_export_history();
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.last_ingested_at = None;
                let _ = step_rest_reclaim(&mut self.rest_reclaim, RestEvent::Reset);
            }
            self.latest_allocator = None;
        }
    }

    /// Returns allocator stats matching the newest retained OS memory sample, if any.
    pub(super) fn latest_allocator_for_history(&self) -> Option<AllocatorStats> {
        let (alloc_at, stats) = self.latest_allocator?;
        let last_at = self.feed.history().samples().last().map(|s| s.at)?;
        (last_at == alloc_at).then_some(stats)
    }
}

fn shared() -> &'static Mutex<SharedFeed> {
    static INSTANCE: OnceLock<Mutex<SharedFeed>> = OnceLock::new();
    INSTANCE.get_or_init(|| Mutex::new(SharedFeed::default()))
}

/// Runs `f` with exclusive access to the process-wide [`SharedFeed`].
pub(super) fn with_feed<R>(f: impl FnOnce(&mut SharedFeed) -> R) -> R {
    let mut guard = shared().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Returns allocator stats matching the latest retained OS sample without starting collection.
pub(super) fn latest_allocator() -> Option<AllocatorStats> {
    with_feed(|st| st.latest_allocator_for_history())
}

/// Returns the shared process-feed revision alongside allocator stats matching the latest
/// retained OS sample, without starting collection.
pub(super) fn latest_allocator_with_rev() -> (u64, Option<AllocatorStats>) {
    with_feed(|st| (st.feed.revision(), st.latest_allocator_for_history()))
}

/// Ingests any newly completed OS sample while reading conditional `mimalloc` arena counters
/// strictly outside the shared mutex so `subproc->heaps_lock` never nests under our lock.
pub(super) fn ingest_outside_lock() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let pending = {
            let st = shared().lock().unwrap_or_else(|e| e.into_inner());
            let Some(sample) = st.feed.sampler().latest() else {
                return;
            };
            if st.last_ingested_at.is_some_and(|prev| sample.at <= prev) {
                return;
            }
            sample
        };
        let alloc = sample_mimalloc_stats();
        let mut st = shared().lock().unwrap_or_else(|e| e.into_inner());
        if st.last_ingested_at.is_some_and(|prev| pending.at <= prev) {
            return;
        }
        st.last_ingested_at = Some(pending.at);
        st.latest_allocator = alloc.map(|a| (pending.at, a));
        let _ = st.feed.push_sample(pending);
        if let RestEffect::Record { rest_at, before_rss, after_rss } = step_rest_reclaim(
            &mut st.rest_reclaim,
            RestEvent::Sample { at: pending.at, after_rss: pending.usage.resident },
        ) {
            st.feed.record_rest_reclaim(rest_at, before_rss, after_rss);
        }
    }
}

/// Brackets an asynchronous post-rest OS memory read when `has_lease` is `true`.
/// Never spawns a worker or reads OS memory synchronously when zero windows hold a lease.
pub(super) fn note_rest(has_lease: bool, now: Instant) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !has_lease {
            return;
        }
        ingest_outside_lock();
        let temp_lease = {
            let mut st = shared().lock().unwrap_or_else(|e| e.into_inner());
            let before = st.feed.history().samples().last().copied().and_then(|s| {
                let fresh = now.saturating_duration_since(s.at) <= MAX_REST_BEFORE_AGE;
                fresh.then_some(s.usage.resident).flatten()
            });
            let Some(before_rss) = before else {
                return;
            };
            let _ = step_rest_reclaim(
                &mut st.rest_reclaim,
                RestEvent::Arm { before_rss, rest_at: now },
            );
            // Caller already owns an active lease (`subscribers >= 1`), so this brief borrow
            // moves the refcount `n -> n + 1 -> n` without starting or stopping the worker.
            st.feed.sampler().subscribe()
        };
        temp_lease.request();
        drop(temp_lease);
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (has_lease, now);
    }
}
