//! Desktop host adapter for `opencode-feature-workspace-tools::rune_mcp`
//! (`features/workspace-tools`).
//!
//! On split `wasm32` builds (`all(target_arch = "wasm32", rune_wasm_split)`), `RuneMcpHost`,
//! `plugin_host::native::app_control`, `WindowMcp`, `RuneMcpHub`, `ClientMcp`, and the sync/poll
//! machinery sit behind `#[rune::split("rune_mcp")]` in [`split`].

// `deny` instead of `forbid`: `split` expands `#[rune::split]` with `#[allow(unsafe_code)]` under
// `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod split;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub use opencode_feature_workspace_tools::rune_mcp::*;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_workspace_tools::rune_mcp::{RoutedCall, WindowMcp};

use rune::{Tx, Waker};

use crate::App;

/// Lightweight eager shim for `rune_mcp::tools` on split `wasm32`: reads the plugin tool
/// generation counter directly without loading `rune_mcp`, and keeps `catalog()` empty until the
/// chunk initializes (only compiled with `perf-monitor`).
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub mod tools {
    #[cfg(feature = "perf-monitor")]
    pub fn catalog() -> std::sync::Arc<[opencode_kit::client_mcp::McpTool]> {
        super::split::tools_catalog()
    }

    #[inline]
    pub fn generation() -> u64 {
        crate::plugin_host::mcp_tools_generation()
    }
}

/// Binds desktop's MCP tool catalog and generation counter once per process.
pub fn init() {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        split::init_impl();
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) static RUNE_MCP: opencode_kernel::Slot<WindowMcp> = opencode_kernel::Slot::new();

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) static RUNE_MCP: opencode_kernel::Slot<()> = opencode_kernel::Slot::new();

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
static WINDOW_MCP: opencode_kernel::Slot<WindowMcp> = opencode_kernel::Slot::new();

#[inline]
fn window_mcp_slot() -> &'static opencode_kernel::Slot<WindowMcp> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        &RUNE_MCP
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        &WINDOW_MCP
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SyncInputs {
    mcp: u64,
    source: (u64, u64),
    checkout: u64,
    tools_gen: u64,
    route: u64,
    default_dir: u64,
    tabs: u64,
    sessions: (u64, u64),
    running: (u64, u64),
    inboxes: (u64, u64),
    pending: (u64, u64),
    launch: (u64, u64),
    busy_live: bool,
    signed_out: bool,
    force_enabled: bool,
    stage: bool,
}

/// Per-window explicit timer-arming state for in-flight plugin MCP call timeouts so sibling
/// windows never suppress each other's wake deadlines.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum McpWake {
    #[default]
    Idle,
    Armed(rune::time::Instant),
    /// Cleared without `&mut Tx`; the next `Tx`-capable poll cancels `MCP_CALL_WAKE_KEY`.
    NeedsCancel,
}

impl SyncInputs {
    #[inline]
    fn sessions_only_diff(self, other: Self) -> bool {
        self.sessions != other.sessions && Self { sessions: other.sessions, ..self } == other
    }
}

const SYNC_DEFER_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7275_6e65_6d63_7030);
const SYNC_DEFER_DELAY_SECS: f64 = 0.016;
const SYNC_DEFER_MAX_WAIT_SECS: f64 = 0.064;
const SYNC_SESSIONS_DELAY_SECS: f64 = 0.500;
const SYNC_SESSIONS_MAX_WAIT_SECS: f64 = 2.0;
const SYNC_DEFER_EPS_SECS: f64 = 1e-4;

#[derive(Clone, Copy)]
enum SyncUrgency {
    Routing,
    SessionsOnly,
}

impl SyncUrgency {
    #[inline]
    const fn bounds(self) -> (f64, f64) {
        match self {
            Self::Routing => (SYNC_DEFER_DELAY_SECS, SYNC_DEFER_MAX_WAIT_SECS),
            Self::SessionsOnly => (SYNC_SESSIONS_DELAY_SECS, SYNC_SESSIONS_MAX_WAIT_SECS),
        }
    }
}

