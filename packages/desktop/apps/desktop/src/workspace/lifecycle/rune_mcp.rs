//! Desktop host adapter for `opencode-feature-workspace-tools::rune_mcp`
//! (`features/workspace-tools`).

pub use opencode_feature_workspace_tools::rune_mcp::*;

use std::sync::{Arc, Mutex};

use opencode_kit::client::Server;
use opencode_kit::client_mcp::{McpCall, McpTool};
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::{Tx, Waker};

use crate::{App, Route, Source};

/// The host's own tools (knobs, settings) ahead of the plugins', so a window without a woken
/// plugin still serves them. Cached by plugin tool generation so `reconcile_locked` shares one
/// immutable `Arc<[McpTool]>` instead of deep-cloning tool schemas per folder.
fn catalog() -> Arc<[McpTool]> {
    static CACHE: Mutex<Option<(u64, Arc<[McpTool]>)>> = Mutex::new(None);
    let generation = crate::plugin_host::mcp_tools_generation();
    let cached = {
        let guard = CACHE.lock().ok();
        guard
            .as_ref()
            .and_then(|g| g.as_ref())
            .filter(|(cg, _)| *cg == generation)
            .map(|(_, tools)| Arc::clone(tools))
    };
    if let Some(tools) = cached {
        return tools;
    }
    let plugin = crate::plugin_host::mcp_tools();
    let mut tools = crate::plugin_host::native::app_control::tools();
    tools.reserve(plugin.len());
    tools.extend(plugin.iter().cloned());
    let built: Arc<[McpTool]> = Arc::from(tools);
    if crate::plugin_host::mcp_tools_generation() == generation {
        let old = {
            let Ok(mut guard) = CACHE.lock() else { return built };
            if guard.as_ref().is_some_and(|(cg, _)| *cg >= generation) {
                None
            } else {
                guard.replace((generation, Arc::clone(&built)))
            }
        };
        drop(old);
    }
    built
}

/// Binds desktop's MCP tool catalog and generation counter once per process.
pub fn init() {
    tools::configure(tools::ToolsProvider { catalog, generation: crate::plugin_host::mcp_tools_generation });
}

pub(crate) static RUNE_MCP: opencode_kernel::Slot<WindowMcp> = opencode_kernel::Slot::new();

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
}

impl SyncInputs {
    #[inline]
    fn sessions_only_diff(self, other: Self) -> bool {
        self.sessions != other.sessions && Self { sessions: other.sessions, ..self } == other
    }
}

const SYNC_DEFER_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7275_6e65_6d63_7031);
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

fn apply_sync_defer(slot: &PollStamp, event: SyncDeferEvent, tx: &mut Tx) {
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

fn apply_grace_wake(slot: &PollStamp, event: GraceWakeEvent, tx: &mut Tx) {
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
    let Some(slot) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) else {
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

/// Marks this window as resting, drops idle leave-grace `client-mcp` connections once all
/// registered windows are resting, and cancels the armed grace-sweep wake if none remain.
pub(crate) fn on_rest(s: &App, tx: &mut Tx) {
    let (rested, still_has_grace) = if s.kernel.slots.try_untracked(&RUNE_MCP).is_some() {
        let rested = opencode_feature_workspace_tools::rune_mcp::drop_idle_grace(s);
        (rested, opencode_feature_workspace_tools::rune_mcp::has_idle_grace(s))
    } else {
        (false, false)
    };
    if let Some(slot) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) {
        if rested {
            slot.is_rested.set(true);
        }
        if !still_has_grace {
            apply_grace_wake(slot, GraceWakeEvent::Clear, tx);
        }
    }
}

/// Clears this window's resting state on real resume/activity (single `Cell<bool>` check when
/// already active; not called on pure timer wakes such as a 10 s `GraceWake` sweep).
pub(crate) fn on_active(s: &App) {
    let Some(slot) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) else {
        return;
    };
    if !slot.is_rested.replace(false) {
        return;
    }
    if s.kernel.slots.try_untracked(&RUNE_MCP).is_some() {
        opencode_feature_workspace_tools::rune_mcp::mark_window_active(s);
    }
}

