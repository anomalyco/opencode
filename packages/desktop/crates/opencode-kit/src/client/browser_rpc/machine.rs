//! Explicit per-session `experimental.browser` v4 attachment state machine
//! (`packages/gui-plugins/src/browser/{machine,pane-machine,model}.ts`, `#63500` `PRE-08`).
//!
//! All attachment phases, backoff timers, in-flight command tracking, and `PRE-08` retries on
//! `plugin.updated` / `server.connected` flow through [`AttachMachine::step`], which returns
//! [`AttachEffect`]s for the caller to execute.

use std::collections::{BTreeSet, VecDeque};
use std::time::Duration;

use rune_core::time::Instant;

use super::types::{
    AttachOutcome, ControlFrame, REGISTER_TIMEOUT_MS, RETRY_BASE_MS, RETRY_MAX_MS,
    STREAM_CAPABILITY, new_connection_id,
};

/// Hard cap on concurrent in-flight commands per attached session.
pub const MAX_IN_FLIGHT_COMMANDS: usize = 16;
/// Bounded ring of completed/cancelled `requestID`s rejected on replay.
const MAX_RECENT_REQUESTS: usize = 256;
/// Minimum interval before an SSE-triggered retry (`plugin.updated` / `session.moved`) runs again.
const MIN_EVENT_RETRY_INTERVAL: Duration = Duration::from_millis(1_000);
/// How often, and for how long, the plugin list is asked while a Location the server has only
/// just started loads its plugins (`pane.ts`, opencode#65720): ten seconds outlasts a server
/// that starts every open project at once, as after an update.
const PLUGINS_POLL: Duration = Duration::from_millis(100);
const PLUGINS_WAIT: Duration = Duration::from_secs(10);
/// Maximum consecutive `StreamEnded` failures before `StreamActivated` succeeds (e.g. persistent
/// HTTP 400/403 ticket endpoint failures) before settling to `Suspended` instead of looping.
const MAX_CONSECUTIVE_STREAM_FAILURES: u32 = 4;

/// Where the wait for a Location's plugins stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginsPoll {
    /// The plugin list was asked for; its answer is on its way.
    Asked,
    /// It listed no plugin; it is asked again at `next_at`.
    Waiting { next_at: Instant },
}

/// Why a session is blocked from automatic re-attach until an explicit wake event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockReason {
    /// Another desktop window replaced this attachment (`output: "replaced"`), until the person
    /// comes to the session here again or no desktop holds it.
    Replaced,
    /// Server reported `SessionNotFoundError`; wait for `session.created` or session refresh.
    Missing,
    /// Remote server without engine-enforced proxy isolation (`Ready.remote_proxy == false`).
    RemoteUnproxied,
}