/// Explicit state machine deferring non-call, post-initial `run_sync_window` off active input,
/// drag, and busy frames (`16 ms` step / `64 ms` cap for routing changes; `500 ms` throttle /
/// `2 s` cap when only `sessions` lineage changed), flushing immediately on MCP call arrival, on
/// a quiet frame once due, or once the hard cap expires.
#[derive(Clone, Copy, Default, PartialEq)]
enum SyncDefer {
    #[default]
    Idle,
    Deferred { first: f64, due: f64 },
}

impl SyncDefer {
    #[inline]
    fn is_due(self, now: f64) -> bool {
        matches!(self, Self::Deferred { due, .. } if !now.is_finite() || now + SYNC_DEFER_EPS_SECS >= due)
    }

    #[inline]
    fn is_capped(self, now: f64, max_wait: f64) -> bool {
        matches!(
            self,
            Self::Deferred { first, .. }
                if !now.is_finite() || now + SYNC_DEFER_EPS_SECS >= first.min(now) + max_wait
        )
    }
}

enum SyncDeferEvent {
    Defer { now: f64, urgency: SyncUrgency },
    Synced,
}

enum SyncDeferEffect { None, Arm(f64), Cancel }

fn step_sync_defer(state: &mut SyncDefer, event: SyncDeferEvent) -> SyncDeferEffect {
    match (*state, event) {
        (SyncDefer::Idle, SyncDeferEvent::Synced) => SyncDeferEffect::None,
        (SyncDefer::Deferred { .. }, SyncDeferEvent::Synced) => {
            *state = SyncDefer::Idle;
            SyncDeferEffect::Cancel
        }
        (cur, SyncDeferEvent::Defer { now, .. }) if !now.is_finite() => {
            *state = SyncDefer::Idle;
            if matches!(cur, SyncDefer::Deferred { .. }) {
                SyncDeferEffect::Cancel
            } else {
                SyncDeferEffect::None
            }
        }
        (SyncDefer::Idle, SyncDeferEvent::Defer { now, urgency }) => {
            let due = now + urgency.bounds().0;
            *state = SyncDefer::Deferred { first: now, due };
            SyncDeferEffect::Arm(due)
        }
        (SyncDefer::Deferred { first, due }, SyncDeferEvent::Defer { now, urgency }) => {
            let (delay, max_wait) = urgency.bounds();
            let origin = first.min(now);
            let hard_cap = origin + max_wait;
            if now + SYNC_DEFER_EPS_SECS >= hard_cap {
                *state = SyncDefer::Idle;
                return SyncDeferEffect::Cancel;
            }
            let next_due = (now + delay).min(hard_cap);
            if due > now + SYNC_DEFER_EPS_SECS && due <= next_due + SYNC_DEFER_EPS_SECS {
                *state = SyncDefer::Deferred { first: origin, due };
                SyncDeferEffect::None
            } else {
                *state = SyncDefer::Deferred {
                    first: origin,
                    due: next_due,
                };
                SyncDeferEffect::Arm(next_due)
            }
        }
    }
}

fn apply_sync_defer(slot: &SyncStamp, event: SyncDeferEvent, tx: &mut Tx) {
    let mut state = slot.sync_defer.get();
    let effect = step_sync_defer(&mut state, event);
    slot.sync_defer.set(state);
    match effect {
        SyncDeferEffect::None => {}
        SyncDeferEffect::Arm(due) => tx.wake_at_key(SYNC_DEFER_WAKE_KEY, due),
        SyncDeferEffect::Cancel => tx.cancel_wake(SYNC_DEFER_WAKE_KEY),
    }
}

const GRACE_SWEEP_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7275_6e65_6d63_7032);
const GRACE_WAKE_EPS_SECS: f64 = 1e-3;

/// Explicit state machine arming a keyed wake at the earliest `rune_mcp` leave-grace expiry so
/// departed folder WebSockets are swept after 10 s even when no further tab switch occurs.
#[derive(Clone, Copy, Default, PartialEq)]
enum GraceWake {
    #[default]
    Idle,
    Armed {
        due_clock: f64,
    },
}

enum GraceWakeEvent {
    Sync {
        now: f64,
        now_inst: rune::time::Instant,
        next_due: Option<rune::time::Instant>,
    },
    Clear,
}

enum GraceWakeEffect {
    None,
    Arm(f64),
    Cancel,
}