#[derive(Default)]
pub(crate) struct PollStamp {
    sync: std::cell::Cell<Option<SyncInputs>>,
    held_call: std::cell::RefCell<Option<RoutedCall>>,
    mcp_wake: std::cell::Cell<McpWake>,
    sync_defer: std::cell::Cell<SyncDefer>,
    grace_wake: std::cell::Cell<GraceWake>,
    is_rested: std::cell::Cell<bool>,
}

pub(crate) static RUNE_MCP_STAMP: opencode_kernel::Slot<PollStamp> = opencode_kernel::Slot::new();

fn background_busy_ready(s: &App) -> bool {
    !crate::reconnect::down(s) && rune::Tracked::untracked(&s.stops).active_sync.synced()
}

fn is_same_machine(s: &App, server_key: &ServerKey) -> bool {
    server_key.is_sidecar()
        && match &*s.source {
            Source::Live { server, .. } => server.is_local(),
            Source::Fixture => true,
        }
}

fn sync_inputs(s: &App) -> SyncInputs {
    use rune::Tracked;
    let slots = &s.kernel.slots;
    SyncInputs {
        mcp: slots.version(&RUNE_MCP),
        source: (Tracked::id(&s.source), Tracked::version(&s.source)),
        checkout: s.checkout.version(),
        tools_gen: tools::generation(),
        route: Tracked::version(&s.route),
        default_dir: Tracked::version(&s.default_dir),
        tabs: Tracked::version(&s.tabs),
        sessions: crate::session_cost::sessions_lineage_version(s),
        running: (Tracked::id(&s.running), Tracked::version(&s.running)),
        inboxes: (Tracked::id(&s.inboxes), Tracked::version(&s.inboxes)),
        pending: (Tracked::id(&s.pending), Tracked::version(&s.pending)),
        launch: (Tracked::id(&s.launch), Tracked::version(&s.launch)),
        busy_live: background_busy_ready(s),
        force_enabled: slots.untracked(&RUNE_MCP).force_enabled(),
        stage: s.fixture_run.stage.is_some(),
    }
}

impl RuneMcpHost for App {
    fn rune_mcp(&self) -> &WindowMcp {
        self.kernel.slots.untracked(&RUNE_MCP)
    }

    fn rune_mcp_mut(&mut self) -> &mut WindowMcp {
        self.kernel.slots.get_mut(&RUNE_MCP)
    }

    fn is_launch_waiting(&self) -> bool {
        crate::launch::waiting(self)
    }

    fn is_stage(&self) -> bool {
        self.fixture_run.stage.is_some()
    }

    fn client_mcp_flag(&self) -> bool {
        crate::flag("--client-mcp")
    }

    fn live_server(&self) -> Option<(&Server, bool)> {
        match &*self.source {
            Source::Live { server, allow_send, .. } => Some((server, *allow_send)),
            Source::Fixture => None,
        }
    }

