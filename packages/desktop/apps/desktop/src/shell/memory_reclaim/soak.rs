//! Long-soak retention helpers for `memory_reclaim`: complete kept-session seeding (covering
//! unavailable servers, sibling windows, and ancestor chains of active/running/pending/inbox
//! sessions) and maintenance pruning of window-local and shared side tables.

use std::collections::HashSet;

use opencode_kit::servers::ServerKey;
use rune::Tracked;

use crate::{App, Route, windows};

/// Seeds `keep_servers`, `kept_ids`, and `live_flag_dirs` from every window tab (including
/// unavailable servers whose parked half was removed in `refit`), active route, opening hold,
/// and sibling windows' shown sessions.
pub(super) fn seed_window_kept(
    s: &App,
    win_id: &str,
    keep_servers: &mut Vec<ServerKey>,
    kept_ids: &mut HashSet<String>,
    live_flag_dirs: &mut Vec<(ServerKey, String)>,
) {
    let mut add_srv = |srv: &ServerKey| {
        if !keep_servers.contains(srv) {
            keep_servers.push(srv.clone());
        }
    };
    for tab in Tracked::untracked(&s.tabs) {
        add_srv(&tab.server);
        if !tab.is_draft() {
            kept_ids.insert(tab.id.clone());
        }
        if !tab.directory.is_empty() {
            live_flag_dirs.push((tab.server.clone(), tab.directory.clone()));
        }
    }
    if let Route::Session { server, id } = Tracked::untracked(&s.route) {
        add_srv(server);
        kept_ids.insert(id.clone());
    }
    if let Some(o) = Tracked::untracked(&s.opening) {
        kept_ids.insert(o.id.clone());
        if let Route::Session { server, id } = &o.from {
            add_srv(server);
            kept_ids.insert(id.clone());
        }
    }
    kept_ids.extend(windows::other_windows_all_shown(win_id));
}

/// Collects ancestor chains (`s.ancestors`) of open tabs, routed/opening/sibling-shown sessions,
/// running sessions, pending permission/form requests, active inboxes, and unresolved
/// starts/stops/unsent prompts on `active_server` (matching `tab_hibernate::sweep`).
pub(super) fn collect_server_ancestor_holds(
    s: &App,
    active_server: &ServerKey,
    other_shown: &[String],
    kept_ids: &mut HashSet<String>,
    live_flag_dirs: &mut Vec<(ServerKey, String)>,
) -> HashSet<String> {
    let _paused = rune::tracked::Paused::new();
    let mut holds = HashSet::new();
    let mut chain = |id: &str| {
        for anc in s.ancestors(id) {
            if holds.insert(anc.to_owned()) {
                kept_ids.insert(anc.to_owned());
                if let Some(info) = s.session_untracked(anc)
                    && !info.directory.is_empty()
                {
                    live_flag_dirs.push((active_server.clone(), info.directory.to_string()));
                }
            }
        }
    };
    for tab in Tracked::untracked(&s.tabs) {
        if !tab.is_draft() && tab.server == *active_server {
            chain(&tab.id);
        }
    }
    if let Route::Session { server, id } = Tracked::untracked(&s.route)
        && *server == *active_server
    {
        chain(id);
    }
    if let Some(o) = Tracked::untracked(&s.opening) {
        chain(&o.id);
        if let Route::Session { server, id } = &o.from
            && *server == *active_server
        {
            chain(id);
        }
    }
    for id in other_shown {
        chain(id);
    }
    for id in Tracked::untracked(&s.running) {
        chain(id);
    }
    for (id, inbox) in Tracked::untracked(&s.inboxes) {
        if !inbox.items.is_empty() || inbox.compaction.is_some() {
            chain(id);
        }
    }
    for p in Tracked::untracked(&s.pending) {
        if !p.session().is_empty() && p.session() != "global" {
            chain(p.session());
        }
    }
    for (sid, _) in Tracked::untracked(&s.requests) {
        if !sid.is_empty() && sid != "global" {
            chain(sid);
        }
    }
    let (starts, stops, unsent) = (
        Tracked::untracked(&s.queue.starts),
        Tracked::untracked(&s.stops),
        Tracked::untracked(&s.unsent),
    );
    for sid in Tracked::untracked(&s.transcripts).keys() {
        if starts.has(sid) || stops.has(sid) || unsent.has_unresolved_for_session(sid) {
            chain(sid);
        }
    }
    holds
}

