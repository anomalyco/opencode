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

/// Monotonic invalidation epoch for `GoalDormancy`, bumped on SSE `rpc.opencode.goal.changed`,
/// reconnect invalidations, server switches, non-null goal responses, and plugin resets so stale
/// in-flight `opencode.goal/get` RPC replies cannot overwrite newer state.
pub(crate) fn goal_epoch(app: &App) -> u64 {
    rune::Tracked::untracked(&app.plugins).dormant.active.goal_epoch.get()
}

pub(crate) fn bump_goal_epoch(app: &App) {
    let plugins = rune::Tracked::untracked(&app.plugins);
    bump_goal_epoch_host(plugins);
}

fn bump_goal_epoch_host(plugins: &crate::plugin_host::PluginHost) {
    let cell = &plugins.dormant.active.goal_epoch;
    cell.set(cell.get().wrapping_add(1));
}

/// Whether dormant bundled `goal` needs to wake to probe `session` on the active server.
/// Offline/fixture windows, disconnected links (`reconnect::down`), sessions whose rapid-repeat
/// route side effects are still settling, and sessions with a fresh confirmed no-goal entry stay
/// asleep until an SSE event, reconnect, settle timer, or TTL expiry invalidates them.
pub(crate) fn goal_needs_wake(app: &App, session: &str) -> bool {
    if !app.live() || crate::reconnect::down(app) {
        return false;
    }
    let active = crate::servers::runtime::active(app);
    if crate::session::meta::open::is_side_effects_armed(app, active, session) {
        return false;
    }
    let srv = services::session::server_id(active);
    let now = *app.clock;
    !rune::Tracked::untracked(&app.plugins)
        .dormant
        .active
        .goal_empty
        .borrow()
        .is_confirmed_empty(&srv, session, now)
}

/// Records an authoritative `POST /api/rpc/opencode.goal/get` outcome as soon as it settles so
/// cycling across confirmed no-goal sessions keeps `goal` dormant without waiting for the 45 s
/// active-sleep sweep, while preserving the `reconnect::down` gate, active-server scope, TTL,
/// capacity caps, and epoch guard against newer SSE or reconnect invalidations.
pub(crate) fn note_goal_settled(
    app: &App,
    server_id: &str,
    session_id: &str,
    epoch: u64,
    is_empty: bool,
) {
    let plugins = rune::Tracked::untracked(&app.plugins);
    if plugins.dormant.active.goal_epoch.get() != epoch {
        return;
    }
    if !is_empty {
        bump_goal_epoch_host(plugins);
        let _ = plugins
            .dormant
            .active
            .goal_empty
            .borrow_mut()
            .step(GoalEvent::InvalidateSession { server_id, session_id });
        return;
    }
    if !app.live() || crate::reconnect::down(app) {
        return;
    }
    let active_srv = services::session::server_id(crate::servers::runtime::active(app));
    if active_srv != server_id {
        return;
    }
    let _ = plugins
        .dormant
        .active
        .goal_empty
        .borrow_mut()
        .step(GoalEvent::NoteEmpty { server_id, session_id, now: *app.clock });
}

fn collect_file_viewers(app: &App, file_instances: &[&str], plugins: &mut Vec<String>) {
    if file_instances.is_empty() {
        return;
    }
    if !plugins.iter().any(|p| p == "review") {
        plugins.push("review".to_owned());
    }
    let host = rune::Tracked::untracked(&app.plugins);
    for (id, a) in &host.dormant.asleep {
        if super::first_screen::needs_file_viewer(&a.record, file_instances) && !plugins.contains(id) {
            plugins.push(id.clone());
        }
    }
    let has_file_path = file_instances.iter().any(|inst| inst.starts_with("//") && inst.len() > 2);
    if has_file_path {
        for f in host.boot.later() {
            let id = &f.manifest.id;
            if !super::sources::contributions(id).contains(&"FileViewer") || plugins.contains(id) {
                continue;
            }
            let matches = super::sources::files_hash(id, &f.origin, f.tier)
                .and_then(|h| host.dormant.kept(id, &h))
                .is_none_or(|rec| super::first_screen::needs_file_viewer(rec, file_instances));
            if matches {
                plugins.push(id.clone());
            }
        }
    }
}

/// Wakes dormant or deferred plugins owning stored tabs (plus `review` and matching file viewers
/// when a `file` tab is present) in `session`'s side/split (`bottom == false`) or bottom
/// (`bottom == true`) pane before it opens.
pub(crate) fn wake_for_pane(app: &mut App, session: &str, bottom: bool) {
    let side_state = app.kernel.slots.untracked(&crate::panels::SIDE);
    let Some(side) = side_state.sessions.get(app.panel_root(session)) else {
        return;
    };
    let tabs = &side.tab_state.tabs;
    let mut plugins: Vec<String> = Vec::new();
    let mut file_instances: Vec<String> = Vec::new();
    for k in &tabs.all {
        let is_bottom =
            tabs.panes.get(k).copied().unwrap_or(crate::panels::SessionPane::Side) == crate::panels::SessionPane::Bottom;
        if is_bottom != bottom {
            continue;
        }
        if let Some((owner, inst)) = crate::panels::tabs::split_panel_key(k) {
            if !plugins.iter().any(|p| p == owner) {
                plugins.push(owner.to_owned());
            }
            if owner == "file" {
                file_instances.push(inst.to_owned());
            }
        }
    }
    if !file_instances.is_empty() {
        let refs: Vec<&str> = file_instances.iter().map(String::as_str).collect();
        collect_file_viewers(app, &refs, &mut plugins);
    }
    for id in plugins {
        let _ = super::boot::ensure_plugin_running(app, &id);
    }
}