    fn route(&self) -> McpRoute<'_> {
        match &*self.route {
            Route::Home | Route::Automations => McpRoute::Home,
            Route::Draft(id) => McpRoute::Draft(id.as_str()),
            Route::Session { server, id } => McpRoute::Session { server, id: id.as_str() },
        }
    }

    fn draft_dir(&self) -> &str {
        App::draft_dir(self)
    }

    fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    fn tab_at(&self, index: usize) -> Option<McpTab<'_>> {
        let active = crate::servers::runtime::active(self);
        let busy_live = background_busy_ready(self);
        self.tabs.get(index).map(|t| {
            let busy = if t.is_draft() {
                false
            } else if t.server == *active {
                busy_live && self.family_busy(&t.id)
            } else {
                self.checkout.snap_busy(&t.server, &t.id)
            };
            McpTab {
                id: t.id.as_str(),
                directory: t.directory.as_str(),
                server: &t.server,
                busy,
            }
        })
    }

    fn collect_tabs(&self) -> Vec<McpTab<'_>> {
        let tabs = rune::Tracked::untracked(&self.tabs);
        if tabs.is_empty() {
            return Vec::new();
        }
        let active = crate::servers::runtime::active(self);
        let busy_live = background_busy_ready(self);
        let busy_roots = busy_live.then(|| self.busy_roots_untracked());
        let mut out = Vec::with_capacity(tabs.len());
        for t in tabs {
            let busy = if t.is_draft() {
                false
            } else if t.server == *active {
                busy_roots
                    .as_ref()
                    .is_some_and(|roots| roots.contains(t.id.as_str()))
            } else {
                self.checkout.snap_busy(&t.server, &t.id)
            };
            out.push(McpTab {
                id: t.id.as_str(),
                directory: t.directory.as_str(),
                server: &t.server,
                busy,
            });
        }
        out
    }

    fn sessions(&self) -> &[SessionInfo] {
        &self.sessions
    }

    fn session(&self, id: &str) -> Option<&SessionInfo> {
        App::session(self, id)
    }

    fn sessions_version(&self) -> (u64, u64) {
        crate::session_cost::sessions_lineage_version(self)
    }

    fn root_of<'a>(&'a self, id: &'a str) -> &'a str {
        App::root_of(self, id)
    }

    fn active_server(&self) -> &ServerKey {
        crate::servers::runtime::active(self)
    }

    fn browser_mcp_refusal(&self, session_id: &str) -> Option<&'static str> {
        let server_key = crate::servers::runtime::active(self);
        if !is_same_machine(self, server_key) {
            return Some(REMOTE_BROWSER_MCP_ERROR);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if crate::surfaces::browser::rpc::is_mcp_browser_suppressed(self, server_key, Some(session_id)) {
            return Some(RPC_ATTACHED_BROWSER_MCP_ERROR);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = session_id;
        None
    }

    fn host_control_mcp_refusal(&self) -> Option<&'static str> {
        let server_key = crate::servers::runtime::active(self);
        (!is_same_machine(self, server_key)).then_some(REMOTE_HOST_CONTROL_MCP_ERROR)
    }

    fn dispatch_mcp_call(&mut self, session_id: &str, call: McpCall, tx: &mut Tx) -> Option<McpCall> {
        if is_host_control_tool(&call.name)
            && let Some(reason) = self.host_control_mcp_refusal()
        {
            call.respond(opencode_kit::client_mcp::McpResult::error(reason));
            return None;
        }
        // The host's own tools answer before any plugin's, woken or not.
        let call = crate::plugin_host::native::app_control::call(self, call, tx)?;
        crate::plugin_host::mcp_call(self, session_id, call, tx)
    }

    fn expire_plugin_calls(&mut self, tx: &mut Tx) -> bool {
        crate::plugin_host::commands::expire_calls(self, tx)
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
    if let Some(cell) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) {
        cell.sync.set(Some(after));
    }
}

/// Resets this window's per-window plugin MCP timeout wake state to `Idle`.
pub(crate) fn reset_mcp_wake(app: &App) {
    if let Some(slot) = app.kernel.slots.try_untracked(&RUNE_MCP_STAMP)
        && !matches!(slot.mcp_wake.get(), McpWake::Idle)
    {
        slot.mcp_wake.set(McpWake::Idle);
    }
}

/// Steps this window's per-window plugin MCP timeout wake state against `next` and schedules
/// `tx.wake_after` once per deadline without cross-window interference.
pub(crate) fn sync_mcp_wake(
    app: &App,
    now: rune::time::Instant,
    next: Option<rune::time::Instant>,
    tx: &mut Tx,
) {
    let Some(slot) = app.kernel.slots.try_untracked(&RUNE_MCP_STAMP) else {
        if let Some(at) = next {
            tx.wake_after(at.saturating_duration_since(now));
        }
        return;
    };
    match (slot.mcp_wake.get(), next) {
        (_, None) => slot.mcp_wake.set(McpWake::Idle),
        (McpWake::Armed(prev), Some(at)) if prev > now && prev <= at => {}
        (_, Some(at)) => {
            slot.mcp_wake.set(McpWake::Armed(at));
            tx.wake_after(at.saturating_duration_since(now));
        }
    }
}