/// Explicit lifecycle state of one session's `experimental.browser` v4 attachment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AttachState {
    #[default]
    Idle,
    /// Held `POST /api/rpc/experimental.browser/attach` is in flight waiting for SSE `attached` v4.
    Connecting {
        attempt: u64,
        connection_id: String,
        failures: u32,
        deadline: Instant,
        /// True if `PluginUpdated` arrived while this attempt was already in flight, so an
        /// immediately following `AttachOutcome::Unavailable` retries right away instead of
        /// missing the `PRE-08` wake signal.
        plugin_updated: bool,
        /// True for the attach that follows the wait for the Location's plugins
        /// (`AttachState::Loading`): a server that still refuses has no browser unless
        /// `reload_until` indicates `opencode.browser` was still listed active.
        after_load: bool,
        /// Deadline of the active `PLUGINS_WAIT` window when `GET /api/plugin` reported
        /// `opencode.browser` as active. Keeps retrying `rpc.unavailable` with backoff until the
        /// window expires so a mid-reload `Plugin.activate` (whose cached plugin inventory stays
        /// populated until activation finishes) does not wedge the session unattached.
        reload_until: Option<Instant>,
    },
    /// The server refused a first attach with `rpc.unavailable`. A Location it has only just
    /// started lists no plugin until its plugins have loaded, the browser's among them, so the
    /// plugin list is asked until it names one, for at most ten seconds; then one more attach
    /// decides (`pane.ts`, opencode#65720). Still connecting, as far as anything else can tell.
    Loading { attempt: u64, failures: u32, until: Instant, poll: PluginsPoll },
    /// Server completed permission grant and emitted `attached` v4; commands and state sync run.
    Attached {
        attempt: u64,
        connection_id: String,
        capabilities: Vec<String>,
        /// True once a prewarmed binary WebSocket stream owns this attachment's liveness
        /// (`packages/gui-plugins/src/browser/pane.ts:460-465`).
        stream_active: bool,
        in_flight: BTreeSet<String>,
        recent: VecDeque<String>,
        published_hash: Option<u64>,
    },
    /// Transient disconnect or timeout; waiting until `next_at` to retry.
    Backoff { attempt: u64, failures: u32, next_at: Instant },
    /// Attachment ended on a server known to serve `experimental.browser` (an accepted attach
    /// closed with `rpc.unavailable` on idle Location eviction, repeated stream prewarm failures,
    /// or `PLUGINS_WAIT` expiring while `opencode.browser` remained listed active / after a prior
    /// attach). Holds no retry timer so evicted idle Locations stay unloaded; resumes on `Take`,
    /// `Wake`, `PluginUpdated`, `ServerConnected`, or `SessionMoved`. `attempt` records the
    /// in-flight HTTP attach attempt when suspended via stream-prewarm exhaustion so a late HTTP
    /// `Replaced`/`Missing` for that attempt still transitions to `Blocked`.
    Suspended { attempt: Option<u64> },
    /// Server returned `rpc.unavailable` (browser plugin not loaded/enabled yet; `PRE-08` `#63500`).
    /// Retries immediately on `PluginUpdated` or `ServerConnected`.
    Unavailable,
    /// Server lacks `experimental.browser` v4 (`404`/`405`/`501`/`rpc.not_found`/incompatible v).
    /// Keeps `rune_mcp` fallback active; re-probed on `ServerConnected` or `PluginUpdated`.
    Unsupported,
    /// Blocked until an explicit wake (`SessionCreated`, `Take`, `Released`, or engine capability update).
    Blocked { reason: BlockReason },
    /// Final disposed state for a closed/deleted session.
    Closed,
}

/// Events fed into [`AttachMachine::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachEvent {
    /// Session is active/open and eligible to attach (local or proxied remote).
    EnsureAttached,
    /// Remote server cannot safely attach because the running engine lacks `remote_proxy`.
    RequireRemoteProxy,
    /// SSE stream opened or reconnected (`server.connected`, `#63500`).
    ServerConnected,
    /// Server emitted `plugin.updated` (`#63500` `PRE-08`): re-probe `Unavailable`/`Unsupported`.
    PluginUpdated,
    /// Server emitted an SSE `rpc.experimental.browser.control` frame.
    Control { frame: ControlFrame },
    /// Held `attach` HTTP request ended with `outcome`.
    AttachEnded { attempt: u64, outcome: AttachOutcome },
    /// Prewarmed binary WebSocket stream connected and now owns attachment liveness (`pane.ts:460`).
    StreamActivated { attempt: u64 },
    /// Liveness-owning binary WebSocket stream ended (`pane.ts:472`, `network.ts:154-165`).
    StreamEnded { attempt: u64, replaced: bool, reason: String },
    /// The plugin list asked for by `AttachEffect::ListPlugins` answered: `any` when it names a
    /// plugin (a failed request names none), and `browser_active` when `opencode.browser` is
    /// listed with `PluginState::Active`.
    PluginsListed { attempt: u64, any: bool, browser_active: bool },
    /// A timer tick at `now` (`Connecting` deadline or `Backoff` expiry).
    Tick,
    /// One command completed or was cancelled locally.
    CommandFinished { request_id: String },
    /// Local tab inventory hash changed; publish if attached and hash differs.
    StateChanged { hash: u64 },
    /// Server finished creating a previously missing session (`session.created`).
    SessionCreated,
    /// Session moved directory (`session.moved`): tear down and re-attach under the new location.
    SessionMoved,
    /// The person came to the session in this window (its route, a prompt, opening its browser),
    /// so one another window took comes back here (`machine.ts` `session.wake` with `takes`,
    /// opencode#65969). Focus, a press, a key and an agent's edges are no such event: taking
    /// the session would fail the commands an agent has in flight in the window that holds it.
    Take,
    /// Explicit on-demand resume edge (session execution started, or the person selected, focused,
    /// or reloaded a browser tab): wakes `Suspended` without stealing `Blocked::Replaced` from
    /// another window (`model.ts` `session.wake` with `takes: false`).
    Wake,
    /// No desktop holds the session's browser any more: the window that took it let it go
    /// (`machine.ts` `session.released`).
    Released,
    /// Session deleted or window disposed.
    Dispose,
}

