//! Explicit per-tab agent RPC unthrottle hold state machine with 30 s cooldown
//! (matching official `packages/gui-plugins/src/browser/agent-rendering.ts`).
//!
//! Decouples background rendering unthrottle from security-sticky `agent_driven` so idle
//! agent tabs return to 1 FPS + `was_hidden(1)` + released GPU textures once work finishes.

use std::collections::BTreeMap;
use std::time::Duration;

use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rustc_hash::FxHashSet;

use super::session::SessionAttachment;
use crate::App;

/// Official agent rendering cooldown (`packages/gui-plugins/src/browser/agent-rendering.ts`).
pub const COOLDOWN: Duration = Duration::from_secs(30);

/// Explicit hold lifecycle for one browser tab driven by agent RPC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HoldState {
    #[default]
    Idle,
    Active,
    Cooldown { until: Instant },
}

/// Input event driving [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldEvent {
    /// `ongoing`: active command, trace/CPU/heap recording, or active agent tab on a busy session.
    /// `touched`: one-shot synchronous command touched the tab on this tick.
    Sync { ongoing: bool, touched: bool, now: Instant },
}

/// Pure effects emitted by [`step`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HoldEffects {
    pub set_unthrottled: Option<bool>,
    pub wake_at: Option<Instant>,
}

/// Pure transition function for [`HoldState`].
pub fn step(state: &mut HoldState, event: HoldEvent) -> HoldEffects {
    let HoldEvent::Sync { ongoing, touched, now } = event;
    match (*state, ongoing, touched) {
        (HoldState::Idle, true, _) => {
            *state = HoldState::Active;
            HoldEffects { set_unthrottled: Some(true), wake_at: None }
        }
        (HoldState::Active, true, _) => HoldEffects::default(),
        (HoldState::Cooldown { .. }, true, _) => {
            *state = HoldState::Active;
            HoldEffects::default()
        }
        // One-shot synchronous command finished on this tick: enter cooldown immediately.
        (HoldState::Idle, false, true) => {
            let until = now + COOLDOWN;
            *state = HoldState::Cooldown { until };
            HoldEffects { set_unthrottled: Some(true), wake_at: Some(until) }
        }
        (HoldState::Active | HoldState::Cooldown { .. }, false, true) => {
            let until = now + COOLDOWN;
            *state = HoldState::Cooldown { until };
            HoldEffects { set_unthrottled: None, wake_at: Some(until) }
        }
        (HoldState::Idle, false, false) => HoldEffects::default(),
        (HoldState::Active, false, false) => {
            let until = now + COOLDOWN;
            *state = HoldState::Cooldown { until };
            HoldEffects { set_unthrottled: None, wake_at: Some(until) }
        }
        (HoldState::Cooldown { until }, false, false) if now >= until => {
            *state = HoldState::Idle;
            HoldEffects { set_unthrottled: Some(false), wake_at: None }
        }
        (HoldState::Cooldown { until }, false, false) => {
            HoldEffects { set_unthrottled: None, wake_at: Some(until) }
        }
    }
}

/// Synchronously unthrottles `host_id` before dispatching an RPC command or tab open so the
/// engine wakes the tab ahead of CDP calls, and records a one-shot touch for cooldown tracking.
pub(super) fn acquire_now(att: &mut SessionAttachment, app: &mut App, host_id: u64) {
    app.workspace_panes.browser.host.set_tab_unthrottled(host_id, true);
    att.hold_touched.push(host_id);
}

/// Minimum wake floor for [`RpcWake::step`] to avoid spinning on near-due deadlines.
const RPC_WAKE_FLOOR: Duration = Duration::from_millis(10);

/// Explicit timer-arming state for browser RPC polling deadlines so each deadline is scheduled
/// once instead of re-pushing a wake on every poll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RpcWake {
    #[default]
    Idle,
    Armed {
        requested_due: Instant,
        armed_at: Instant,
    },
}