fn step_grace_wake(state: &mut GraceWake, event: GraceWakeEvent) -> GraceWakeEffect {
    match (*state, event) {
        (GraceWake::Idle, GraceWakeEvent::Clear | GraceWakeEvent::Sync { next_due: None, .. }) => {
            GraceWakeEffect::None
        }
        (GraceWake::Armed { .. }, GraceWakeEvent::Clear | GraceWakeEvent::Sync { next_due: None, .. }) => {
            *state = GraceWake::Idle;
            GraceWakeEffect::Cancel
        }
        (GraceWake::Armed { due_clock: prev }, GraceWakeEvent::Sync { now, now_inst, next_due: Some(at) }) => {
            let rem = at.saturating_duration_since(now_inst).as_secs_f64().max(GRACE_WAKE_EPS_SECS);
            let due_clock = now + rem;
            if prev > now + 1e-4 && (prev - due_clock).abs() <= GRACE_WAKE_EPS_SECS {
                return GraceWakeEffect::None;
            }
            *state = GraceWake::Armed { due_clock };
            GraceWakeEffect::Arm(due_clock)
        }
        (GraceWake::Idle, GraceWakeEvent::Sync { now, now_inst, next_due: Some(at) }) => {
            let rem = at.saturating_duration_since(now_inst).as_secs_f64().max(GRACE_WAKE_EPS_SECS);
            let due_clock = now + rem;
            *state = GraceWake::Armed { due_clock };
            GraceWakeEffect::Arm(due_clock)
        }
    }
}

fn apply_grace_wake(slot: &SyncStamp, event: GraceWakeEvent, tx: &mut Tx) {
    let mut state = slot.grace_wake.get();
    let effect = step_grace_wake(&mut state, event);
    slot.grace_wake.set(state);
    match effect {
        GraceWakeEffect::None => {}
        GraceWakeEffect::Arm(due) => tx.wake_at_key(GRACE_SWEEP_WAKE_KEY, due),
        GraceWakeEffect::Cancel => tx.cancel_wake(GRACE_SWEEP_WAKE_KEY),
    }
}

fn sync_grace_wake(s: &App, now: f64, tx: &mut Tx) {
    let has_grace = opencode_feature_workspace_tools::rune_mcp::has_idle_grace(s);
    let Some(slot) = sync_stamp(s) else {
        if has_grace {
            let now_inst = rune::time::Instant::now();
            if let Some(due) = opencode_feature_workspace_tools::rune_mcp::sweep_expired_grace(s, now_inst) {
                let rem = due.saturating_duration_since(now_inst).as_secs_f64().max(GRACE_WAKE_EPS_SECS);
                tx.wake_at_key(GRACE_SWEEP_WAKE_KEY, now + rem);
            }
        }
        return;
    };
    if !has_grace && matches!(slot.grace_wake.get(), GraceWake::Idle) {
        return;
    }
    let now_inst = rune::time::Instant::now();
    let next_due = has_grace
        .then(|| opencode_feature_workspace_tools::rune_mcp::sweep_expired_grace(s, now_inst))
        .flatten();
    apply_grace_wake(slot, GraceWakeEvent::Sync { now, now_inst, next_due }, tx);
}

fn on_rest_impl(s: &App, tx: &mut Tx) {
    let (rested, still_has_grace) = if s.kernel.slots.try_untracked(window_mcp_slot()).is_some() {
        let rested = opencode_feature_workspace_tools::rune_mcp::drop_idle_grace(s);
        (rested, opencode_feature_workspace_tools::rune_mcp::has_idle_grace(s))
    } else {
        (false, false)
    };
    if let Some(slot) = sync_stamp(s) {
        if rested {
            slot.is_rested.set(true);
        }
        if !still_has_grace {
            apply_grace_wake(slot, GraceWakeEvent::Clear, tx);
        }
    }
}

/// Marks this window as resting, drops idle leave-grace `client-mcp` connections once all
/// registered windows are resting, and cancels the armed grace-sweep wake if none remain.
pub(crate) fn on_rest(s: &App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        on_rest_impl(s, tx);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        split::on_rest(s, tx);
    }
    flush_mcp_wake_cancel(s, tx);
}

