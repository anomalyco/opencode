//! Per-window and process-wide CPU/GPU resource residency ledger integration (`rune#4987`).
//!
//! - Zero steady-state overhead invariant: [`rune::render::set_residency_tracking`] stays `false`
//!   whenever zero perf panels hold an active sampling lease, keeping drawn frames on Rune's
//!   single relaxed `AtomicBool` fast path.
//! - Domain separation invariant: [`rune::render::MemoryDomain::GpuLogical`] bytes (logical GPU
//!   textures and buffers) are strictly separated from OS `Private WS` / `RssAnon` /
//!   `phys_footprint` and Rust `heapLive` (`memory.breakdown`), and never double-count
//!   `app.office.shared_surfaces` (host Mach IOSurface receiver table).
//! - Atomic pair invariant: export (`memory.residency` + `memory.residency.layerPools`) and
//!   `CopySummary` read one [`ResidencySample`] from `WindowHandle::residency_sample` (owner
//!   totals and the optional `LayerSurfaces` breakdown from the same walk), and a frozen panel
//!   keeps that pair as one unit. Pool detail is never taken from another publication.
//! - Opt-in detail invariant: [`DetailLease`] sets `ResidencyDetail::LayerPools` on a window only
//!   while its panel holds an active sampling lease, and `ResidencyDetail::Owners` again on pause,
//!   hide, freeze, close, and drop, so other windows and untracked frames do no pool work.

use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};

use rune::render::residency::{
    LayerSurfaceClass, LayerSurfacePools, ResidencyDetail, ResidencySample,
};
use rune::render::{
    OwnerResidency, WindowResidency, residency_ledger_snapshot, set_residency_tracking,
};
use rune::{Tracked, WindowHandle};
use rune_perf_monitor::ui::{PerfByteGauge, format_bytes_gauge};

use super::process::{AllocatorStats, allocator_gauges};
use super::{PERF, PanelMode, perf_slot};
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

fn window_handle(app: &App) -> Option<WindowHandle> {
    crate::windows::handle(&Tracked::untracked(&app.window).id)
}

/// Reads the latest residency publication of `app`'s native window host as one pair: owner totals
/// and the optional `LayerSurfaces` breakdown from the same walk, under one lock
/// (`None` before the first tracked/trimmed publication, after GPU teardown/loss, or on `wasm32`).
pub(super) fn window_snapshot(app: &App) -> Option<ResidencySample> {
    window_handle(app).and_then(|h| h.residency_sample())
}

/// Owner totals only, for the 1 Hz panel gauges (never copies the pool breakdown).
fn window_owners(app: &App) -> Option<WindowResidency> {
    window_handle(app).and_then(|h| h.residency())
}

/// Resolves the residency pair for `memory.residency` and `CopySummary`. When frozen it prefers
/// the freeze-time pair as a whole; it never mixes a frozen owner snapshot with live pool detail.
pub(super) fn export_snapshot(
    app: &App,
    frozen: Option<&ResidencySample>,
    is_frozen: bool,
) -> Option<ResidencySample> {
    if is_frozen {
        frozen.copied().or_else(|| window_snapshot(app))
    } else {
        window_snapshot(app)
    }
}

/// Explicit per-window state machine for upstream `WindowHandle::set_residency_detail`.
#[derive(Default)]
pub(super) enum DetailLease {
    /// `ResidencyDetail::Owners` (upstream default): publications walk owner totals only.
    #[default]
    Owners,
    /// `ResidencyDetail::LayerPools` is set on this handle while the panel holds a sampling lease.
    LayerPools(WindowHandle),
}

pub(super) enum DetailEvent {
    /// The panel holds an active sampling lease on the window behind this handle.
    Leased(WindowHandle),
    /// The panel paused, hid, froze, closed, or dropped its lease.
    Released,
}

/// `set_residency_detail` call for the caller to run.
#[must_use]
pub(super) struct DetailEffect(WindowHandle, ResidencyDetail);

impl DetailEffect {
    pub(super) fn run(self) {
        self.0.set_residency_detail(self.1);
    }
}

pub(super) fn step_detail(state: &mut DetailLease, event: DetailEvent) -> Option<DetailEffect> {
    match (std::mem::take(state), event) {
        (DetailLease::Owners, DetailEvent::Leased(h)) => {
            *state = DetailLease::LayerPools(h.clone());
            Some(DetailEffect(h, ResidencyDetail::LayerPools))
        }
        (DetailLease::LayerPools(h), DetailEvent::Released) => {
            Some(DetailEffect(h, ResidencyDetail::Owners))
        }
        (held, _) => {
            *state = held;
            None
        }
    }
}

impl DetailLease {
    #[inline]
    pub(super) fn is_held(&self) -> bool {
        matches!(self, Self::LayerPools(_))
    }
}

