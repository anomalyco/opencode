//! Steady-state idle pruning for offscreen, text-only `browser-rpc-attach` sessions.
//!
//! Official `packages/app/src/runtime/plugin/host-apis.tsx:557` (`sessions`) keeps every visited
//! session tab attached until that shell tab closes. Intentionally deviates here: each desktop
//! attachment holds a dedicated blocking `browser-rpc-attach` OS thread and TCP socket, so keeping
//! idle text-only background tabs attached indefinitely leaks threads and sockets across multi-tab
//! runs. This module runs a bounded 15 s sweep via `browser_rpc::poll`, prunes text-only
//! (and hibernated-tab-only) offscreen attachments once they remain unfocused and idle for at
//! least 30 s, and caps warm offscreen text-only attachments at `MAX_OFFSCREEN_TEXT_ATTACHMENTS`
//! minus already-attached offscreen busy text-only attachments (oldest-first LRU), while
//! strictly preserving:
//! - the session (and its root) visible in this window (`app.route`, since each window owns its
//!   own independent `BROWSER_RPC` slot),
//! - every running, busy, starting, or unsynced session — and every ancestor of a busy descendant
//!   across both active and parked servers — plus any session with a pending `StartWaiter` gate,
//! - every session owning an active-engine (live, hidden, frozen, or waking) in-app browser tab
//!   (`has_active_engine_browser_tab`),
//! - every session pinned by active-engine wire tabs, previews, outbound results, or active RPC
//!   work (`has_attachment_pin`; cold captures are stashed in `preserved_captures`), and
//! - the remote tunnel owner (including while suspended/reconnecting) while that remote server
//!   owns active-engine remote browser tabs.
//!
//! Pruned tabs preserve server-authoritative `BrowserGrant::Held` (`GrantOnDispose::PreserveServerHeld`)
//! and re-attach lazily on focus (`reconcile_sessions`) or background agent wake
//! (`comes_back::unopened`).

use std::time::Duration;

use opencode_kit::browser_rpc::AttachState;
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rune::time::Instant;
use rustc_hash::{FxHashMap, FxHashSet};

use super::comes_back::{
    GrantOnDispose, MAX_ANCESTOR_DEPTH, dispose_keys, has_active_engine_browser_tab,
    has_attachment_pin, inbox_has_work, is_sse_ready, subagent_busy_or_unsynced,
};
use super::reconcile::session_root_on;
use super::session::SessionAttachment;
use super::{BROWSER_RPC, BrowserRpcState};
use crate::App;

type Key = (ServerKey, String);

/// Interval between periodic steady-state idle sweeps.
const IDLE_SWEEP_INTERVAL: Duration = Duration::from_secs(15);

/// Continuous unfocused/idle duration before a text-only offscreen attachment is pruned.
const IDLE_PRUNE_AFTER: Duration = Duration::from_secs(30);

/// Maximum number of eligible idle, offscreen, text-only attachments kept warm at once
/// (minus already-attached offscreen busy text-only attachments, evicted oldest-first via
/// [`GrantOnDispose::PreserveServerHeld`]).
const MAX_OFFSCREEN_TEXT_ATTACHMENTS: usize = 2;

/// Minimum grace window protecting the single most-recently-left offscreen tab from immediate
/// cap-0 eviction when 2+ offscreen sessions are busy, preventing socket churn on quick A<->B
/// tab switches.
const RECENT_LEAVE_GRACE: Duration = Duration::from_secs(10);