/// Fast untracked check for whether any dormant plugin owns a currently visible side/split/bottom
/// pane tab on the active session (catch-all safety net for pane opens outside `features/panels`,
/// such as `shared_side_panel` toggles, `restore_rest`, or browser openers).
pub(super) fn has_shown_dormant_pane(app: &App) -> bool {
    let asleep = &rune::Tracked::untracked(&app.plugins).dormant.asleep;
    if asleep.is_empty() || app.narrow() {
        return false;
    }
    let crate::Route::Session { id: session, .. } = rune::Tracked::untracked(&app.route) else {
        return false;
    };
    let side_state = app.kernel.slots.untracked(&crate::panels::SIDE);
    let Some(side) = side_state.sessions.get(app.panel_root(session)) else {
        return false;
    };
    let side_open = if rune::Tracked::untracked(&app.settings).shared_side_panel {
        side_state.shared_open.unwrap_or(false)
    } else {
        side.visibility.open()
    };
    if !side_open && !side.bottom_open {
        return false;
    }
    let tabs = &side.tab_state.tabs;
    let mut file_instances: Vec<&str> = Vec::new();
    for k in &tabs.all {
        let visible = match tabs.panes.get(k).copied().unwrap_or(crate::panels::SessionPane::Side) {
            crate::panels::SessionPane::Bottom => side.bottom_open,
            _ => side_open,
        };
        if !visible {
            continue;
        }
        if let Some((owner, inst)) = crate::panels::tabs::split_panel_key(k) {
            if asleep.contains_key(owner) {
                return true;
            }
            if owner == "file" {
                if asleep.contains_key("review") {
                    return true;
                }
                file_instances.push(inst);
            }
        }
    }
    !file_instances.is_empty()
        && asleep.values().any(|a| super::first_screen::needs_file_viewer(&a.record, &file_instances))
}

/// Wakes any dormant plugin owning a currently visible side/split/bottom pane tab on the active
/// session (including `review` and matching `file_viewers` when a `file` tab is visible).
pub(super) fn wake_shown_pane_plugins(app: &mut App) -> bool {
    if !has_shown_dormant_pane(app) {
        return false;
    }
    let crate::Route::Session { id: session, .. } = rune::Tracked::untracked(&app.route) else {
        return false;
    };
    let session = session.clone();
    let shown = super::first_screen::shown_panel_tabs(app, &session);
    let asleep = &rune::Tracked::untracked(&app.plugins).dormant.asleep;
    let mut ids: Vec<String> = Vec::new();
    let mut file_instances: Vec<&str> = Vec::new();
    for (owner, inst) in shown {
        if asleep.contains_key(owner) && !ids.iter().any(|p| p == owner) {
            ids.push(owner.to_owned());
        }
        if owner == "file" {
            if asleep.contains_key("review") && !ids.iter().any(|p| p == "review") {
                ids.push("review".to_owned());
            }
            file_instances.push(inst);
        }
    }
    if !file_instances.is_empty() {
        for (id, a) in asleep {
            if super::first_screen::needs_file_viewer(&a.record, &file_instances) && !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }
    let mut woke = false;
    for id in ids {
        woke |= super::dormant::wake(app, &id, super::dormant::Why::Use);
    }
    woke
}

/// Whether a panel launcher surface (`+` menu, empty side pane, or an open New tab view) is
/// currently visible for `session`. Prevents `panels::asleep_launchers` from waking dormant
/// plugins when `resolve_side_region` runs while side/bottom panes are closed.
pub(crate) fn launchers_visible(app: &App, session: &str) -> bool {
    if app.narrow() {
        return false;
    }
    let side_state = app.kernel.slots.untracked(&crate::panels::SIDE);
    if matches!(side_state.menu, crate::panels::SideMenu::Add { .. }) {
        return true;
    }
    let root = app.panel_root(session);
    let bottom_adding = side_state.sessions.get(root).is_some_and(|st| st.bottom_open)
        && side_state
            .adding
            .iter()
            .any(|n| n.session_id == root && n.pane == crate::panels::SessionPane::Bottom);
    bottom_adding || super::dormant::shows_launchers(app, session)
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
    bump_goal_epoch_host(plugins);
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
    if app.live()
        && (crate::reconnect::down(app)
            || crate::session::meta::open::is_side_effects_armed(app, crate::servers::runtime::active(app), session))
    {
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
            bump_goal_epoch_host(plugins);
            let mut empty = plugins.dormant.active.goal_empty.borrow_mut();
            match (sid, is_null_goal) {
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
