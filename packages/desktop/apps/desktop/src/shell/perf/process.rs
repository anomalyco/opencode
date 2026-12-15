//! Shared process-wide memory feed built on [`rune_perf_monitor::ui::PerfProcessFeed`].
//!
//! One shared feed serves every open window in the process:
//! - Staggered windows share a single 1 Hz request cadence via `PerfProcessFeed`.
//! - Rest reclaim is bracketed asynchronously through an explicit [`RestReclaimState`] machine,
//!   and 5-minute active maintenance / Windows `SegmentHeap` compaction reclaims are bracketed
//!   separately via [`MaintenanceReclaimState`] (`lastMaintenanceReclaim`, preserving
//!   `lastRestReclaim` semantics); `procwatch::usage()` is never called synchronously on the UI
//!   thread inside `on_rest` or `SweepMode::Maintenance`.
//! - Conditional `mimalloc` arena counters (Linux builds using patched mimalloc v3.3) are read
//!   outside the shared mutex at `<= 1 Hz` and exposed as [`PerfByteGauge`] rows via
//!   [`rune_perf_monitor::ui::PerfAttribution`] (Windows/macOS use `std::alloc::System`, where
//!   arena counters remain `None` — missing is never coerced to zero).
//! - Dropping the last active [`rune_perf_monitor::SamplingLease`] clears retained history and
//!   releases export memory so reopening hours later never fits an OLS slope across an idle gap.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use rune::time::Instant;
use rune_perf_monitor::ui::{PerfByteGauge, PerfProcessFeed, launch_origin};

#[cfg(not(target_arch = "wasm32"))]
const MAX_REST_BEFORE_AGE: std::time::Duration = std::time::Duration::from_secs(30);

/// Lock-free mirror of `SharedFeed::had_lease` so 5-minute maintenance sweeps and off-UI Windows
/// `SegmentHeap` compactions incur zero mutex locks or syscalls while Perf Panel is closed.
#[cfg(not(target_arch = "wasm32"))]
static HAS_ACTIVE_LEASE: AtomicBool = AtomicBool::new(false);

/// Trigger source of a bracketed [`MaintenanceReclaim`] measurement so one-shot post-boot OS
/// `SegmentHeap` compaction, standalone Windows heap compaction, and 5-minute
/// `SweepMode::Maintenance` sweeps are never conflated in exported `rune.perf.v1` traces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaintenanceReclaimKind {
    /// One-shot 15 s post-boot Windows `SegmentHeap` compaction (`win_optimize::poll_post_boot`).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    WinPostBootCompact,
    /// Standalone Windows `SegmentHeap` compaction outside a 5-minute maintenance sweep.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    WinHeapCompact,
    /// 5-minute `SweepMode::Maintenance` pass (including any Windows compaction spawned inside it).
    MaintenanceSweep,
}

impl MaintenanceReclaimKind {
    /// Stable `rune.perf.v1` wire tag serialized as `"kind"` inside `lastMaintenanceReclaim`.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WinPostBootCompact => "win_post_boot_compact",
            Self::WinHeapCompact => "win_heap_compact",
            Self::MaintenanceSweep => "maintenance_sweep",
        }
    }
}

/// Signed before/after OS and live-heap memory deltas across the most recent bracketed 5-minute
/// `SweepMode::Maintenance` pass (or off-UI Windows `SegmentHeap` compaction).
///
/// Kept strictly separate from `lastRestReclaim` (`App::on_rest`) so idle-rest reclaim semantics
/// stay accurate and backward-compatible. Positive deltas indicate bytes reclaimed (`before - after`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaintenanceReclaim {
    /// Monotonic acquisition timestamp (`MemorySample::at`) of the post-reclaim OS sample.
    pub at: Instant,
    /// Trigger source distinguishing post-boot compaction, standalone heap compaction, and 5m sweeps.
    pub kind: MaintenanceReclaimKind,
    /// Signed resident memory drop (`before_rss - after_rss`).
    pub delta_bytes: i64,
    /// Signed platform-primary memory drop (`footprint` on macOS, `Private WS` on Windows,
    /// `RssAnon` on Linux).
    pub primary_delta_bytes: Option<i64>,
    /// Signed private commit drop (`PrivateUsage` on Windows; `None` elsewhere).
    pub commit_delta_bytes: Option<i64>,
    /// Signed counted live-heap drop (`before_heap_live - after_heap_live`).
    pub heap_live_delta_bytes: Option<i64>,
    /// Cumulative bracketed maintenance/compaction reclaims recorded during this capture session.
    pub count: u32,
}