fn on_active_impl(s: &App) {
    let Some(slot) = sync_stamp(s) else {
        return;
    };
    if !slot.is_rested.replace(false) {
        return;
    }
    if s.kernel.slots.try_untracked(window_mcp_slot()).is_some() {
        opencode_feature_workspace_tools::rune_mcp::mark_window_active(s);
    }
}

/// Clears this window's resting state on real resume/activity (single `Cell<bool>` check when
/// already active; not called on pure timer wakes such as a 10 s `GraceWake` sweep).
pub(crate) fn on_active(s: &App) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        on_active_impl(s);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        split::on_active(s);
    }
}

#[derive(Default)]
struct SyncStamp {
    sync: std::cell::Cell<Option<SyncInputs>>,
    held_call: std::cell::RefCell<Option<RoutedCall>>,
    sync_defer: std::cell::Cell<SyncDefer>,
    grace_wake: std::cell::Cell<GraceWake>,
    is_rested: std::cell::Cell<bool>,
}

#[derive(Default)]
pub(crate) struct PollStamp {
    mcp_wake: std::cell::Cell<McpWake>,
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    inner: SyncStamp,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pending_waker: std::cell::RefCell<Option<Waker>>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    closed: std::cell::Cell<bool>,
}

pub(crate) static RUNE_MCP_STAMP: opencode_kernel::Slot<PollStamp> = opencode_kernel::Slot::new();

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
static SYNC_STAMP: opencode_kernel::Slot<SyncStamp> = opencode_kernel::Slot::new();

#[inline]
fn sync_stamp(s: &App) -> Option<&SyncStamp> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        s.kernel.slots.try_untracked(&RUNE_MCP_STAMP).map(|slot| &slot.inner)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        s.kernel.slots.try_untracked(&SYNC_STAMP)
    }
}

#[inline]
fn ensure_slots(s: &mut App) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let _window = s.kernel.slots.get_or_default_untracked(&WINDOW_MCP);
        let _stamp = s.kernel.slots.get_or_default_untracked(&SYNC_STAMP);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        let _app = s;
    }
}

fn background_busy_ready(s: &App) -> bool {
    !crate::reconnect::down(s) && rune::Tracked::untracked(&s.stops).active_sync.synced()
}

fn sync_inputs(s: &App) -> SyncInputs {
    use rune::Tracked;
    let slots = &s.kernel.slots;
    let mcp_slot = window_mcp_slot();
    SyncInputs {
        mcp: slots.version(mcp_slot),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        checkout: s.checkout.version(),
        tools_gen: opencode_feature_workspace_tools::rune_mcp::tools::generation(),
        route: Tracked::version(&s.route),
        default_dir: Tracked::version(&s.default_dir),
        tabs: Tracked::version(&s.tabs),
        sessions: crate::session_cost::sessions_lineage_version(s),
        running: (Tracked::id(&s.running), Tracked::version(&s.running)),
        inboxes: (Tracked::id(&s.inboxes), Tracked::version(&s.inboxes)),
        pending: (Tracked::id(&s.pending), Tracked::version(&s.pending)),
        launch: (Tracked::id(&s.launch), Tracked::version(&s.launch)),
        busy_live: background_busy_ready(s),
        signed_out: crate::servers::runtime::signed_out(s.checkout.active_untracked()),
        force_enabled: slots.untracked(mcp_slot).force_enabled(),
        stage: s.fixture_run.stage.is_some(),
    }
}

fn is_deferring_route_sync(s: &App) -> bool {
    crate::session::meta::open::is_route_side_effects_armed(s)
}

fn run_sync_window(s: &App) {
    opencode_feature_workspace_tools::rune_mcp::sync_window(s);
    // Capture post-sync inputs strictly before executing any incoming MCP tool call so
    // `sync_window`'s own normalizations are cached while any state mutation triggered by an
    // executed MCP tool call (`dormant::wake_owners`, `NewDraft`, `OpenDraft`, `RunCommand`)
    // misses next poll.
    let after = sync_inputs(s);
    if let Some(cell) = sync_stamp(s) {
        cell.sync.set(Some(after));
    }
}

/// Unique even ASCII `WakeKey` (`b"runemcp4"`, LSB `0`) for in-flight plugin MCP call timeouts
/// (distinct from `SYNC_DEFER_WAKE_KEY` `runemcp0`, `GRACE_SWEEP_WAKE_KEY` `runemcp2`, and
/// `RUNE_MCP_WAKE_KEY` `rune_mcp`).
const MCP_CALL_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7275_6e65_6d63_7034);