/// Side effects returned by [`AttachMachine::step`] for the driver to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachEffect {
    StartAttach { attempt: u64, connection_id: String },
    /// Ask the session's Location for its plugins and answer with `AttachEvent::PluginsListed`.
    ListPlugins { attempt: u64 },
    AbortAttach { attempt: u64 },
    /// Activates negotiated tunnel transport (`tunnel.ws.v1` prewarm or legacy) on `attached`.
    ActivateTunnel { attempt: u64, connection_id: String, capabilities: Vec<String> },
    SendState { connection_id: String },
    FetchCommand { connection_id: String, request_id: String },
    CancelCommands { request_ids: Vec<String> },
    ScheduleTimer { at: Instant },
    SettlePromptGates,
    SetMcpSuppressed { suppressed: bool },
}

/// Explicit per-session `experimental.browser` v4 attachment state machine.
#[derive(Clone, Debug, Default)]
pub struct AttachMachine {
    pub state: AttachState,
    next_attempt: u64,
    last_attach_at: Option<Instant>,
    rapid_retries: u32,
    /// Consecutive `StreamEnded` failures before `StreamActivated` succeeded (reset only on
    /// `StreamActivated` or explicit recovery events, never on mere `Attached`).
    stream_prewarm_failures: u32,
    /// True once this session has attached on a modern server; keeps local `rune_mcp` `browser_*`
    /// suppressed across transient `Backoff`/`Connecting` reconnects and persists across
    /// `Suspended` so a failed wake with an empty plugin inventory stays `Suspended`, until
    /// `Unsupported`, `Unavailable`, `Blocked::Missing`, `Incompatible`, or `Dispose` clears it.
    ever_attached: bool,
}

impl AttachMachine {
    pub fn new() -> Self { Self::default() }

    pub fn is_attached(&self) -> bool { matches!(self.state, AttachState::Attached { .. }) }

    /// Whether local `rune_mcp` `browser_*` / `browser_cdp` tools must stay suppressed for this
    /// session: true while attached (`Attached`), held by another desktop window
    /// (`Blocked::Replaced`), or in short transient reconnect (`Connecting`/`Loading`/`Backoff`
    /// after a prior attach with `failures <= 2`). Unattached sessions (`Idle`, cold
    /// `Connecting`/`Loading`/`Backoff`, `Unsupported`, `Unavailable`, `Blocked::Missing`,
    /// `Closed`) return `false` so they fall back to legacy `browser_*` instead of getting zero
    /// browser tools.
    pub fn suppresses_local_mcp(&self) -> bool {
        match self.state {
            AttachState::Attached { .. }
            | AttachState::Blocked { reason: BlockReason::Replaced } => true,
            AttachState::Connecting { failures, .. }
            | AttachState::Loading { failures, .. }
            | AttachState::Backoff { failures, .. } => self.ever_attached && failures <= 2,
            AttachState::Idle
            | AttachState::Suspended { .. }
            | AttachState::Unavailable
            | AttachState::Unsupported
            | AttachState::Blocked { reason: BlockReason::Missing | BlockReason::RemoteUnproxied }
            | AttachState::Closed => false,
        }
    }

    /// True when the prompt gate has nothing left to wait for (already attached, in backoff, or
    /// will not attach; matches official `packages/gui-plugins/src/browser/machine.ts:507-509`).
    pub fn prompt_gate_settled(&self) -> bool {
        matches!(
            self.state,
            AttachState::Attached { .. }
                | AttachState::Backoff { .. }
                | AttachState::Suspended { .. }
                | AttachState::Unavailable
                | AttachState::Unsupported
                | AttachState::Blocked { .. }
                | AttachState::Closed
        )
    }