impl RpcWake {
    /// True when this wake is still armed in the future and already covers `want`, including
    /// when a near-due deadline was clamped to `RPC_WAKE_FLOOR` (`armed_at > requested_due`).
    #[inline]
    pub(super) fn covers(self, now: Instant, want: Option<Instant>) -> bool {
        match (self, want) {
            (Self::Idle, None) => true,
            (Self::Armed { requested_due, armed_at }, Some(at)) => {
                armed_at > now && (armed_at <= at || requested_due <= at)
            }
            _ => false,
        }
    }

    /// Earliest due instant tracked by this wake (`None` when `Idle`).
    #[inline]
    pub(super) fn next_due(self) -> Option<Instant> {
        match self {
            Self::Idle => None,
            Self::Armed { requested_due, armed_at } => Some(requested_due.min(armed_at)),
        }
    }

    pub(super) fn step(&mut self, now: Instant, want: Option<Instant>) -> Option<Duration> {
        match (*self, want) {
            (_, None) => {
                *self = Self::Idle;
                None
            }
            (Self::Armed { requested_due, armed_at }, Some(at)) if armed_at > now => {
                if armed_at <= at || requested_due <= at {
                    return None;
                }
                let delay = at.saturating_duration_since(now).max(RPC_WAKE_FLOOR);
                let candidate_armed = now + delay;
                if armed_at <= candidate_armed {
                    // Existing physical wake fires no later than a new 10 ms floor wake: keep it
                    // and tighten `requested_due` so `next_due()` reflects the earlier deadline.
                    *self = Self::Armed { requested_due: requested_due.min(at), armed_at };
                    None
                } else {
                    *self = Self::Armed { requested_due: at, armed_at: candidate_armed };
                    Some(delay)
                }
            }
            (_, Some(at)) => {
                let delay = at.saturating_duration_since(now).max(RPC_WAKE_FLOOR);
                *self = Self::Armed { requested_due: at, armed_at: now + delay };
                Some(delay)
            }
        }
    }
}

/// Tracks per-tab [`HoldState`] entries across all attached RPC sessions.
#[derive(Default)]
pub(super) struct RpcHoldManager {
    states: BTreeMap<u64, HoldState>,
}

impl RpcHoldManager {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// Clears every active/cooldown hold immediately and re-throttles any still-open tabs.
    pub fn clear(&mut self, app: &mut App) {
        for hid in std::mem::take(&mut self.states).into_keys() {
            if app.workspace_panes.browser.host.tab(hid).is_some() {
                app.workspace_panes.browser.host.set_tab_unthrottled(hid, false);
            }
        }
    }

    /// Returns `Some(earliest_cooldown_wake)` when every tracked hold and busy-session agent tab
    /// is already in its steady state (`Active` while ongoing, `Cooldown` with `now < until` while
    /// idle), avoiding per-frame `get_mut(&BROWSER_RPC)` churn during 30 s cooldowns and busy turns.
    /// Caller must already have verified `hold_touched`, `active_commands`, active traces/CPU/heap
    /// recordings are all empty.
    pub fn quiet_wake(
        &self,
        app: &App,
        sessions: &BTreeMap<(ServerKey, String), SessionAttachment>,
        now: Instant,
    ) -> Option<Option<Instant>> {
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        let mut busy_agent_tabs: Vec<u64> = Vec::new();
        for att in sessions.values() {
            if let Some(wid) = att.agent_tab_id.as_deref()
                && let Some(&hid) = att.wire_to_host.get(wid)
                && host.tab(hid).is_some()
                && super::reconcile::session_busy_on(app, &att.server_key, &att.session_id)
            {
                if !self.states.contains_key(&hid) {
                    return None;
                }
                busy_agent_tabs.push(hid);
            }
        }
        let mut earliest: Option<Instant> = None;
        for (&hid, &state) in &self.states {
            if host.tab(hid).is_none() {
                return None;
            }
            let ongoing = busy_agent_tabs.contains(&hid);
            match (state, ongoing) {
                (HoldState::Active, true) => {}
                (HoldState::Cooldown { until }, false) if now < until => {
                    earliest = Some(earliest.map_or(until, |cur| cur.min(until)));
                }
                _ => return None,
            }
        }
        Some(earliest)
    }