#[cfg(not(target_arch = "wasm32"))]
impl MaintenanceReclaim {
    /// Signed milliseconds elapsed between `origin` and `self.at` (matching
    /// `ProcessMetrics::from_history_with_origin` for `Export Logs` snapshots).
    pub fn at_ms_since(self, origin: Instant) -> f64 {
        if self.at >= origin {
            self.at.saturating_duration_since(origin).as_secs_f64() * 1_000.0
        } else {
            -(origin.saturating_duration_since(self.at).as_secs_f64() * 1_000.0)
        }
    }
}

/// Export-projected `MaintenanceReclaim` aligned onto a window capture's `reclaim_origin`
/// (`monitor_epoch.or(first_sample_at)`, matching `rune-perf-monitor`'s `lastRestReclaim`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MaintenanceReclaimExport {
    pub(super) at_us_signed: i128,
    pub(super) reclaim: MaintenanceReclaim,
}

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
    let Some(stats) = alloc else { return out };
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
    AwaitingAfter { before_rss: u64, rest_at: Instant },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
enum RestEvent {
    Arm { before_rss: u64, rest_at: Instant },
    Sample { at: Instant, after_rss: Option<u64> },
    Reset,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RestEffect {
    None,
    Record { rest_at: Instant, before_rss: u64, after_rss: u64 },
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
            after_rss.map_or(RestEffect::None, |after_rss| RestEffect::Record {
                rest_at,
                before_rss,
                after_rss,
            })
        }
        (RestReclaimState::Idle | RestReclaimState::AwaitingAfter { .. }, RestEvent::Sample { .. }) => {
            RestEffect::None
        }
    }
}

/// Explicit state machine bracketing `SweepMode::Maintenance` and off-UI Windows `SegmentHeap`
/// compaction completions with pre- and post-reclaim `ProcessSampler` readings.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MaintenanceReclaimState {
    #[default]
    Idle,
    /// `SweepMode::Maintenance` is running on the UI thread with pre-sweep `before`.
    InSweep { before: rune_perf_monitor::MemorySample, kind: MaintenanceReclaimKind },
    /// Off-UI Windows `SegmentHeap` compaction spawned inside `SweepMode::Maintenance` (reverts
    /// to `InSweep` if `compact_windows_heap_bg` returns `SpawnBusy`).
    #[cfg(target_os = "windows")]
    AwaitingSweepCompact { before: rune_perf_monitor::MemorySample, kind: MaintenanceReclaimKind },
    /// Standalone off-UI Windows `SegmentHeap` compaction outside a 5-minute maintenance sweep
    /// (post-boot or active-sweep compaction; reverts to `Idle` on `SpawnBusy`).
    #[cfg(target_os = "windows")]
    AwaitingStandaloneCompact { before: rune_perf_monitor::MemorySample, kind: MaintenanceReclaimKind },
    /// Waiting for an asynchronous `ProcessSampler` read strictly after `ready_at`.
    AwaitingSample { before: rune_perf_monitor::MemorySample, kind: MaintenanceReclaimKind, ready_at: Instant },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