/// Retains session-scoped side tables on `Maintenance`, `FullRest`, or after transcript eviction,
/// preserving every session in `kept_ids` and the active panel root.
pub(super) fn prune_side_tables(s: &mut App, kept_ids: &HashSet<String>) {
    s.turn_diffs.retain(&|id| kept_ids.contains(id));
    s.timeline_fx.ends.retain_bounded(&|id| kept_ids.contains(id), 50);
    if Tracked::untracked(&s.timeline_fx.working).has_prunable_sessions(&|id| kept_ids.contains(id)) {
        s.timeline_fx.working.retain_sessions(&|id| kept_ids.contains(id));
    }
    if Tracked::untracked(&s.timeline_fx.expanded).has_prunable_sessions(&|id| kept_ids.contains(id)) {
        s.timeline_fx.expanded.retain_sessions(&|id| kept_ids.contains(id));
    }
    if s.kernel
        .slots
        .try_untracked(&crate::app::CODE_WRAP)
        .is_some_and(|cw| cw.has_prunable_sessions(|id| kept_ids.contains(id)))
    {
        let _ = s.kernel.slots.get_mut(&crate::app::CODE_WRAP).retain_sessions(|id| kept_ids.contains(id));
    }
    if s.kernel
        .slots
        .try_untracked(&crate::line_comments::LINE_COMMENTS)
        .is_some_and(|lc| lc.has_prunable_sessions(|id| kept_ids.contains(id)))
    {
        let _ = s
            .kernel
            .slots
            .get_mut(&crate::line_comments::LINE_COMMENTS)
            .retain_sessions(|id| kept_ids.contains(id));
    }
    let panel_sid = s.panel_session_id().map(str::to_owned);
    if s.kernel.slots.try_untracked(&crate::panels::SIDE).is_some_and(|side| {
        side.has_prunable_transient_sessions(|id| {
            kept_ids.contains(id) || panel_sid.as_deref() == Some(id)
        })
    }) {
        let _ = s.kernel.slots.get_mut(&crate::panels::SIDE).retain_transient_sessions(|id| {
            kept_ids.contains(id) || panel_sid.as_deref() == Some(id)
        });
    }
}

/// Runs maintenance/rest pruning for long-soak metadata maps (`MENTIONS`, `SESSION_REFS`,
/// `LocationFlags`, `viewed::REPORTS`, and native `github_pr::CACHE`).
pub(super) fn prune_maintenance_maps(
    s: &mut App,
    initial_active: &ServerKey,
    single_window: bool,
    keep_servers: &[ServerKey],
    kept_ids: &HashSet<String>,
    live_flag_dirs: &mut Vec<(ServerKey, String)>,
) {
    if s.kernel
        .slots
        .try_untracked(&crate::mentions::MENTIONS)
        .is_some_and(|m| m.has_prunable(&|srv| keep_servers.contains(srv), &|id| kept_ids.contains(id)))
    {
        let _ = s.kernel.slots.get_mut(&crate::mentions::MENTIONS).prune_maintenance(
            &|srv| keep_servers.contains(srv),
            &|id| kept_ids.contains(id),
        );
    }
    let _ = crate::mentions::MentionsHost::session_refs(s).prune(&|id| kept_ids.contains(id), 128);
    let draft_dir = s.draft_dir().to_owned();
    if !draft_dir.is_empty() {
        live_flag_dirs.push((initial_active.clone(), draft_dir));
    }
    crate::session::meta::flags::prune_maintenance(s, keep_servers, live_flag_dirs);
    crate::session_viewed::prune_settled(
        single_window,
        &|srv| keep_servers.contains(srv),
        &|id| kept_ids.contains(id),
    );
    #[cfg(not(target_arch = "wasm32"))]
    crate::plugin_host::native::browser::github_pr::prune_expired();
}