    pub fn connection_id(&self) -> Option<&str> {
        match &self.state {
            AttachState::Connecting { connection_id, .. }
            | AttachState::Attached { connection_id, .. } => Some(connection_id.as_str()),
            _ => None,
        }
    }

    pub fn attempt(&self) -> Option<u64> {
        match &self.state {
            AttachState::Connecting { attempt, .. }
            | AttachState::Loading { attempt, .. }
            | AttachState::Attached { attempt, .. } => Some(*attempt),
            _ => None,
        }
    }

    pub fn capabilities(&self) -> &[String] {
        match &self.state {
            AttachState::Attached { capabilities, .. } => capabilities.as_slice(),
            _ => &[],
        }
    }

    pub fn advertises_stream(&self) -> bool { self.capabilities().iter().any(|c| c == STREAM_CAPABILITY) }

    pub fn is_request_in_flight(&self, connection_id: &str, request_id: &str) -> bool {
        matches!(
            &self.state,
            AttachState::Attached { connection_id: cur, in_flight, .. }
                if cur == connection_id && in_flight.contains(request_id)
        )
    }

    pub fn mark_state_published(&mut self, hash: u64) {
        if let AttachState::Attached { published_hash, .. } = &mut self.state {
            *published_hash = Some(hash);
        }
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        match &self.state {
            AttachState::Connecting { deadline, .. } => Some(*deadline),
            AttachState::Backoff { next_at, .. } => Some(*next_at),
            AttachState::Loading { poll: PluginsPoll::Waiting { next_at }, .. } => Some(*next_at),
            _ => None,
        }
    }

    pub fn step(&mut self, event: AttachEvent, now: Instant) -> Vec<AttachEffect> {
        if matches!(self.state, AttachState::Closed) {
            return Vec::new();
        }
        match event {
            AttachEvent::Dispose => self.dispose(),
            AttachEvent::RequireRemoteProxy => self.block(BlockReason::RemoteUnproxied),
            AttachEvent::EnsureAttached => match &self.state {
                AttachState::Idle | AttachState::Blocked { reason: BlockReason::RemoteUnproxied } => {
                    self.start_attach(now)
                }
                _ => Vec::new(),
            },
            AttachEvent::ServerConnected => {
                self.stream_prewarm_failures = 0;
                match &self.state {
                    // Re-attach if SSE just (re)connected while still awaiting the `attached` frame
                    // or while parked in Idle/Unavailable/Unsupported/Backoff (`#63500` PRE-08).
                    AttachState::Idle
                    | AttachState::Connecting { .. }
                    | AttachState::Loading { .. }
                    | AttachState::Suspended { .. }
                    | AttachState::Unavailable
                    | AttachState::Unsupported
                    | AttachState::Backoff { .. } => self.start_attach(now),
                    _ => Vec::new(),
                }
            }
            AttachEvent::PluginUpdated => {
                self.stream_prewarm_failures = 0;
                match &mut self.state {
                    // PRE-08 (#63500): retry when server plugins finish loading, throttled so repeated
                    // `plugin.updated` SSE events cannot spin at 0 ms.
                    AttachState::Connecting { plugin_updated, .. } => {
                        *plugin_updated = true;
                        Vec::new()
                    }
                    AttachState::Loading { .. }
                    | AttachState::Suspended { .. }
                    | AttachState::Unavailable
                    | AttachState::Unsupported
                    | AttachState::Backoff { .. } => self.start_attach_throttled(now),
                    _ => Vec::new(),
                }
            }
            AttachEvent::SessionCreated => {
                self.stream_prewarm_failures = 0;
                match &self.state {
                    AttachState::Blocked { reason: BlockReason::Missing } | AttachState::Idle => {
                        self.start_attach(now)
                    }
                    _ => Vec::new(),
                }
            }
            // Only these lift `Replaced`: the other window may be long closed, and a block
            // nothing lifts leaves the session without a browser for as long as the app runs.
            AttachEvent::Take => {
                self.stream_prewarm_failures = 0;
                match &self.state {
                    AttachState::Blocked { reason: BlockReason::Replaced } => self.start_attach(now),
                    AttachState::Suspended { .. } => self.start_attach_throttled(now),
                    _ => Vec::new(),
                }
            }
            AttachEvent::Wake => match &self.state {
                AttachState::Suspended { .. } => {
                    self.stream_prewarm_failures = 0;
                    self.start_attach_throttled(now)
                }
                _ => Vec::new(),
            },
            AttachEvent::Released => {
                self.stream_prewarm_failures = 0;
                match &self.state {
                    AttachState::Blocked { reason: BlockReason::Replaced } => self.start_attach(now),
                    _ => Vec::new(),
                }
            }
            AttachEvent::SessionMoved => match &self.state {
                // Keep RemoteUnproxied / Replaced / Missing sticky across session moves so a
                // remote server cannot break fail-closed blocking via SSE `session.moved`.
                AttachState::Blocked { .. } => Vec::new(),
                _ => self.start_attach_throttled(now),
            },
            AttachEvent::Control { frame } => self.handle_control(frame),
            AttachEvent::AttachEnded { attempt, outcome } => self.handle_ended_inner(attempt, outcome, now, false),
            AttachEvent::StreamActivated { attempt } => {
                if let AttachState::Attached { attempt: cur, stream_active, .. } = &mut self.state
                    && *cur == attempt
                {
                    *stream_active = true;
                    self.stream_prewarm_failures = 0;
                }
                Vec::new()
            }
            AttachEvent::StreamEnded { attempt, replaced, reason } => {
                let outcome = if replaced {
                    AttachOutcome::Replaced
                } else if reason.is_empty() {
                    AttachOutcome::Closed
                } else {
                    AttachOutcome::Transport(reason)
                };
                self.handle_ended_inner(attempt, outcome, now, true)
            }
            AttachEvent::PluginsListed { attempt, any, browser_active } => {
                self.handle_plugins_listed(attempt, any, browser_active, now)
            }
            AttachEvent::Tick => self.handle_tick(now),
            AttachEvent::CommandFinished { request_id } => {
                if let AttachState::Attached { in_flight, recent, .. } = &mut self.state
                    && in_flight.remove(&request_id)
                {
                    record_recent(recent, request_id);
                }
                Vec::new()
            }
            AttachEvent::StateChanged { hash } => {
                if let AttachState::Attached { connection_id, published_hash, .. } = &mut self.state
                    && *published_hash != Some(hash)
                {
                    *published_hash = Some(hash);
                    return vec![AttachEffect::SendState { connection_id: connection_id.clone() }];
                }
                Vec::new()
            }
        }
    }