/// Explicit per-attachment idle residency state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum IdleResidency {
    /// Visible in a window, busy/running, or pinned by browser tabs/captures/work.
    #[default]
    Active,
    /// Offscreen, idle, and text-only since `since`.
    OffscreenIdle { since: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdleEvent {
    KeepActive,
    ObserveOffscreenIdle { now: Instant, last_activity: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdleEffect {
    Keep { due: Option<Instant> },
    Prune,
}

fn step_idle(state: &mut IdleResidency, event: IdleEvent) -> IdleEffect {
    match (*state, event) {
        (_, IdleEvent::KeepActive) => {
            *state = IdleResidency::Active;
            IdleEffect::Keep { due: None }
        }
        (IdleResidency::Active, IdleEvent::ObserveOffscreenIdle { now, last_activity }) => {
            let since = now.max(last_activity);
            *state = IdleResidency::OffscreenIdle { since };
            IdleEffect::Keep { due: Some(since + IDLE_PRUNE_AFTER) }
        }
        (IdleResidency::OffscreenIdle { since }, IdleEvent::ObserveOffscreenIdle { now, last_activity }) => {
            let effective_since = since.max(last_activity);
            if now.saturating_duration_since(effective_since) >= IDLE_PRUNE_AFTER {
                IdleEffect::Prune
            } else {
                *state = IdleResidency::OffscreenIdle { since: effective_since };
                IdleEffect::Keep { due: Some(effective_since + IDLE_PRUNE_AFTER) }
            }
        }
    }
}

/// Explicit cadence state machine for periodic idle-attachment sweeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum IdleSweepState {
    #[default]
    Idle,
    /// Next periodic sweep at `next_at`; `wake_at` is `Some(at)` when at least one offscreen
    /// text-only attachment is either waiting to cross `IDLE_PRUNE_AFTER` or temporarily held
    /// active by transient work (e.g. parked/busy session activity), and `None` when nothing
    /// offscreen text-only is attached (zero idle wakes).
    Armed { next_at: Instant, wake_at: Option<Instant> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SweepEvent {
    Poll { now: Instant, has_sessions: bool },
    Observed {
        now: Instant,
        has_sessions: bool,
        earliest_due: Option<Instant>,
        has_watchable_offscreen: bool,
    },
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SweepEffect {
    None,
    Sweep,
}

fn step_sweep(state: &mut IdleSweepState, event: SweepEvent) -> SweepEffect {
    match (*state, event) {
        (_, SweepEvent::Reset)
        | (_, SweepEvent::Poll { has_sessions: false, .. })
        | (_, SweepEvent::Observed { has_sessions: false, .. }) => {
            *state = IdleSweepState::Idle;
            SweepEffect::None
        }
        (IdleSweepState::Idle, SweepEvent::Poll { now, has_sessions: true }) => {
            *state = IdleSweepState::Armed { next_at: now + IDLE_SWEEP_INTERVAL, wake_at: None };
            SweepEffect::None
        }
        (IdleSweepState::Armed { next_at, wake_at }, SweepEvent::Poll { now, has_sessions: true })
            if now >= next_at || wake_at.is_some_and(|w| now >= w) =>
        {
            *state = IdleSweepState::Armed { next_at: now + IDLE_SWEEP_INTERVAL, wake_at: None };
            SweepEffect::Sweep
        }
        (IdleSweepState::Armed { .. }, SweepEvent::Poll { has_sessions: true, .. }) => {
            SweepEffect::None
        }
        (
            prev,
            SweepEvent::Observed { now, has_sessions: true, earliest_due, has_watchable_offscreen },
        ) => {
            let next_at = match prev {
                IdleSweepState::Armed { next_at, .. } if next_at > now => next_at,
                _ => now + IDLE_SWEEP_INTERVAL,
            };
            let wake_at = match (earliest_due, has_watchable_offscreen) {
                (Some(due), true) => Some(due.min(next_at)),
                (Some(due), false) => Some(due),
                (None, true) => Some(next_at),
                (None, false) => None,
            };
            *state = IdleSweepState::Armed { next_at, wake_at };
            SweepEffect::None
        }
    }
}

/// Resets the sweep cadence when all attachments are disposed.
pub(super) fn reset(st: &BrowserRpcState) {
    let mut sweep = st.idle_sweep.get();
    let _ = step_sweep(&mut sweep, SweepEvent::Reset);
    st.idle_sweep.set(sweep);
}

/// Earliest wake deadline for idle pruning, or `None` when no offscreen text-only attachment is
/// attached.
pub(super) fn next_wake(st: &BrowserRpcState) -> Option<Instant> {
    match st.idle_sweep.get() {
        IdleSweepState::Idle => None,
        IdleSweepState::Armed { wake_at, .. } => wake_at,
    }
}

struct SweepContext<'a> {
    active_srv: &'a ServerKey,
    active_synced: bool,
    /// Session (and its root) visible in THIS window (`app.route`) only.
    self_visible: FxHashSet<Key>,
    /// Per-sweep cached SSE readiness for parked servers represented in `st.sessions`.
    parked_sse_ready: FxHashMap<ServerKey, bool>,
    /// Ancestors of running/busy descendants on parked servers (active server uses `subtree_busy`).
    parked_busy_ancestors: FxHashMap<ServerKey, FxHashSet<String>>,
    /// Remote `ServerKey` strings that currently own at least one active-engine remote browser tab.
    remote_servers_with_tabs: FxHashSet<String>,
}

impl<'a> SweepContext<'a> {
    fn build(app: &'a App, st: &BrowserRpcState) -> Self {
        let active_srv = crate::servers::runtime::active(app);
        let active_synced = Tracked::untracked(&app.stops).active_sync.synced();
        let mut self_visible = FxHashSet::default();
        if let crate::Route::Session { server, id } = Tracked::untracked(&app.route) {
            let root = session_root_on(app, server, id);
            self_visible.insert((server.clone(), id.clone()));
            self_visible.insert((server.clone(), root));
        }

        let mut parked_sse_ready: FxHashMap<ServerKey, bool> = FxHashMap::default();
        for (srv, _) in st.sessions.keys() {
            if srv != active_srv {
                parked_sse_ready
                    .entry(srv.clone())
                    .or_insert_with(|| is_sse_ready(app, st, srv));
            }
        }

        let parked_busy_ancestors = collect_parked_busy_ancestors(app, st, active_srv);
        let browser = Tracked::untracked(&app.workspace_panes.browser);
        let mut remote_servers_with_tabs = FxHashSet::default();
        for t in browser.host.tabs() {
            if let browser_pane::ContextKind::RemoteServer { server_id, .. } = &t.context
                && t.has_engine_tab()
                && !t.residency().is_hibernated()
            {
                remote_servers_with_tabs.insert(server_id.clone());
            }
        }

        Self {
            active_srv,
            active_synced,
            self_visible,
            parked_sse_ready,
            parked_busy_ancestors,
            remote_servers_with_tabs,
        }
    }

    fn is_eligible(&self, app: &App, st: &BrowserRpcState, key: &Key, att: &SessionAttachment) -> bool {
        let (srv, sid) = (&key.0, key.1.as_str());
        if self.self_visible.contains(key) {
            return false;
        }
        let sse_ready = srv == self.active_srv || self.parked_sse_ready.get(srv).copied().unwrap_or(false);
        if subagent_busy_or_unsynced(app, key, self.active_srv, self.active_synced, sse_ready) {
            return false;
        }
        if srv == self.active_srv {
            if app.session_busy(sid) || app.subtree_busy(sid) {
                return false;
            }
        } else if self
            .parked_busy_ancestors
            .get(srv)
            .is_some_and(|anc| anc.contains(sid))
        {
            return false;
        }
        if st.start_waiters.iter().any(|w| w.matches(srv, sid)) {
            return false;
        }
        if has_active_engine_browser_tab(app, srv, sid) {
            return false;
        }
        if has_attachment_pin(app, att) {
            return false;
        }
        if self.remote_servers_with_tabs.contains(srv.as_str())
            && st.tunnels.owns_session(srv, sid, att.attach.connection_id())
        {
            return false;
        }
        true
    }
}

/// Collects every ancestor of a busy/running descendant on each parked server represented in
/// `st.sessions` so an idle intermediate parent of a running child on a parked server is never
/// pruned.
fn collect_parked_busy_ancestors(
    app: &App,
    st: &BrowserRpcState,
    active_srv: &ServerKey,
) -> FxHashMap<ServerKey, FxHashSet<String>> {
    let starts = Tracked::untracked(&app.queue.starts);
    let mut parked_srvs: FxHashSet<ServerKey> = FxHashSet::default();
    for (srv, _) in st.sessions.keys() {
        if srv != active_srv {
            parked_srvs.insert(srv.clone());
        }
    }
    let mut out: FxHashMap<ServerKey, FxHashSet<String>> = FxHashMap::default();
    for srv in parked_srvs {
        let mut seeds: FxHashSet<String> = FxHashSet::default();
        for (k_srv, sid) in st.sessions.keys() {
            if *k_srv == srv && starts.has(sid) {
                seeds.insert(sid.clone());
            }
        }
        let idles: FxHashMap<String, Option<i64>> = crate::servers::runtime::with_parked_session_data(
            app,
            &srv,
            |sessions, _| sessions.iter().map(|s| (s.id.to_string(), s.idle.get())).collect(),
        )
        .unwrap_or_default();
        crate::servers::runtime::with_parked_browser_rpc_data(
            app,
            &srv,
            |synced, running, inboxes, pending, requests| {
                if !synced {
                    return;
                }
                for sid in running {
                    seeds.insert(sid.clone());
                }
                for (sid, inbox) in inboxes {
                    let last_idle = idles.get(sid).copied().flatten();
                    if inbox_has_work(inbox, running.contains(sid), starts.has(sid), last_idle) {
                        seeds.insert(sid.clone());
                    }
                }
                for p in pending {
                    seeds.insert(p.session().to_owned());
                }
                for (sid, _) in requests {
                    seeds.insert(sid.clone());
                }
            },
        );
        if seeds.is_empty() {
            continue;
        }
        let mut ancestors: FxHashSet<String> = FxHashSet::default();
        crate::servers::runtime::with_parked_session_data(app, &srv, |sessions, _| {
            for seed in &seeds {
                let mut cur = seed.as_str();
                for _ in 0..MAX_ANCESTOR_DEPTH {
                    let Some(parent) = sessions
                        .iter()
                        .find(|s| s.id == cur)
                        .and_then(|s| s.parent.as_deref())
                        .filter(|p| !p.is_empty() && *p != cur)
                    else {
                        break;
                    };
                    if !ancestors.insert(parent.to_owned()) {
                        break;
                    }
                    cur = parent;
                }
            }
        });
        if !ancestors.is_empty() {
            out.insert(srv, ancestors);
        }
    }
    out
}

struct ObserveOut {
    drop_keys: Vec<Key>,
    earliest_due: Option<Instant>,
    has_watchable_offscreen: bool,
}

struct EligibleKept {
    key: Key,
    idle_since: Instant,
    last_activity: Instant,
    due: Instant,
}

fn observe_sessions(app: &App, st: &BrowserRpcState, now: Instant, allow_prune: bool) -> ObserveOut {
    let ctx = SweepContext::build(app, st);
    let mut drop_keys = Vec::new();
    let mut eligible_kept: Vec<EligibleKept> = Vec::new();
    let mut offscreen_busy_text = 0usize;
    let mut has_watchable_offscreen = false;

    for (key, att) in &st.sessions {
        let mut res = att.idle.get();
        let eligible = ctx.is_eligible(app, st, key, att);
        let ev = if eligible {
            IdleEvent::ObserveOffscreenIdle { now, last_activity: att.last_activity }
        } else {
            IdleEvent::KeepActive
        };
        let mut push_kept = |res: IdleResidency, due: Instant| {
            let idle_since = match res {
                IdleResidency::OffscreenIdle { since } => since.max(att.last_activity),
                // Unreachable after `ObserveOffscreenIdle` (always transitions to `OffscreenIdle`).
                IdleResidency::Active => att.last_activity,
            };
            eligible_kept.push(EligibleKept {
                key: key.clone(),
                idle_since,
                last_activity: att.last_activity,
                due,
            });
        };
        match step_idle(&mut res, ev) {
            IdleEffect::Prune if allow_prune => drop_keys.push(key.clone()),
            IdleEffect::Prune => push_kept(res, now),
            IdleEffect::Keep { due } => {
                if let Some(d) = due {
                    push_kept(res, d);
                } else if !ctx.self_visible.contains(key) && !has_active_engine_browser_tab(app, &key.0, &key.1) {
                    let holds_live_attach = matches!(
                        att.attach.state,
                        AttachState::Connecting { .. } | AttachState::Attached { .. }
                    );
                    if holds_live_attach
                        && !has_attachment_pin(app, att)
                        && !(ctx.remote_servers_with_tabs.contains(key.0.as_str())
                            && st.tunnels.owns_session(&key.0, &key.1, att.attach.connection_id()))
                    {
                        offscreen_busy_text = offscreen_busy_text.saturating_add(1);
                    }
                    // Offscreen in this window without an active-engine browser tab, currently held
                    // active by a transient guard (e.g. parked/busy activity): wake on the next
                    // 15 s cadence so we notice when that guard clears.
                    has_watchable_offscreen = true;
                }
            }
        }
        att.idle.set(res);
    }

    let base_cap = MAX_OFFSCREEN_TEXT_ATTACHMENTS.saturating_sub(offscreen_busy_text);
    if eligible_kept.len() > base_cap {
        // `key` is unique per attachment, so the unstable sort stays deterministic.
        eligible_kept.sort_unstable_by(|a, b| {
            a.idle_since
                .cmp(&b.idle_since)
                .then_with(|| a.last_activity.cmp(&b.last_activity))
                .then_with(|| a.key.cmp(&b.key))
        });
        let effective_cap = if base_cap == 0
            && let Some(newest) = eligible_kept.last_mut()
            && now.saturating_duration_since(newest.idle_since) < RECENT_LEAVE_GRACE
        {
            newest.due = newest.due.min(newest.idle_since + RECENT_LEAVE_GRACE);
            1
        } else {
            base_cap
        };
        let excess = eligible_kept.len().saturating_sub(effective_cap);
        for entry in eligible_kept.drain(..excess) {
            drop_keys.push(entry.key);
        }
    }

    let earliest_due = eligible_kept.iter().map(|e| e.due).min();
    ObserveOut { drop_keys, earliest_due, has_watchable_offscreen }
}

/// Observes current offscreen/idle state on structural reconcile changes (tab switch, agent
/// finish, browser tab close) so leaving a tab starts its 30 s idle clock immediately and
/// enforces [`MAX_OFFSCREEN_TEXT_ATTACHMENTS`] via oldest-first LRU eviction.
pub(super) fn sync_on_reconcile(app: &mut App, now: Instant) -> bool {
    let obs = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        if st.sessions.is_empty() {
            reset(st);
            return false;
        }
        observe_sessions(app, st, now, false)
    };
    let evicted = !obs.drop_keys.is_empty();
    if evicted {
        dispose_keys(app, obs.drop_keys, GrantOnDispose::PreserveServerHeld);
    }
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    let mut sweep = st.idle_sweep.get();
    let _ = step_sweep(
        &mut sweep,
        SweepEvent::Observed {
            now,
            has_sessions: !st.sessions.is_empty(),
            earliest_due: obs.earliest_due,
            has_watchable_offscreen: obs.has_watchable_offscreen,
        },
    );
    st.idle_sweep.set(sweep);
    evicted
}

/// Runs the O(1) cadence check on every `browser_rpc::poll` and, once due, sweeps and prunes
/// text-only offscreen attachments that have remained idle for at least [`IDLE_PRUNE_AFTER`] or
/// exceed [`MAX_OFFSCREEN_TEXT_ATTACHMENTS`].
pub(super) fn poll(app: &mut App, now: Instant) -> bool {
    if !app.live() || !app.browser_rpc_enabled() {
        return false;
    }
    {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        let mut sweep = st.idle_sweep.get();
        let eff = step_sweep(&mut sweep, SweepEvent::Poll { now, has_sessions: !st.sessions.is_empty() });
        st.idle_sweep.set(sweep);
        if eff == SweepEffect::None {
            return false;
        }
    }

    let obs = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        observe_sessions(app, st, now, true)
    };

    let pruned = !obs.drop_keys.is_empty();
    if pruned {
        dispose_keys(app, obs.drop_keys, GrantOnDispose::PreserveServerHeld);
    }

    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    let mut sweep = st.idle_sweep.get();
    let _ = step_sweep(
        &mut sweep,
        SweepEvent::Observed {
            now,
            has_sessions: !st.sessions.is_empty(),
            earliest_due: obs.earliest_due,
            has_watchable_offscreen: obs.has_watchable_offscreen,
        },
    );
    st.idle_sweep.set(sweep);
    pruned
}
