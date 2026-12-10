//! Explicit dormancy state machine, workspace-scoped retained badge tracking, and server-event
//! wake routing for dormant bundled plugins (`goal` and `usage`).
//!
//! Keeps `goal` asleep on sessions confirmed to have no `/goal` (bounded by entry count, byte
//! ceiling, and TTL) and keeps `usage` asleep while the Model Picker is closed, waking either on
//! matching SSE events so live `/goal` pills and `opencode#66845` low-credit / Go usage indicators
//! stay current.

use std::collections::{BTreeMap, VecDeque};

use crate::App;
use crate::plugin_host::services;

/// Maximum `(server_id, session_id)` pairs remembered as confirmed no-goal sessions.
const MAX_GOAL_EMPTY_ENTRIES: usize = 64;
/// Maximum heap bytes retained by confirmed no-goal entries.
const MAX_GOAL_EMPTY_BYTES: usize = 16 * 1024;
/// Minimum capacity retained after shrink hysteresis.
const GOAL_EMPTY_MIN_CAP: usize = 16;
/// Bounded TTL (seconds) for confirmed no-goal entries so a transient failed RPC while SSE stays
/// up cannot hide a goal indefinitely.
const GOAL_EMPTY_TTL_SECS: f64 = 600.0;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct EmptyGoalEntry {
    server_id: String,
    session_id: String,
    confirmed_at: f64,
}

impl EmptyGoalEntry {
    fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.server_id.capacity())
            .saturating_add(self.session_id.capacity())
    }

    fn fresh_at(&self, now: f64) -> bool {
        now >= self.confirmed_at && now - self.confirmed_at < GOAL_EMPTY_TTL_SECS
    }
}

/// Explicit state machine tracking confirmed no-goal `(server_id, session_id)` entries for
/// dormant `goal` window-VM suppression.
#[derive(Default)]
pub(super) enum GoalDormancy {
    #[default]
    Empty,
    Tracking {
        entries: VecDeque<EmptyGoalEntry>,
        bytes: usize,
    },
}

pub(super) enum GoalEvent<'a> {
    NoteEmpty { server_id: &'a str, session_id: &'a str, now: f64 },
    InvalidateSession { server_id: &'a str, session_id: &'a str },
    InvalidateServer { server_id: &'a str },
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GoalEffect {
    None,
    Changed,
}

impl GoalDormancy {
    pub(super) fn is_confirmed_empty(&self, server_id: &str, session_id: &str, now: f64) -> bool {
        match self {
            Self::Empty => false,
            Self::Tracking { entries, .. } => entries
                .iter()
                .any(|e| e.server_id == server_id && e.session_id == session_id && e.fresh_at(now)),
        }
    }

    pub(super) fn step(&mut self, event: GoalEvent<'_>) -> GoalEffect {
        match event {
            GoalEvent::Clear => match self {
                Self::Empty => GoalEffect::None,
                Self::Tracking { .. } => {
                    *self = Self::Empty;
                    GoalEffect::Changed
                }
            },
            GoalEvent::InvalidateSession { server_id, session_id } => {
                self.retain_entries(|e| !(e.server_id == server_id && e.session_id == session_id))
            }
            GoalEvent::InvalidateServer { server_id } => {
                self.retain_entries(|e| e.server_id != server_id)
            }
            GoalEvent::NoteEmpty { server_id, session_id, now } => {
                let mut entries = match std::mem::replace(self, Self::Empty) {
                    Self::Empty => VecDeque::new(),
                    Self::Tracking { entries, .. } => entries,
                };
                entries.retain(|e| {
                    e.fresh_at(now) && !(e.server_id == server_id && e.session_id == session_id)
                });
                let mut bytes: usize = entries.iter().map(EmptyGoalEntry::heap_bytes).sum();
                let entry = EmptyGoalEntry {
                    server_id: server_id.to_owned(),
                    session_id: session_id.to_owned(),
                    confirmed_at: now,
                };
                let entry_bytes = entry.heap_bytes();
                while entries.len() >= MAX_GOAL_EMPTY_ENTRIES
                    || (!entries.is_empty() && bytes.saturating_add(entry_bytes) > MAX_GOAL_EMPTY_BYTES)
                {
                    if let Some(evicted) = entries.pop_front() {
                        bytes = bytes.saturating_sub(evicted.heap_bytes());
                    }
                }
                if entry_bytes <= MAX_GOAL_EMPTY_BYTES {
                    bytes = bytes.saturating_add(entry_bytes);
                    entries.push_back(entry);
                }
                *self = if entries.is_empty() {
                    Self::Empty
                } else {
                    Self::Tracking { entries, bytes }
                };
                GoalEffect::Changed
            }
        }
    }

    fn retain_entries(&mut self, keep: impl Fn(&EmptyGoalEntry) -> bool) -> GoalEffect {
        let Self::Tracking { entries, bytes } = self else {
            return GoalEffect::None;
        };
        let before = entries.len();
        entries.retain(keep);
        if entries.len() == before {
            return GoalEffect::None;
        }
        if entries.is_empty() {
            *self = Self::Empty;
            return GoalEffect::Changed;
        }
        *bytes = entries.iter().map(EmptyGoalEntry::heap_bytes).sum();
        if entries.capacity() > MAX_GOAL_EMPTY_ENTRIES
            && entries.len().saturating_mul(4) <= entries.capacity()
        {
            entries.shrink_to(entries.len().max(GOAL_EMPTY_MIN_CAP));
        }
        GoalEffect::Changed
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Tracking { entries, bytes } => {
                let extra_slots = entries
                    .capacity()
                    .saturating_sub(entries.len())
                    .saturating_mul(std::mem::size_of::<EmptyGoalEntry>());
                bytes.saturating_add(extra_slots)
            }
        }
    }
}

