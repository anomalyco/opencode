//! Live `mimalloc` v3.3 arena counter reader (`mi_stats_get`) for Linux perf process sampling.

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