/// Marks this window's armed plugin MCP timeout wake as needing cancellation so the next
/// `Tx`-capable poll cancels `MCP_CALL_WAKE_KEY` without losing the cancel when called
/// without `&mut Tx`.
pub(crate) fn reset_mcp_wake(app: &App) {
    if let Some(slot) = app.kernel.slots.try_untracked(&RUNE_MCP_STAMP)
        && matches!(slot.mcp_wake.get(), McpWake::Armed(_))
    {
        slot.mcp_wake.set(McpWake::NeedsCancel);
    }
}

fn has_pending_mcp_cancel(app: &App) -> bool {
    app.kernel
        .slots
        .try_untracked(&RUNE_MCP_STAMP)
        .is_some_and(|slot| matches!(slot.mcp_wake.get(), McpWake::NeedsCancel))
}

fn flush_mcp_wake_cancel(app: &App, tx: &mut Tx) {
    if let Some(slot) = app.kernel.slots.try_untracked(&RUNE_MCP_STAMP)
        && matches!(slot.mcp_wake.get(), McpWake::NeedsCancel)
    {
        slot.mcp_wake.set(McpWake::Idle);
        tx.cancel_wake(MCP_CALL_WAKE_KEY);
    }
}

/// Steps this window's per-window plugin MCP timeout wake state against `next` and schedules
/// `tx.wake_after_key` on `MCP_CALL_WAKE_KEY` once per deadline without cross-window interference.
pub(crate) fn sync_mcp_wake(
    app: &App,
    now: rune::time::Instant,
    next: Option<rune::time::Instant>,
    tx: &mut Tx,
) {
    let Some(slot) = app.kernel.slots.try_untracked(&RUNE_MCP_STAMP) else {
        match next {
            Some(at) => tx.wake_after_key(MCP_CALL_WAKE_KEY, at.saturating_duration_since(now)),
            None => tx.cancel_wake(MCP_CALL_WAKE_KEY),
        }
        return;
    };
    match (slot.mcp_wake.get(), next) {
        (McpWake::Idle, None) => {}
        (McpWake::Armed(_) | McpWake::NeedsCancel, None) => {
            slot.mcp_wake.set(McpWake::Idle);
            tx.cancel_wake(MCP_CALL_WAKE_KEY);
        }
        (McpWake::Armed(prev), Some(at)) if prev > now && prev == at => {}
        (_, Some(at)) => {
            slot.mcp_wake.set(McpWake::Armed(at));
            tx.wake_after_key(MCP_CALL_WAKE_KEY, at.saturating_duration_since(now));
        }
    }
}

fn has_pending_mail_impl(s: &App) -> bool {
    opencode_feature_workspace_tools::rune_mcp::has_pending_mail(s)
        || sync_stamp(s).is_some_and(|c| c.held_call.borrow().is_some())
}

/// Lock-free O(1) check for whether `rune_mcp` has a buffered or queued incoming MCP call.
#[inline]
pub(crate) fn has_pending_mail(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        has_pending_mail_impl(s)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        split::has_pending_mail(s)
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn has_idle_grace_impl(s: &App) -> bool {
    opencode_feature_workspace_tools::rune_mcp::has_idle_grace(s)
}

/// Lock-free O(1) check for whether any departed `client-mcp` connection is currently in leave grace.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub fn has_idle_grace(s: &App) -> bool {
    split::has_idle_grace(s)
}

fn next_defer_due_impl(s: &App) -> Option<f64> {
    let slot = sync_stamp(s)?;
    let defer = match slot.sync_defer.get() {
        SyncDefer::Idle => None,
        SyncDefer::Deferred { due, .. } => Some(due),
    };
    let grace = match slot.grace_wake.get() {
        GraceWake::Idle => None,
        GraceWake::Armed { due_clock } => Some(due_clock),
    };
    match (defer, grace) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

/// Earliest armed `SyncDefer` or `GraceWake` deadline (`f64` window clock), if any.
#[inline]
pub(crate) fn next_defer_due(s: &App) -> Option<f64> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        next_defer_due_impl(s)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        split::next_defer_due(s)
    }
}