/// Whether dormant bundled `goal` needs to wake to probe `session` on the active server.
/// Offline/fixture windows, disconnected links (`reconnect::down`), and sessions with a fresh
/// confirmed no-goal entry stay asleep until an SSE event, reconnect, or TTL expiry invalidates them.
pub(crate) fn goal_needs_wake(app: &App, session: &str) -> bool {
    if !app.live() || crate::reconnect::down(app) {
        return false;
    }
    let srv = services::session::server_id(crate::servers::runtime::active(app));
    let now = *app.clock;
    !rune::Tracked::untracked(&app.plugins)
        .dormant
        .active
        .goal_empty
        .borrow()
        .is_confirmed_empty(&srv, session, now)
}

/// Records the active session as confirmed no-goal when `goal` sleeps after sitting idle on a
/// live, connected session with a fresh evaluated `None` pill answer.
pub(super) fn note_goal_slept(app: &App) {
    if !app.live() || crate::reconnect::down(app) {
        return;
    }
    let crate::Route::Session { id: session, .. } = rune::Tracked::untracked(&app.route) else {
        return;
    };
    let srv = services::session::server_id(crate::servers::runtime::active(app));
    let now = *app.clock;
    let _ = rune::Tracked::untracked(&app.plugins)
        .dormant
        .active
        .goal_empty
        .borrow_mut()
        .step(GoalEvent::NoteEmpty { server_id: &srv, session_id: session, now });
}

/// Discards pre-reconnect buffered `rpc.opencode.goal.changed` events for `server`, clears cached
/// no-goal entries for `server`, and wakes dormant `goal` when a session on `server` is active.
pub(crate) fn invalidate_goal_server(app: &App, server: &opencode_kit::servers::ServerKey) {
    let srv = services::session::server_id(server);
    let plugins = rune::Tracked::untracked(&app.plugins);
    if let Some(asleep) = plugins.dormant.asleep.get("goal") {
        asleep
            .events
            .borrow_mut()
            .retain(|(s, ty, _)| !(s == &srv && ty == "rpc.opencode.goal.changed"));
    }
    let _ = plugins
        .dormant
        .active
        .goal_empty
        .borrow_mut()
        .step(GoalEvent::InvalidateServer { server_id: &srv });
    if plugins.dormant.asleep.contains_key("goal")
        && app.live()
        && !crate::reconnect::down(app)
        && app.active_session_id().is_some()
        && server == crate::servers::runtime::active(app)
    {
        super::dormant::want_now(app, "goal");
    }
}

/// Approximate heap bytes retained by `badge_scopes`.
pub(super) fn badge_scopes_bytes(scopes: &BTreeMap<String, (String, String)>) -> usize {
    let mut total = scopes.len().saturating_mul(std::mem::size_of::<(String, (String, String))>());
    for (id, (srv, dir)) in scopes {
        total = total
            .saturating_add(id.capacity())
            .saturating_add(srv.capacity())
            .saturating_add(dir.capacity());
    }
    total
}

/// Records or clears the `(server_id, composer_directory)` scope for `plugin`'s published model
/// badges / Go usage so retained entries are never shown in a different workspace while dormant.
pub(crate) fn note_badge_scope(app: &App, plugin: &str) {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let has_any = plugins.model_badges.contains_key(plugin) || plugins.go_usage.contains_key(plugin);
    let mut scopes = plugins.dormant.active.badge_scopes.borrow_mut();
    if has_any {
        let srv = services::session::server_id(crate::servers::runtime::active(app));
        let dir = app.composer_directory().to_owned();
        scopes.insert(plugin.to_owned(), (srv, dir));
    } else {
        scopes.remove(plugin);
    }
}