enum MaintenanceReclaimEvent {
    SweepBegin { before: rune_perf_monitor::MemorySample, kind: MaintenanceReclaimKind },
    SweepEnd { finished_at: Instant },
    #[cfg(target_os = "windows")]
    CompactStarted { fallback_before: Option<rune_perf_monitor::MemorySample>, kind: MaintenanceReclaimKind },
    #[cfg(target_os = "windows")]
    CompactCancelled,
    #[cfg(target_os = "windows")]
    CompactFinished { finished_at: Instant },
    Sample { after: rune_perf_monitor::MemorySample },
    Reset,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MaintenanceReclaimEffect {
    None,
    RequestSample,
    Record { before: rune_perf_monitor::MemorySample, after: rune_perf_monitor::MemorySample, kind: MaintenanceReclaimKind },
}

#[cfg(not(target_arch = "wasm32"))]
fn step_maintenance_reclaim(
    state: &mut MaintenanceReclaimState,
    event: MaintenanceReclaimEvent,
) -> MaintenanceReclaimEffect {
    use MaintenanceReclaimEffect as Eff;
    use MaintenanceReclaimEvent as Ev;
    use MaintenanceReclaimState as St;
    match (*state, event) {
        (_, Ev::Reset) => {
            *state = St::Idle;
            Eff::None
        }
        #[cfg(target_os = "windows")]
        (
            St::AwaitingSweepCompact { .. } | St::AwaitingStandaloneCompact { .. },
            Ev::SweepBegin { .. } | Ev::CompactStarted { .. },
        ) => Eff::None,
        (_, Ev::SweepBegin { before, kind }) => {
            *state = St::InSweep { before, kind };
            Eff::None
        }
        #[cfg(target_os = "windows")]
        (St::InSweep { before, kind }, Ev::CompactStarted { .. }) => {
            *state = St::AwaitingSweepCompact { before, kind };
            Eff::None
        }
        #[cfg(target_os = "windows")]
        (St::Idle | St::AwaitingSample { .. }, Ev::CompactStarted { fallback_before, kind }) => {
            *state = fallback_before
                .map_or(St::Idle, |before| St::AwaitingStandaloneCompact { before, kind });
            Eff::None
        }
        #[cfg(target_os = "windows")]
        (St::AwaitingSweepCompact { before, kind }, Ev::CompactCancelled) => {
            *state = St::InSweep { before, kind };
            Eff::None
        }
        #[cfg(target_os = "windows")]
        (St::AwaitingStandaloneCompact { .. }, Ev::CompactCancelled) => {
            *state = St::Idle;
            Eff::None
        }
        #[cfg(target_os = "windows")]
        (_, Ev::CompactCancelled) => Eff::None,
        (St::InSweep { before, kind }, Ev::SweepEnd { finished_at }) => {
            *state = St::AwaitingSample { before, kind, ready_at: finished_at };
            Eff::RequestSample
        }
        (_, Ev::SweepEnd { .. }) => Eff::None,
        #[cfg(target_os = "windows")]
        (
            St::AwaitingSweepCompact { before, kind } | St::AwaitingStandaloneCompact { before, kind },
            Ev::CompactFinished { finished_at },
        ) => {
            *state = St::AwaitingSample { before, kind, ready_at: finished_at };
            Eff::RequestSample
        }
        #[cfg(target_os = "windows")]
        (_, Ev::CompactFinished { .. }) => Eff::None,
        (St::AwaitingSample { before, kind, ready_at }, Ev::Sample { after })
            if after.at > ready_at =>
        {
            *state = St::Idle;
            Eff::Record { before, after, kind }
        }
        (_, Ev::Sample { .. }) => Eff::None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn signed_u64_drop(before: Option<u64>, after: Option<u64>) -> Option<i64> {
    let (b, a) = before.zip(after)?;
    i64::try_from(i128::from(b) - i128::from(a)).ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn build_maintenance_reclaim(
    before: rune_perf_monitor::MemorySample,
    after: rune_perf_monitor::MemorySample,
    kind: MaintenanceReclaimKind,
    prev_count: u32,
) -> Option<MaintenanceReclaim> {
    let primary_of = |u: &procwatch::Usage| -> Option<u64> {
        if cfg!(target_os = "macos") {
            u.footprint
        } else if cfg!(target_os = "windows") {
            u.anonymous_resident
        } else {
            u.anonymous_resident.or(u.resident)
        }
    };
    let primary_delta_bytes = signed_u64_drop(primary_of(&before.usage), primary_of(&after.usage));
    let delta_bytes =
        signed_u64_drop(before.usage.resident, after.usage.resident).or(primary_delta_bytes)?;
    let commit_delta_bytes =
        signed_u64_drop(before.usage.private_commit, after.usage.private_commit);
    let heap_live_delta_bytes = before
        .heap_live_bytes
        .zip(after.heap_live_bytes)
        .and_then(|(b, a)| i64::try_from(i128::from(b) - i128::from(a)).ok());
    Some(MaintenanceReclaim {
        at: after.at,
        kind,
        delta_bytes,
        primary_delta_bytes,
        commit_delta_bytes,
        heap_live_delta_bytes,
        count: prev_count.saturating_add(1),
    })
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_arch = "wasm32")))]
mod mimalloc_stats;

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

/// Process-wide multiplexer combining [`PerfProcessFeed`] with rest/maintenance-reclaim bracketing
/// and timestamped optional allocator arena stats.
pub(super) struct SharedFeed {
    pub(super) feed: PerfProcessFeed,
    had_lease: bool,
    #[cfg(not(target_arch = "wasm32"))]
    last_ingested_at: Option<Instant>,
    latest_allocator: Option<(Instant, AllocatorStats)>,
    #[cfg(not(target_arch = "wasm32"))]
    rest_reclaim: RestReclaimState,
    #[cfg(not(target_arch = "wasm32"))]
    maintenance_reclaim: MaintenanceReclaimState,
    last_maintenance_reclaim: Option<MaintenanceReclaim>,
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
            #[cfg(not(target_arch = "wasm32"))]
            maintenance_reclaim: MaintenanceReclaimState::Idle,
            last_maintenance_reclaim: None,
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
                #[cfg(not(target_arch = "wasm32"))]
                HAS_ACTIVE_LEASE.store(true, Ordering::Release);
                self.feed.history_mut().set_export_recording(true);
                super::residency::sync_panel_leases(true);
            }
        } else if self.had_lease {
            self.had_lease = false;
            #[cfg(not(target_arch = "wasm32"))]
            HAS_ACTIVE_LEASE.store(false, Ordering::Release);
            super::residency::sync_panel_leases(false);
            self.feed.clear();
            self.feed.history_mut().release_export_history();
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.last_ingested_at = None;
                let _ = step_rest_reclaim(&mut self.rest_reclaim, RestEvent::Reset);
                let _ = step_maintenance_reclaim(
                    &mut self.maintenance_reclaim,
                    MaintenanceReclaimEvent::Reset,
                );
            }
            self.latest_allocator = None;
            self.last_maintenance_reclaim = None;
        }
    }

    /// Returns allocator stats matching the newest retained OS memory sample, if any.
    pub(super) fn latest_allocator_for_history(&self) -> Option<AllocatorStats> {
        let (alloc_at, stats) = self.latest_allocator?;
        let last_at = self.feed.history().samples().last().map(|s| s.at)?;
        (last_at == alloc_at).then_some(stats)
    }

    /// Latest recorded maintenance / active-compaction reclaim delta for this capture session.
    pub(super) fn latest_maintenance_reclaim(&self) -> Option<MaintenanceReclaim> {
        self.last_maintenance_reclaim
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn fresh_before_sample(&self, now: Instant) -> Option<rune_perf_monitor::MemorySample> {
        let sample = self.feed.history().samples().last().copied()?;
        (now.saturating_duration_since(sample.at) <= MAX_REST_BEFORE_AGE).then_some(sample)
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
            let Some(sample) = st.feed.sampler().latest() else { return };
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
        if let MaintenanceReclaimEffect::Record { before, after, kind } = step_maintenance_reclaim(
            &mut st.maintenance_reclaim,
            MaintenanceReclaimEvent::Sample { after: pending },
        ) {
            let prev_count = st.last_maintenance_reclaim.map_or(0, |r| r.count);
            if let Some(rec) = build_maintenance_reclaim(before, after, kind, prev_count) {
                st.last_maintenance_reclaim = Some(rec);
            }
        }
    }
}