    /// Recomputes active RPC holds across all sessions, steps each tab's [`HoldState`],
    /// forwards transitions to `BrowserHost::set_tab_unthrottled`, and returns the earliest
    /// cooldown deadline to schedule on `tx.wake_after`.
    pub fn sync(
        &mut self,
        app: &mut App,
        sessions: &mut BTreeMap<(ServerKey, String), SessionAttachment>,
        now: Instant,
    ) -> Option<Instant> {
        if self.states.is_empty()
            && sessions.values().all(|att| {
                att.hold_touched.is_empty()
                    && att.active_commands.is_empty()
                    && att.trace_recording.as_ref().is_none_or(|r| r.auto_stopped.is_some())
                    && att.cpu_started.values().all(|r| r.auto_stopped.is_some())
                    && att.heap_chunks.is_empty()
                    && att.agent_tab_id.is_none()
            })
        {
            return None;
        }
        // Host tab ids are host-minted `u64`s: `FxHashSet` skips SipHash on every sync.
        let mut ongoing_tabs: FxHashSet<u64> = FxHashSet::default();
        let mut touched_tabs: FxHashSet<u64> = FxHashSet::default();
        for att in sessions.values_mut() {
            for hid in att.hold_touched.drain(..) {
                if app.workspace_panes.browser.host.tab(hid).is_some() {
                    touched_tabs.insert(hid);
                }
            }
            for cmd in &att.active_commands {
                ongoing_tabs.insert(cmd.target_host_tab());
            }
            if let Some(rec) = &att.trace_recording
                && rec.auto_stopped.is_none()
            {
                ongoing_tabs.insert(rec.host_id);
            }
            for (&hid, rec) in &att.cpu_started {
                if rec.auto_stopped.is_none() {
                    ongoing_tabs.insert(hid);
                }
            }
            for &hid in att.heap_chunks.keys() {
                ongoing_tabs.insert(hid);
            }
            // While a session turn is busy, hold only its active `agent_tab_id` awake (not
            // every historical `agent_driven` tab opened earlier in the session).
            if super::reconcile::session_busy_on(app, &att.server_key, &att.session_id)
                && let Some(wire_id) = att.agent_tab_id.as_deref()
                && let Some(&hid) = att.wire_to_host.get(wire_id)
            {
                ongoing_tabs.insert(hid);
            }
        }

        // Drop state for closed tabs; `BrowserHost::close_tab` / `TabClosed` already cleaned up.
        self.states
            .retain(|&hid, _| app.workspace_panes.browser.host.tab(hid).is_some());
        ongoing_tabs.retain(|&hid| app.workspace_panes.browser.host.tab(hid).is_some());
        touched_tabs.retain(|&hid| app.workspace_panes.browser.host.tab(hid).is_some());

        let mut all_tabs: Vec<u64> = self.states.keys().copied().collect();
        for &hid in ongoing_tabs.iter().chain(touched_tabs.iter()) {
            if !self.states.contains_key(&hid) && !all_tabs.contains(&hid) {
                all_tabs.push(hid);
            }
        }

        let mut earliest_wake: Option<Instant> = None;
        for hid in all_tabs {
            let ongoing = ongoing_tabs.contains(&hid);
            let touched = touched_tabs.contains(&hid);
            let state = self.states.entry(hid).or_default();
            let eff = step(state, HoldEvent::Sync { ongoing, touched, now });
            if let Some(unthrottled) = eff.set_unthrottled {
                app.workspace_panes.browser.host.set_tab_unthrottled(hid, unthrottled);
            }
            if let Some(w) = eff.wake_at {
                earliest_wake = Some(earliest_wake.map_or(w, |cur| cur.min(w)));
            }
            if *state == HoldState::Idle {
                self.states.remove(&hid);
            }
        }
        earliest_wake
    }
}