    fn start_attach(&mut self, now: Instant) -> Vec<AttachEffect> { self.start_attach_as(now, 0, false, None) }

    fn start_attach_throttled(&mut self, now: Instant) -> Vec<AttachEffect> {
        if let Some(prev) = self.last_attach_at
            && now.saturating_duration_since(prev) < MIN_EVENT_RETRY_INTERVAL
        {
            let mut effects = self.abort_current();
            self.rapid_retries = self.rapid_retries.saturating_add(1);
            let failures = self.rapid_retries;
            let next_at = now + backoff_delay(failures);
            self.state = AttachState::Backoff { attempt: self.next_attempt, failures, next_at };
            effects.push(AttachEffect::ScheduleTimer { at: next_at });
            return effects;
        }
        self.rapid_retries = 0;
        self.start_attach(now)
    }

    /// The plugin list answered while the Location's plugins load (`AttachState::Loading`): once
    /// it names a plugin, or the wait is over, one more attach decides; else it is asked again.
    fn handle_plugins_listed(
        &mut self,
        attempt: u64,
        any: bool,
        browser_active: bool,
        now: Instant,
    ) -> Vec<AttachEffect> {
        let AttachState::Loading { attempt: cur, failures, until, poll } = &mut self.state else {
            return Vec::new();
        };
        if *cur != attempt || *poll != PluginsPoll::Asked {
            return Vec::new();
        }
        if any || now >= *until {
            let failures = *failures;
            let reload_until = browser_active.then_some(*until);
            return self.start_attach_as(now, failures, true, reload_until);
        }
        let next_at = now + PLUGINS_POLL;
        *poll = PluginsPoll::Waiting { next_at };
        vec![AttachEffect::ScheduleTimer { at: next_at }]
    }