/// Returns the latest recorded maintenance/compaction reclaim delta without starting collection.
pub(crate) fn latest_maintenance_reclaim() -> Option<MaintenanceReclaim> {
    #[cfg(not(target_arch = "wasm32"))]
    if !HAS_ACTIVE_LEASE.load(Ordering::Acquire) {
        return None;
    }
    with_feed(|st| st.latest_maintenance_reclaim())
}

#[cfg(not(target_arch = "wasm32"))]
fn request_active_sample_if_leased(st: &SharedFeed) -> Option<rune_perf_monitor::SamplingLease> {
    (st.feed.active_leases() > 0).then(|| st.feed.sampler().subscribe())
}

/// Captures the pre-sweep OS sample when a 5-minute `SweepMode::Maintenance` pass begins while at
/// least one window holds an active `SamplingLease`.
pub(crate) fn note_maintenance_begin(now: Instant, kind: MaintenanceReclaimKind) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !HAS_ACTIVE_LEASE.load(Ordering::Acquire) {
            return;
        }
        ingest_outside_lock();
        let mut st = shared().lock().unwrap_or_else(|e| e.into_inner());
        if st.feed.active_leases() > 0
            && let Some(before) = st.fresh_before_sample(now)
        {
            let _ = step_maintenance_reclaim(
                &mut st.maintenance_reclaim,
                MaintenanceReclaimEvent::SweepBegin { before, kind },
            );
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (now, kind);
    }
}