/// Lock-free O(1) check for whether `rune_mcp` has a buffered or queued incoming MCP call.
#[inline]
pub(crate) fn has_pending_mail(s: &App) -> bool {
    opencode_feature_workspace_tools::rune_mcp::has_pending_mail(s)
        || s.kernel
            .slots
            .try_untracked(&RUNE_MCP_STAMP)
            .is_some_and(|c| c.held_call.borrow().is_some())
}

/// Earliest armed `SyncDefer` or `GraceWake` deadline (`f64` window clock), if any.
#[inline]
pub(crate) fn next_defer_due(s: &App) -> Option<f64> {
    let slot = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP)?;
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

/// O(1) quiet-settled predicate for `workspace_tools.rune_mcp` (`SKIP_RUNE_MCP_QUIET`): returns
/// `true` when zero routed MCP calls are buffered or queued on `WindowMcp::rx` (gated by its
/// lock-free `AtomicBool` mail flag), zero in-flight plugin MCP calls need timeout expiration
/// (resetting this window's `McpWake` on empty), no bounded sync defer has come due, and either
/// route sync is deferred or `sync_inputs` needs no immediate `sync_window` pass for this tick
/// mode.
pub(crate) fn is_quiet_settled(s: &App, now: f64, full_mode: bool, input_waiting: bool) -> bool {
    let Some(slot) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) else {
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
        if !matches!(slot.mcp_wake.get(), McpWake::Idle) {
            slot.mcp_wake.set(McpWake::Idle);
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
    let now = *s.clock;
    let held = s
        .kernel
        .slots
        .try_untracked(&RUNE_MCP_STAMP)
        .and_then(|c| c.held_call.borrow_mut().take());
    let first = held.or_else(|| opencode_feature_workspace_tools::rune_mcp::try_recv_call(s));
    if first.is_some() {
        on_active(s);
    }
    if !is_deferring_route_sync(s) || first.is_some() {
        let inputs = sync_inputs(s);
        let (prev, defer_state) = s
            .kernel
            .slots
            .try_untracked(&RUNE_MCP_STAMP)
            .map_or((None, SyncDefer::Idle), |c| {
                (c.sync.get(), c.sync_defer.get())
            });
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
                if let Some(slot) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) {
                    apply_sync_defer(slot, SyncDeferEvent::Defer { now, urgency }, tx);
                }
            } else if wants_sync {
                run_sync_window(s);
                if let Some(slot) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) {
                    apply_sync_defer(slot, SyncDeferEvent::Synced, tx);
                }
            }
        } else if let Some(slot) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) {
            apply_sync_defer(slot, SyncDeferEvent::Synced, tx);
        }
    } else if let Some(slot) = s.kernel.slots.try_untracked(&RUNE_MCP_STAMP) {
        apply_sync_defer(slot, SyncDeferEvent::Synced, tx);
    }
    sync_grace_wake(s, now, tx);
    opencode_feature_workspace_tools::rune_mcp::finish_poll_calls(s, first, tx)
}

impl App {
    pub fn setup_rune_mcp(&mut self, waker: Waker) {
        init();
        opencode_feature_workspace_tools::rune_mcp::setup_rune_mcp(self, waker);
        if let Some(cell) = self.kernel.slots.try_untracked(&RUNE_MCP_STAMP) {
            cell.sync.set(None);
            cell.sync_defer.set(SyncDefer::Idle);
            cell.grace_wake.set(GraceWake::Idle);
            cell.is_rested.set(false);
        }
    }

    pub fn close_rune_mcp(&mut self) {
        opencode_feature_workspace_tools::rune_mcp::close_rune_mcp(self);
        if let Some(cell) = self.kernel.slots.try_untracked(&RUNE_MCP_STAMP) {
            cell.sync.set(None);
            cell.mcp_wake.set(McpWake::Idle);
            cell.sync_defer.set(SyncDefer::Idle);
            cell.grace_wake.set(GraceWake::Idle);
            cell.is_rested.set(false);
            drop(cell.held_call.borrow_mut().take());
        }
    }
}
