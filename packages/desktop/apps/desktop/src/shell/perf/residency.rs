//! Per-window and process-wide CPU/GPU resource residency ledger integration (`rune#4987`).
//!
//! - Zero steady-state overhead invariant: [`rune::render::set_residency_tracking`] stays `false`
//!   whenever zero perf panels hold an active sampling lease, keeping drawn frames on Rune's
//!   single relaxed `AtomicBool` fast path.
//! - Domain separation invariant: [`rune::render::MemoryDomain::GpuLogical`] bytes (logical GPU
//!   textures and buffers) are strictly separated from OS `Private WS` / `RssAnon` /
//!   `phys_footprint` and Rust `heapLive` (`memory.breakdown`), and never double-count
//!   `app.office.shared_surfaces` (host Mach IOSurface receiver table).

use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};

use rune::Tracked;
use rune::render::{
    OwnerResidency, WindowResidency, residency_ledger_snapshot, set_residency_tracking,
};
use rune_perf_monitor::ui::{PerfByteGauge, format_bytes_gauge};

use super::process::{AllocatorStats, allocator_gauges};
use crate::App;

/// Explicit process-wide state machine governing [`rune::render::set_residency_tracking`].
///
/// Guarantees per-frame GPU residency publishing is enabled strictly while at least one perf
/// panel holds an active sampling lease, and restored to `false` immediately once the last panel
/// closes, hides, minimizes, freezes, or drops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TrackingState {
    /// Zero active perf panel leases (`residency_tracking == false`).
    #[default]
    Off,
    /// At least one live perf panel lease (`residency_tracking == true`).
    On,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrackingEvent {
    PanelLeases(bool),
}

fn step_tracking(state: &mut TrackingState, event: TrackingEvent) -> Option<bool> {
    match (*state, event) {
        (TrackingState::Off, TrackingEvent::PanelLeases(true)) => {
            *state = TrackingState::On;
            Some(true)
        }
        (TrackingState::On, TrackingEvent::PanelLeases(false)) => {
            *state = TrackingState::Off;
            Some(false)
        }
        _ => None,
    }
}

/// Synchronizes per-frame GPU residency publishing with active process-wide perf panel leases.
pub(super) fn sync_panel_leases(active: bool) {
    static STATE: OnceLock<Mutex<TrackingState>> = OnceLock::new();
    let lock = STATE.get_or_init(|| Mutex::new(TrackingState::Off));
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(enabled) = step_tracking(&mut guard, TrackingEvent::PanelLeases(active)) {
        // Store the atomic while holding the lock so concurrent Off <-> On edges stay serialized.
        set_residency_tracking(enabled);
    }
}

/// Reads the latest per-window CPU/GPU residency snapshot published by `app`'s native window host
/// (`None` before first tracked/trimmed snapshot, after GPU teardown/loss, or on `wasm32`).
pub(super) fn window_snapshot(app: &App) -> Option<WindowResidency> {
    let win_id = &Tracked::untracked(&app.window).id;
    crate::windows::handle(win_id).and_then(|h| h.residency())
}

/// Resolves the per-window residency snapshot to attach to `CaptureExport::with_residency`,
/// preferring a freeze-time snapshot when frozen so frozen exports stay consistent.
pub(super) fn export_snapshot(
    app: &App,
    frozen: Option<WindowResidency>,
    is_frozen: bool,
) -> Option<WindowResidency> {
    if is_frozen {
        frozen.or_else(|| window_snapshot(app))
    } else {
        window_snapshot(app)
    }
}

/// Explicit cache-invalidation key for per-window live/frozen perf panel caches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CacheKey {
    /// Warmup phase before the first 1 Hz process sample or initial residency snapshot lands
    /// (tracks `pub_rev` so Frame-1 GPU residency populates immediately).
    Warmup(u64),
    /// Steady-state live capture keyed on the narrow producer revision (`proc_rev` for residency
    /// gauges, `win_rev` for host sub-spans).
    Live(u64),
    /// Frozen capture keyed on `pub_rev` so entering freeze refreshes immediately from the
    /// freeze-time snapshot.
    Frozen(u64),
}

/// Per-window cached residency snapshot keyed on [`CacheKey`] so steady-state live frames refresh
/// at `1 Hz` (`proc_rev`) without 4 Hz `WindowResidency` mutex snapshots or gauge digest churn,
/// while warmup and freeze transitions update immediately.
#[derive(Default)]
pub(super) struct ResidencyCache {
    key: Option<CacheKey>,
    snapshot: Option<WindowResidency>,
}

impl ResidencyCache {
    pub(super) fn clear(&mut self) {
        self.key = None;
        self.snapshot = None;
    }

    pub(super) fn refresh(
        &mut self,
        pub_rev: u64,
        proc_rev: u64,
        app: &App,
        frozen: Option<WindowResidency>,
        is_frozen: bool,
    ) -> Option<WindowResidency> {
        let wants_warmup = !is_frozen
            && (proc_rev == 0 || (cfg!(not(target_arch = "wasm32")) && self.snapshot.is_none()));
        let next_key = if is_frozen {
            CacheKey::Frozen(pub_rev)
        } else if wants_warmup {
            CacheKey::Warmup(pub_rev)
        } else {
            CacheKey::Live(proc_rev)
        };
        if self.key != Some(next_key) {
            self.snapshot = export_snapshot(app, frozen, is_frozen);
            self.key = Some(next_key);
        }
        self.snapshot
    }
}