/// Arms an asynchronous post-maintenance OS sample once the UI-thread `SweepMode::Maintenance`
/// pass finishes (deferring until `note_compact_finished` if an off-UI Windows `SegmentHeap`
/// compaction worker was spawned).
pub(crate) fn note_maintenance_end(finished_at: Instant) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !HAS_ACTIVE_LEASE.load(Ordering::Acquire) {
            return;
        }
        let temp_lease = {
            let mut st = shared().lock().unwrap_or_else(|e| e.into_inner());
            let eff = step_maintenance_reclaim(
                &mut st.maintenance_reclaim,
                MaintenanceReclaimEvent::SweepEnd { finished_at },
            );
            (eff == MaintenanceReclaimEffect::RequestSample)
                .then(|| request_active_sample_if_leased(&st))
                .flatten()
        };
        if let Some(lease) = temp_lease {
            lease.request();
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = finished_at;
    }
}

/// Notes that an off-UI Windows `SegmentHeap` compaction worker is starting.
#[cfg(target_os = "windows")]
pub(crate) fn note_compact_started(now: Instant, kind: MaintenanceReclaimKind) {
    if !HAS_ACTIVE_LEASE.load(Ordering::Acquire) {
        return;
    }
    ingest_outside_lock();
    let mut st = shared().lock().unwrap_or_else(|e| e.into_inner());
    if st.feed.active_leases() > 0 {
        let fallback_before = st.fresh_before_sample(now);
        let _ = step_maintenance_reclaim(
            &mut st.maintenance_reclaim,
            MaintenanceReclaimEvent::CompactStarted { fallback_before, kind },
        );
    }
}

/// Reverts awaiting-compaction state when `compact_windows_heap_bg` was busy and did not spawn.
#[cfg(target_os = "windows")]
pub(crate) fn note_compact_cancelled() {
    if !HAS_ACTIVE_LEASE.load(Ordering::Acquire) {
        return;
    }
    let mut st = shared().lock().unwrap_or_else(|e| e.into_inner());
    let _ = step_maintenance_reclaim(
        &mut st.maintenance_reclaim,
        MaintenanceReclaimEvent::CompactCancelled,
    );
}

/// Arms an asynchronous post-compaction OS sample right after the off-UI Windows `SegmentHeap`
/// compaction worker completes.
#[cfg(target_os = "windows")]
pub(crate) fn note_compact_finished(finished_at: Instant) {
    if !HAS_ACTIVE_LEASE.load(Ordering::Acquire) {
        return;
    }
    let temp_lease = {
        let mut st = shared().lock().unwrap_or_else(|e| e.into_inner());
        let eff = step_maintenance_reclaim(
            &mut st.maintenance_reclaim,
            MaintenanceReclaimEvent::CompactFinished { finished_at },
        );
        (eff == MaintenanceReclaimEffect::RequestSample)
            .then(|| request_active_sample_if_leased(&st))
            .flatten()
    };
    if let Some(lease) = temp_lease {
        lease.request();
    }
}