    fn start_attach_as(
        &mut self,
        now: Instant,
        failures: u32,
        after_load: bool,
        reload_until: Option<Instant>,
    ) -> Vec<AttachEffect> {
        let mut effects = self.abort_current();
        self.next_attempt = self.next_attempt.saturating_add(1);
        self.last_attach_at = Some(now);
        let attempt = self.next_attempt;
        let connection_id = new_connection_id();
        let deadline = now + Duration::from_millis(REGISTER_TIMEOUT_MS);
        self.state = AttachState::Connecting {
            attempt,
            connection_id: connection_id.clone(),
            failures,
            deadline,
            plugin_updated: false,
            after_load,
            reload_until,
        };
        effects.push(AttachEffect::StartAttach { attempt, connection_id });
        effects.push(AttachEffect::ScheduleTimer { at: deadline });
        effects
    }

    fn handle_control(&mut self, frame: ControlFrame) -> Vec<AttachEffect> {
        match frame {
            ControlFrame::Foreign | ControlFrame::Unrecognized { .. } => Vec::new(),
            ControlFrame::Incompatible => {
                let mut effects = self.abort_current();
                self.ever_attached = false;
                self.state = AttachState::Unsupported;
                effects.push(AttachEffect::SetMcpSuppressed { suppressed: false });
                effects.push(AttachEffect::SettlePromptGates);
                effects
            }
            ControlFrame::Attached { capabilities } => {
                let AttachState::Connecting { attempt, connection_id, .. } = &self.state else {
                    return Vec::new();
                };
                let (attempt, connection_id) = (*attempt, connection_id.clone());
                self.rapid_retries = 0;
                self.ever_attached = true;
                self.state = AttachState::Attached {
                    attempt,
                    connection_id: connection_id.clone(),
                    capabilities: capabilities.clone(),
                    stream_active: false,
                    in_flight: BTreeSet::new(),
                    recent: VecDeque::new(),
                    published_hash: None,
                };
                vec![
                    AttachEffect::ActivateTunnel { attempt, connection_id: connection_id.clone(), capabilities },
                    AttachEffect::SetMcpSuppressed { suppressed: true },
                    AttachEffect::SendState { connection_id },
                    AttachEffect::SettlePromptGates,
                ]
            }
            ControlFrame::Command { request_id } => {
                let AttachState::Attached { connection_id, in_flight, recent, .. } = &mut self.state else {
                    return Vec::new();
                };
                if recent.iter().any(|r| r == &request_id)
                    || in_flight.len() >= MAX_IN_FLIGHT_COMMANDS
                    || !in_flight.insert(request_id.clone())
                {
                    return Vec::new();
                }
                vec![AttachEffect::FetchCommand { connection_id: connection_id.clone(), request_id }]
            }
            ControlFrame::Cancel { request_id } => {
                let AttachState::Attached { in_flight, recent, .. } = &mut self.state else {
                    return Vec::new();
                };
                if in_flight.remove(&request_id) {
                    record_recent(recent, request_id.clone());
                    vec![AttachEffect::CancelCommands { request_ids: vec![request_id] }]
                } else {
                    Vec::new()
                }
            }
        }
    }

    fn settle_unattached(&mut self, next: AttachState, was_attached: bool, effects: &mut Vec<AttachEffect>) {
        if !matches!(&next, AttachState::Suspended { .. }) {
            self.ever_attached = false;
        }
        self.state = next;
        if was_attached {
            effects.push(AttachEffect::SetMcpSuppressed { suppressed: false });
        }
    }