/// Fixed-capacity stack buffer of optional allocator and residency [`PerfByteGauge`] rows
/// (zero heap allocations).
#[derive(Clone, Copy, Debug)]
pub(super) struct MemoryGauges {
    items: [PerfByteGauge<'static>; 6],
    len: usize,
}

impl MemoryGauges {
    const EMPTY_ITEM: PerfByteGauge<'static> = PerfByteGauge::new("", 0);

    #[inline]
    const fn empty() -> Self {
        Self {
            items: [Self::EMPTY_ITEM; 6],
            len: 0,
        }
    }

    #[inline]
    fn push(&mut self, gauge: PerfByteGauge<'static>) {
        if self.len < self.items.len() {
            self.items[self.len] = gauge;
            self.len += 1;
        }
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[PerfByteGauge<'static>] {
        &self.items[..self.len]
    }

    pub(super) fn digest(&self) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        self.len.hash(&mut h);
        for g in self.as_slice() {
            (g.name, g.bytes, g.detail).hash(&mut h);
        }
        h.finish()
    }
}

/// Combines conditional allocator arena gauges with cleanly domain-separated CPU/GPU residency
/// gauges for [`rune_perf_monitor::ui::PerfAttribution::gauges`].
///
/// Logical GPU bytes (`gpu.logical`, `gpu.evictable`) are explicitly labeled as separate from OS
/// `Private WS` / `RssAnon` / `phys_footprint` and Rust `heapLive`.
pub(super) fn memory_gauges(
    alloc: Option<AllocatorStats>,
    heap_live: Option<i64>,
    residency: Option<WindowResidency>,
) -> MemoryGauges {
    let mut out = MemoryGauges::empty();
    let alloc_g = allocator_gauges(alloc, heap_live);
    for &g in alloc_g.as_slice() {
        out.push(g);
    }
    let Some(res) = residency else {
        return out;
    };
    let gpu = res.gpu_logical_totals();
    let cpu = res.cpu_heap_totals();
    if gpu.allocated_bytes > 0 {
        out.push(
            PerfByteGauge::new("gpu.logical", gpu.allocated_bytes).with_detail(
                "Logical GPU textures & buffers (separate from OS Private WS / RSS / heapLive)",
            ),
        );
    }
    if gpu.evictable_bytes > 0 {
        out.push(
            PerfByteGauge::new("gpu.evictable", gpu.evictable_bytes)
                .with_detail("Reclaimable logical GPU bytes (separate from OS Private WS / RSS)"),
        );
    }
    if cpu.allocated_bytes > 0 {
        out.push(
            PerfByteGauge::new("rune.cpu_atlas", cpu.allocated_bytes)
                .with_detail("Rune CPU glyph & outline shadow (subset of heapLive)"),
        );
    }
    out
}

fn fmt_owner_totals(r: OwnerResidency) -> String {
    format!(
        "alloc {} used {} pinned {} evictable {} inFlight {} ({})",
        format_bytes_gauge(r.allocated_bytes),
        format_bytes_gauge(r.used_bytes),
        format_bytes_gauge(r.pinned_bytes),
        format_bytes_gauge(r.evictable_bytes),
        format_bytes_gauge(r.in_flight_bytes),
        r.allocations,
    )
}

fn write_summary(out: &mut String, res: WindowResidency) -> std::fmt::Result {
    let gpu = res.gpu_logical_totals();
    let cpu = res.cpu_heap_totals();
    write!(
        out,
        "\nresidency (separate from OS Private WS/RSS): epoch {} win {} | gpuLogical: {} | cpuHeap: {}",
        res.device_epoch,
        res.window_id,
        fmt_owner_totals(gpu),
        fmt_owner_totals(cpu),
    )?;
    let mut any_owner = false;
    for (owner, r) in res.iter() {
        if r.allocated_bytes == 0 && r.allocations == 0 {
            continue;
        }
        if !any_owner {
            out.push_str("\nresidencyOwners:");
            any_owner = true;
        }
        write!(
            out,
            "\n  {} [{}]: {}",
            owner.as_str(),
            owner.domain().as_str(),
            fmt_owner_totals(r),
        )?;
    }
    let ledger = residency_ledger_snapshot();
    if ledger.window_count > 1 {
        write!(
            out,
            "\nresidencyLedger ({} windows, {} shared): gpuLogical {} | cpuHeap {}",
            ledger.window_count,
            ledger.shared_handle_count,
            fmt_owner_totals(ledger.gpu_logical),
            fmt_owner_totals(ledger.cpu_heap),
        )?;
    }
    Ok(())
}

/// Appends a privacy-safe, domain-separated per-owner residency breakdown to `CopySummary` output.
pub(super) fn append_summary(out: &mut String, res: Option<WindowResidency>) {
    let Some(res) = res else {
        return;
    };
    if write_summary(out, res).is_err() {
        // Writing to `String` is infallible; ignore unreachable fmt error.
    }
}