fn is_quiet_settled_impl(s: &App, now: f64, full_mode: bool, input_waiting: bool) -> bool {
    let Some(slot) = sync_stamp(s) else {
        return false;
    };
    if slot.held_call.borrow().is_some() {
        return false;
    }
    let has_grace = opencode_feature_workspace_tools::rune_mcp::has_idle_grace(s);
    match slot.grace_wake.get() {
        GraceWake::Idle if has_grace => return false,
        GraceWake::Armed { due_clock } if !has_grace || now + 1e-4 >= due_clock => return false,
        _ => {}
    }
    if rune::Tracked::untracked(&s.plugins).mcp_calls.borrow().is_empty() {
        reset_mcp_wake(s);
        if has_pending_mcp_cancel(s) {
            return false;
        }
    } else {
        return false;
    }
    if opencode_feature_workspace_tools::rune_mcp::has_pending_mail(s)
        && let Some(call) = opencode_feature_workspace_tools::rune_mcp::try_recv_call(s)
    {
        *slot.held_call.borrow_mut() = Some(call);
        return false;
    }
    if !is_deferring_route_sync(s) {
        let defer_state = slot.sync_defer.get();
        if defer_state.is_due(now) {
            return false;
        }
        let inputs = sync_inputs(s);
        let prev = slot.sync.get();
        if prev != Some(inputs) {
            let routing_changed =
                prev.is_none_or(|p| p.route != inputs.route || p.tabs != inputs.tabs);
            let sessions_only = prev.is_some_and(|p| p.sessions_only_diff(inputs));
            let routing_window = matches!(
                defer_state,
                SyncDefer::Deferred { due, .. }
                    if !defer_state.is_capped(now, SYNC_DEFER_MAX_WAIT_SECS)
                        && due <= now + SYNC_DEFER_DELAY_SECS + SYNC_DEFER_EPS_SECS
            );
            // Runs outside `PollModeGuard`, so busy-frame (`CURRENT_FRAME_CHANGED` /
            // `PollMode::{Drag, SameFrame}`) deferral is evaluated inside `poll`.
            let still_deferred = prev.is_some()
                && crate::tick::can_throttle(s)
                && ((sessions_only && matches!(defer_state, SyncDefer::Deferred { .. }))
                    || (input_waiting && routing_window));
            if !still_deferred && (full_mode || routing_changed) {
                return false;
            }
        }
    }
    true
}

/// O(1) quiet-settled predicate for `workspace_tools.rune_mcp` (`SKIP_RUNE_MCP_QUIET`): returns
/// `true` when zero routed MCP calls are buffered or queued on `WindowMcp::rx` (gated by its
/// lock-free `AtomicBool` mail flag), zero in-flight plugin MCP calls need timeout expiration
/// (resetting this window's `McpWake` on empty), no bounded sync defer has come due, and either
/// route sync is deferred or `sync_inputs` needs no immediate `sync_window` pass for this tick
/// mode.
pub(crate) fn is_quiet_settled(s: &App, now: f64, full_mode: bool, input_waiting: bool) -> bool {
    let settled = {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            is_quiet_settled_impl(s, now, full_mode, input_waiting)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            split::is_quiet_settled(s, now, full_mode, input_waiting)
        }
    };
    settled && !has_pending_mcp_cancel(s)
}