    fn handle_ended_inner(
        &mut self,
        attempt: u64,
        outcome: AttachOutcome,
        now: Instant,
        from_stream: bool,
    ) -> Vec<AttachEffect> {
        // Once a prewarmed binary WebSocket owns attachment liveness, a reverse-proxy idle
        // timeout or drop on the silent HTTP attach request must not tear down the attachment:
        // the WebSocket's own outcome (`StreamEnded`) governs it (`pane.ts:460-465`).
        if !from_stream
            && matches!(&self.state, AttachState::Attached { attempt: cur, stream_active: true, .. } if *cur == attempt)
            && matches!(outcome, AttachOutcome::Closed | AttachOutcome::Transport(_))
        {
            return Vec::new();
        }
        // A late `AttachEnded { Replaced | Missing }` can arrive after `StreamEnded` moved the
        // same attempt into `Backoff` or `Suspended`; honour it so two windows never steal an
        // attachment in a loop or via `Wake`.
        if !from_stream
            && matches!(
                &self.state,
                AttachState::Backoff { attempt: cur, .. } | AttachState::Suspended { attempt: Some(cur) }
                    if *cur == attempt
            )
        {
            match outcome {
                AttachOutcome::Replaced => {
                    self.state = AttachState::Blocked { reason: BlockReason::Replaced };
                    return vec![AttachEffect::SettlePromptGates];
                }
                AttachOutcome::Missing => {
                    self.ever_attached = false;
                    self.state = AttachState::Blocked { reason: BlockReason::Missing };
                    return vec![
                        AttachEffect::SetMcpSuppressed { suppressed: false },
                        AttachEffect::SettlePromptGates,
                    ];
                }
                _ => {}
            }
        }
        let (matches_attempt, was_attached, was_stream_active, prev_failures, saw_plugin_update, in_flight) =
            match &mut self.state {
                AttachState::Connecting { attempt: cur, failures, plugin_updated, .. } => {
                    (*cur == attempt, false, false, *failures, *plugin_updated, Vec::new())
                }
                AttachState::Attached { attempt: cur, stream_active, in_flight, .. } => {
                    (*cur == attempt, true, *stream_active, 0, false, std::mem::take(in_flight).into_iter().collect())
                }
                _ => (false, false, false, 0, false, Vec::new()),
            };
        // A first refusal while connecting: the Location may still be loading its plugins.
        let (first_refusal, reload_until) = match &self.state {
            AttachState::Connecting { after_load, reload_until, .. } => (!*after_load, *reload_until),
            _ => (false, None),
        };
        if !matches_attempt {
            return Vec::new();
        }
        let mut effects = Vec::new();
        if from_stream && was_attached {
            effects.push(AttachEffect::AbortAttach { attempt });
        }
        if !in_flight.is_empty() {
            effects.push(AttachEffect::CancelCommands { request_ids: in_flight });
        }
        match outcome {
            AttachOutcome::Unsupported => self.settle_unattached(AttachState::Unsupported, was_attached, &mut effects),
            AttachOutcome::Unavailable if saw_plugin_update => {
                // `plugin.updated` arrived while this cold attach was in flight (`PRE-08`):
                // retry via throttled path so repeated rapid events cannot spin at 0 ms.
                effects.extend(self.start_attach_throttled(now));
                return effects;
            }
            // A Location still loading its plugins has no browser RPC to call yet, so only one
            // that lists its plugins and still refuses has no browser (`pane.ts`, opencode#65720).
            // An attachment the server accepted and then dropped stays dropped.
            AttachOutcome::Unavailable if first_refusal => {
                self.state = AttachState::Loading {
                    attempt,
                    failures: prev_failures,
                    until: now + PLUGINS_WAIT,
                    poll: PluginsPoll::Asked,
                };
                effects.push(AttachEffect::ListPlugins { attempt });
                return effects;
            }
            AttachOutcome::Unavailable => {
                if let Some(until) = reload_until
                    && now < until
                {
                    let next_failures = prev_failures.saturating_add(1);
                    let next_at = (now + backoff_delay(next_failures)).min(until);
                    self.state = AttachState::Loading {
                        attempt,
                        failures: next_failures,
                        until,
                        poll: PluginsPoll::Waiting { next_at },
                    };
                    effects.push(AttachEffect::ScheduleTimer { at: next_at });
                    return effects;
                }
                let next = if was_attached || self.ever_attached || reload_until.is_some() {
                    AttachState::Suspended { attempt: None }
                } else {
                    AttachState::Unavailable
                };
                self.settle_unattached(next, was_attached, &mut effects);
            }
            AttachOutcome::Replaced => self.state = AttachState::Blocked { reason: BlockReason::Replaced },
            AttachOutcome::Missing => {
                self.settle_unattached(AttachState::Blocked { reason: BlockReason::Missing }, was_attached, &mut effects);
            }
            AttachOutcome::Closed | AttachOutcome::Transport(_) => {
                if from_stream && was_attached && !was_stream_active {
                    self.stream_prewarm_failures = self.stream_prewarm_failures.saturating_add(1);
                    if self.stream_prewarm_failures >= MAX_CONSECUTIVE_STREAM_FAILURES {
                        self.settle_unattached(
                            AttachState::Suspended { attempt: Some(attempt) },
                            was_attached,
                            &mut effects,
                        );
                        effects.push(AttachEffect::SettlePromptGates);
                        return effects;
                    }
                }
                // Keep `ever_attached` sticky across transient Backoff/Connecting so reconnect
                // glitches never re-advertise raw `browser_cdp` on a modern server.
                let failures = if from_stream && was_attached && !was_stream_active {
                    prev_failures.max(self.stream_prewarm_failures)
                } else {
                    prev_failures.saturating_add(1)
                };
                let next_at = now + backoff_delay(failures);
                self.state = AttachState::Backoff { attempt, failures, next_at };
                effects.push(AttachEffect::ScheduleTimer { at: next_at });
            }
        }
        effects.push(AttachEffect::SettlePromptGates);
        effects
    }