/// Clears retained `model_badges` / `go_usage` for any dormant plugin whose recorded
/// `(server_id, directory)` scope no longer matches the active composer workspace.
pub(crate) fn prune_mismatched_badges(app: &mut App) {
    let plugins = rune::Tracked::untracked(&app.plugins);
    if plugins.dormant.active.badge_scopes.borrow().is_empty() {
        return;
    }
    let cur_srv = services::session::server_id(crate::servers::runtime::active(app));
    let cur_dir = app.composer_directory();
    let stale: Vec<String> = plugins
        .dormant
        .active
        .badge_scopes
        .borrow()
        .iter()
        .filter(|(id, (srv, dir))| {
            plugins.dormant.asleep.contains_key(id.as_str())
                && (srv.as_str() != cur_srv.as_str() || dir.as_str() != cur_dir)
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in stale {
        app.plugins.clear_model_badges(&id, None);
    }
}

/// Whether plugin `i`'s composer pills keep it awake on `session`. Bundled `goal` stays pinned
/// while disconnected (`reconnect::down`, preventing unrecorded sleep/wake churn), whenever
/// `pill_answers` has a missing or stale version (`composer_pill_fresh`), or while any pill is
/// visible; it sleeps only once evaluated fresh as `None`.
pub(super) fn has_visible_composer_pill(
    app: &App,
    i: usize,
    id: &str,
    session: &str,
    record: &opencode_plugin_runtime::dormant::Record,
) -> bool {
    if !record.window.get("composer_pills").is_some_and(|es| !es.is_empty()) {
        return false;
    }
    if id != "goal" {
        return true;
    }
    if app.live() && crate::reconnect::down(app) {
        return true;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let p = &plugins.list[i];
    let c = p.half.contribs.borrow();
    if c.composer_pills.is_empty() {
        return false;
    }
    let directory = app.session(session).map_or("", |s| s.directory.as_str());
    let answers = plugins.pill_answers.borrow();
    c.composer_pills.iter().any(|pill| {
        answers
            .iter()
            .find(|((k, sid), e)| {
                *k == pill.key
                    && sid == session
                    && crate::plugin_host::ui::slots::composer_pill_fresh(app, p, directory, e)
            })
            .is_none_or(|(_, e)| e.value.is_some())
    })
}

fn event_payload(data: &serde_json::Value) -> &serde_json::Value {
    if data.is_object()
        && data.get("sessionID").is_none()
        && let Some(inner) = data.get("data").filter(|v| v.is_object())
    {
        return inner;
    }
    data
}

/// Whether dormant `usage` has retained Console model budgets or OpenCode Go usage that should
/// refresh on `session.execution.succeeded` (startup `ensureLimitsForActiveModel()` handles
/// Console-served models, and catch-up `session.execution.succeeded` handles Go-only models).
fn usage_should_wake_on_execution(app: &App) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins
        .model_badges
        .get("usage")
        .is_some_and(|(_, m)| m.values().any(|(_, _, left)| left.is_some()))
        || plugins.go_usage.contains_key("usage")
}

/// Handles dormant wake triggers for `rpc.opencode.goal.changed` and `session.execution.succeeded`.
pub(crate) fn on_server_event(app: &App, srv: &str, ty: &str, data: &serde_json::Value) {
    match ty {
        "rpc.opencode.goal.changed" => {
            let payload = event_payload(data);
            let sid = payload.get("sessionID").and_then(serde_json::Value::as_str);
            let is_null_goal = matches!(payload.get("goal"), Some(serde_json::Value::Null));
            let plugins = rune::Tracked::untracked(&app.plugins);
            let goal_asleep = plugins.dormant.asleep.contains_key("goal");
            let mut empty = plugins.dormant.active.goal_empty.borrow_mut();
            match (sid, is_null_goal && goal_asleep) {
                (Some(s), true) if app.live() && !crate::reconnect::down(app) => {
                    let _ = empty.step(GoalEvent::NoteEmpty { server_id: srv, session_id: s, now: *app.clock });
                }
                (Some(s), _) => {
                    let _ = empty.step(GoalEvent::InvalidateSession { server_id: srv, session_id: s });
                }
                (None, _) => {
                    let _ = empty.step(GoalEvent::InvalidateServer { server_id: srv });
                }
            }
            drop(empty);
            if !goal_asleep || is_null_goal {
                return;
            }
            let window_srv = services::session::server_id(&crate::servers::runtime::desired(app));
            let on_routed = srv == window_srv && sid.is_none_or(|s| app.active_session_id() == Some(s));
            if on_routed {
                super::dormant::want_now(app, "goal");
            }
        }
        "session.execution.succeeded" => {
            let plugins = rune::Tracked::untracked(&app.plugins);
            if !plugins.dormant.asleep.contains_key("usage") || !usage_should_wake_on_execution(app) {
                return;
            }
            let window_srv = services::session::server_id(&crate::servers::runtime::desired(app));
            if srv != window_srv {
                return;
            }
            let payload = event_payload(data);
            let sid = payload.get("sessionID").and_then(serde_json::Value::as_str);
            if sid.is_some() && sid == app.active_session_id() {
                super::dormant::want_now(app, "usage");
            }
        }
        _ => {}
    }
}