fn dur_us_round(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_nanos().saturating_add(500) / 1_000).unwrap_or(u64::MAX)
}

fn signed_relative_us(at: Instant, origin: Instant) -> i128 {
    let us = |a: Instant, b: Instant| i128::from(dur_us_round(a.saturating_duration_since(b)));
    us(at, origin) - us(origin, at)
}

/// Projects `reclaim.at` onto a window capture's `origin` (`monitor_epoch.or(first_sample_at)`),
/// matching `rune-perf-monitor/src/export.rs`'s `lastRestReclaim` projection.
pub(super) fn project_maintenance_export(
    reclaim: MaintenanceReclaim,
    origin: Option<Instant>,
) -> MaintenanceReclaimExport {
    MaintenanceReclaimExport {
        at_us_signed: origin.map_or(0, |base| signed_relative_us(reclaim.at, base)),
        reclaim,
    }
}

fn write_signed_us_as_ms(out: &mut Vec<u8>, us: i128) -> std::io::Result<()> {
    use std::io::Write as _;
    if us < 0 {
        out.write_all(b"-")?;
    }
    let abs_us = us.unsigned_abs().min(u128::from(u64::MAX)) as u64;
    let (whole, frac) = (abs_us / 1_000, (abs_us % 1_000) as u16);
    write!(out, "{whole}")?;
    if frac != 0 {
        let (mut f, mut digits) = (frac, 3usize);
        while f.is_multiple_of(10) {
            f /= 10;
            digits -= 1;
        }
        write!(out, ".{f:0digits$}")?;
    }
    Ok(())
}

fn write_opt_i64_json(out: &mut Vec<u8>, val: Option<i64>) -> std::io::Result<()> {
    use std::io::Write as _;
    match val {
        Some(v) => write!(out, "{v}"),
        None => out.write_all(b"null"),
    }
}

/// Splices additive `"lastMaintenanceReclaim"` immediately after `"lastRestReclaim"` inside the
/// `memory` object emitted by `CaptureExport::write_json`, preserving `lastRestReclaim` verbatim.
pub(super) fn splice_maintenance_reclaim(
    buf: &mut Vec<u8>,
    export: Option<MaintenanceReclaimExport>,
) {
    use std::io::Write as _;
    const KEY: &[u8] = b"\n    \"lastRestReclaim\": ";
    const NEXT_FIELD: &[u8] = b",\n    \"";
    let Some(start) = buf.windows(KEY.len()).position(|w| w == KEY) else { return };
    let val_start = start + KEY.len();
    let Some(rel_next) = buf[val_start..].windows(NEXT_FIELD.len()).position(|w| w == NEXT_FIELD)
    else {
        return;
    };
    let at = val_start + rel_next;
    let mut extra = Vec::with_capacity(224);
    extra.extend_from_slice(b",\n    \"lastMaintenanceReclaim\": ");
    match export {
        None => extra.extend_from_slice(b"null"),
        Some(exp) => {
            let r = exp.reclaim;
            if extra.write_all(b"{ \"atMs\": ").is_err()
                || write_signed_us_as_ms(&mut extra, exp.at_us_signed).is_err()
                || write!(
                    extra,
                    ", \"kind\": \"{}\", \"deltaBytes\": {}, \"primaryDeltaBytes\": ",
                    r.kind.as_str(),
                    r.delta_bytes
                )
                .is_err()
                || write_opt_i64_json(&mut extra, r.primary_delta_bytes).is_err()
                || extra.write_all(b", \"commitDeltaBytes\": ").is_err()
                || write_opt_i64_json(&mut extra, r.commit_delta_bytes).is_err()
                || extra.write_all(b", \"heapLiveDeltaBytes\": ").is_err()
                || write_opt_i64_json(&mut extra, r.heap_live_delta_bytes).is_err()
                || write!(extra, ", \"count\": {} }}", r.count).is_err()
            {
                return;
            }
        }
    }
    let tail = buf.split_off(at);
    buf.extend_from_slice(&extra);
    buf.extend_from_slice(&tail);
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
            let Some(before_rss) = st.fresh_before_sample(now).and_then(|s| s.usage.resident)
            else {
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