    fn handle_tick(&mut self, now: Instant) -> Vec<AttachEffect> {
        match &self.state {
            AttachState::Connecting { attempt, failures, deadline, .. } if now >= *deadline => {
                let attempt = *attempt;
                let next_failures = failures.saturating_add(1);
                let next_at = now + backoff_delay(next_failures);
                self.state = AttachState::Backoff { attempt, failures: next_failures, next_at };
                vec![
                    AttachEffect::AbortAttach { attempt },
                    AttachEffect::ScheduleTimer { at: next_at },
                    AttachEffect::SettlePromptGates,
                ]
            }
            AttachState::Backoff { failures, next_at, .. } if now >= *next_at => {
                self.start_attach_as(now, *failures, false, None)
            }
            AttachState::Loading { attempt, poll: PluginsPoll::Waiting { next_at }, .. } if now >= *next_at => {
                let attempt = *attempt;
                if let AttachState::Loading { poll, .. } = &mut self.state {
                    *poll = PluginsPoll::Asked;
                }
                vec![AttachEffect::ListPlugins { attempt }]
            }
            _ => Vec::new(),
        }
    }

    fn block(&mut self, reason: BlockReason) -> Vec<AttachEffect> {
        if matches!(self.state, AttachState::Blocked { reason: cur } if cur == reason) {
            return Vec::new();
        }
        let mut effects = self.abort_current();
        self.state = AttachState::Blocked { reason };
        effects.push(AttachEffect::SettlePromptGates);
        effects
    }

    fn dispose(&mut self) -> Vec<AttachEffect> {
        let mut effects = self.abort_current();
        self.ever_attached = false;
        self.stream_prewarm_failures = 0;
        self.state = AttachState::Closed;
        effects.push(AttachEffect::SettlePromptGates);
        effects
    }

    fn abort_current(&mut self) -> Vec<AttachEffect> {
        let mut effects = Vec::new();
        match &mut self.state {
            AttachState::Connecting { attempt, .. } => {
                effects.push(AttachEffect::AbortAttach { attempt: *attempt });
            }
            AttachState::Attached { attempt, in_flight, .. } => {
                let ids: Vec<String> = std::mem::take(in_flight).into_iter().collect();
                if !ids.is_empty() {
                    effects.push(AttachEffect::CancelCommands { request_ids: ids });
                }
                effects.push(AttachEffect::AbortAttach { attempt: *attempt });
                effects.push(AttachEffect::SetMcpSuppressed { suppressed: false });
            }
            _ => {}
        }
        effects
    }
}

fn record_recent(recent: &mut VecDeque<String>, request_id: String) {
    if recent.len() >= MAX_RECENT_REQUESTS {
        recent.pop_front();
    }
    recent.push_back(request_id);
}

fn backoff_delay(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(5);
    Duration::from_millis(RETRY_BASE_MS.saturating_mul(1u64 << shift).min(RETRY_MAX_MS))
}