fn poll_impl(s: &mut App, tx: &mut Tx) -> bool {
    let now = *s.clock;
    let held = sync_stamp(s).and_then(|c| c.held_call.borrow_mut().take());
    let first = held.or_else(|| opencode_feature_workspace_tools::rune_mcp::try_recv_call(s));
    if first.is_some() {
        on_active_impl(s);
    }
    if !is_deferring_route_sync(s) || first.is_some() {
        let inputs = sync_inputs(s);
        let (prev, defer_state) = sync_stamp(s)
            .map_or((None, SyncDefer::Idle), |c| (c.sync.get(), c.sync_defer.get()));
        if prev != Some(inputs) {
            let routing_changed =
                prev.is_none_or(|p| p.route != inputs.route || p.tabs != inputs.tabs);
            let sessions_only = prev.is_some_and(|p| p.sessions_only_diff(inputs));
            let urgency = if sessions_only {
                SyncUrgency::SessionsOnly
            } else {
                SyncUrgency::Routing
            };
            let defer_due = defer_state.is_due(now);
            let defer_capped =
                !now.is_finite() || defer_state.is_capped(now, urgency.bounds().1);
            let wants_sync =
                first.is_some() || routing_changed || defer_due || crate::tick::is_full_poll_mode();
            let busy_frame = tx.input_waiting()
                || tx.is_app_dragging()
                || tx.pressing()
                || crate::tick::is_resize_dragging(s)
                || crate::tick::is_current_frame_actively_busy()
                || (sessions_only && crate::tick::is_persist_frame_busy());
            let defer_sync = wants_sync
                && first.is_none()
                && prev.is_some()
                && crate::tick::can_throttle(s)
                && !defer_capped
                && (busy_frame || (sessions_only && !defer_due));
            if defer_sync {
                if let Some(slot) = sync_stamp(s) {
                    apply_sync_defer(slot, SyncDeferEvent::Defer { now, urgency }, tx);
                }
            } else if wants_sync {
                run_sync_window(s);
                if let Some(slot) = sync_stamp(s) {
                    apply_sync_defer(slot, SyncDeferEvent::Synced, tx);
                }
            }
        } else if let Some(slot) = sync_stamp(s) {
            apply_sync_defer(slot, SyncDeferEvent::Synced, tx);
        }
    } else if let Some(slot) = sync_stamp(s) {
        apply_sync_defer(slot, SyncDeferEvent::Synced, tx);
    }
    sync_grace_wake(s, now, tx);
    opencode_feature_workspace_tools::rune_mcp::finish_poll_calls(s, first, tx)
}

/// Syncs MCP folder attachments and drains incoming routed calls. During `RapidRepeat` tab
/// switching, `sync_window` defers while `PENDING_SIDE_EFFECTS` is armed; recovery relies on
/// `tabs.navigation` (`INGEST_HYDRATE`) disarming `PENDING_SIDE_EFFECTS` on settle/cancel and the
/// still-stale `RUNE_MCP_STAMP` route version re-triggering `sync_window` in `REACT_PANELS`.
/// On active input/drag or busy (`is_current_frame_actively_busy()`) frames when throttling is
/// enabled, post-initial non-call `run_sync_window` defers in `16 ms` steps up to a `64 ms` hard
/// cap (`SyncDefer`) and flushes on the first quiet due wake (including `PollMode::Quiet` wakes
/// with zero state changes); during `PollMode::{Quiet, Drag, SameFrame}` without a route or
/// tab-strip change or due defer, `sync_window` waits for the next `PollMode::Full` tick. Initial
/// syncs (`prev.is_none()`), unthrottled/headless ticks, and routed MCP calls (`0 ms` latency)
/// always run immediately, flushing any deferred window sync before executing a call.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let changed = {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            poll_impl(s, tx)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            split::poll(s, tx)
        }
    };
    flush_mcp_wake_cancel(s, tx);
    changed
}

fn setup_rune_mcp_impl(s: &mut App, waker: Waker) {
    ensure_slots(s);
    split::init_impl();
    opencode_feature_workspace_tools::rune_mcp::setup_rune_mcp(s, waker);
    if let Some(cell) = sync_stamp(s) {
        cell.sync.set(None);
        cell.sync_defer.set(SyncDefer::Idle);
        cell.grace_wake.set(GraceWake::Idle);
        cell.is_rested.set(false);
    }
}

fn close_rune_mcp_impl(s: &mut App) {
    opencode_feature_workspace_tools::rune_mcp::close_rune_mcp(s);
    reset_mcp_wake(s);
    if let Some(cell) = sync_stamp(s) {
        cell.sync.set(None);
        cell.sync_defer.set(SyncDefer::Idle);
        cell.grace_wake.set(GraceWake::Idle);
        cell.is_rested.set(false);
        drop(cell.held_call.borrow_mut().take());
    }
}

impl App {
    pub fn setup_rune_mcp(&mut self, waker: Waker) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            setup_rune_mcp_impl(self, waker);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            split::setup(self, waker);
        }
    }

    pub fn close_rune_mcp(&mut self) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            close_rune_mcp_impl(self);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            split::close(self);
        }
    }
}