/// Opts `app`'s window into upstream `ResidencyDetail::LayerPools` exactly while its panel holds
/// an active sampling lease, and back to `ResidencyDetail::Owners` once it does not. Call after
/// every lease transition (open, pause, hide, freeze/resume, close). Idle cost: one slot read.
pub(super) fn sync_detail(app: &mut App) {
    let Some(slot) = perf_slot(app) else { return };
    let want = slot.mode != PanelMode::Seeded && slot.state.has_active_lease();
    if want == slot.detail.is_held() {
        return;
    }
    let event = if want {
        match window_handle(app) {
            Some(h) => DetailEvent::Leased(h),
            None => return,
        }
    } else {
        DetailEvent::Released
    };
    let effect = app.kernel.slots.try_get_mut(&PERF).and_then(|s| step_detail(&mut s.detail, event));
    if let Some(effect) = effect {
        effect.run();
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
        frozen: Option<&ResidencySample>,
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
            self.snapshot = match frozen.filter(|_| is_frozen) {
                Some(pair) => Some(pair.residency()),
                None => window_owners(app),
            };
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

/// `LayerSurfaces` classes from the same walk as the owners above: non-zero classes only, or
/// `none resident` for a measured all-zero breakdown.
fn write_pools_summary(out: &mut String, pools: &LayerSurfacePools) -> std::fmt::Result {
    if pools.is_empty() {
        out.push_str("\nresidencyLayerPools: none resident");
        return Ok(());
    }
    out.push_str("\nresidencyLayerPools:");
    for (class, r) in pools.iter().filter(|(_, r)| *r != OwnerResidency::ZERO) {
        write!(out, "\n  {}: {}", class.as_str(), fmt_owner_totals(r))?;
    }
    Ok(())
}

/// Appends a privacy-safe, domain-separated per-owner residency breakdown to `CopySummary` output,
/// with the `LayerSurfaces` classes when the same sample carries them (left out when it does not).
pub(super) fn append_summary(out: &mut String, res: Option<ResidencySample>) {
    let Some(sample) = res else {
        return;
    };
    let written = write_summary(out, sample.residency())
        .and_then(|()| sample.layer_pools().map_or(Ok(()), |p| write_pools_summary(out, &p)));
    if written.is_err() {
        // Writing to `String` is infallible; ignore unreachable fmt error.
    }
}

/// Writes `"layerPools": { "<class>": { allocated, used, pinned, evictable, inFlight, allocations } }`
/// with the counter keys of `rune-perf-monitor`'s `memory.residency.owners` rows. Zero classes are
/// left out, so a measured all-zero breakdown writes `{}`.
fn write_layer_pools(out: &mut Vec<u8>, pools: &LayerSurfacePools) -> std::io::Result<()> {
    use std::io::Write as _;
    out.extend_from_slice(b",\n      \"layerPools\": {");
    let rows = pools.iter().filter(|(_, r)| *r != OwnerResidency::ZERO);
    for (i, (class, r)) in rows.enumerate() {
        out.extend_from_slice(if i == 0 { b"\n        \"" } else { b",\n        \"" });
        write!(
            out,
            "{}\": {{ \"allocated\": {}, \"used\": {}, \"pinned\": {}, \"evictable\": {}, \"inFlight\": {}, \"allocations\": {} }}",
            class.as_str(),
            r.allocated_bytes,
            r.used_bytes,
            r.pinned_bytes,
            r.evictable_bytes,
            r.in_flight_bytes,
            r.allocations,
        )?;
    }
    out.extend_from_slice(if pools.is_empty() { b"}" } else { b"\n      }" });
    Ok(())
}

/// Splices `layerPools` into the `memory.residency` object written by
/// `CaptureExport::write_json` (its last member is `owners`, closed by `\n    }`). `None`, or an
/// export without `memory.residency`, leaves `buf` byte-for-byte unchanged.
pub(super) fn splice_layer_pools(buf: &mut Vec<u8>, pools: Option<&LayerSurfacePools>) {
    const KEY: &[u8] = b"\n    \"residency\": {";
    const CLOSE: &[u8] = b"\n    }";
    let Some(pools) = pools else { return };
    let Some(start) = buf.windows(KEY.len()).position(|w| w == KEY) else { return };
    let body = start + KEY.len();
    let Some(close) = buf[body..].windows(CLOSE.len()).position(|w| w == CLOSE) else { return };
    let at = body + close;
    let mut rows = Vec::with_capacity(32 + 112 * LayerSurfaceClass::COUNT);
    if write_layer_pools(&mut rows, pools).is_err() {
        return;
    }
    let tail = buf.split_off(at);
    buf.extend_from_slice(&rows);
    buf.extend_from_slice(&tail);
}
