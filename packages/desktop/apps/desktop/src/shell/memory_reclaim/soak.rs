//! Long-soak retention helpers for `memory_reclaim`: complete kept-session seeding (covering
//! unavailable servers, sibling windows, and ancestor chains of active/running/pending/inbox
//! sessions) and maintenance pruning of window-local and shared side tables.

use std::collections::{HashMap, HashSet};

use opencode_kit::servers::ServerKey;
use rune::Tracked;

use crate::{App, Route, windows};

/// Server-qualified kept session IDs collected across active, parked, and sibling-window holds.
pub(super) type ScopedKept = HashMap<ServerKey, HashSet<String>>;

/// Seeds `keep_servers`, `kept_ids`, `kept_scoped`, and `live_flag_dirs` from every window tab
/// (including unavailable servers whose parked half was removed in `refit`), active route, opening
/// hold, and sibling windows' shown sessions.
pub(super) fn seed_window_kept(
    s: &App,
    win_id: &str,
    keep_servers: &mut Vec<ServerKey>,
    kept_ids: &mut HashSet<String>,
    kept_scoped: &mut ScopedKept,
    live_flag_dirs: &mut Vec<(ServerKey, String)>,
) {
    let mut add_srv = |srv: &ServerKey| {
        if !keep_servers.contains(srv) {
            keep_servers.push(srv.clone());
        }
    };
    let mut add_kept = |srv: &ServerKey, id: &str| {
        if !kept_ids.contains(id) {
            kept_ids.insert(id.to_owned());
        }
        let set = kept_scoped.entry(srv.clone()).or_default();
        if !set.contains(id) {
            set.insert(id.to_owned());
        }
    };
    let tabs = Tracked::untracked(&s.tabs);
    for tab in tabs {
        add_srv(&tab.server);
        if !tab.is_draft() {
            add_kept(&tab.server, &tab.id);
        }
    }
    let mut split = None;
    for (idx, tab) in tabs.iter().enumerate() {
        if tab.directory.is_empty() {
            continue;
        }
        if live_flag_dirs.len() > 16 && tabs.len() - idx > 2 {
            split = Some(idx);
            break;
        }
        if !live_flag_dirs.iter().any(|(srv, dir)| *srv == tab.server && *dir == tab.directory) {
            live_flag_dirs.push((tab.server.clone(), tab.directory.clone()));
        }
    }
    if let Some(idx) = split {
        let pending: Vec<(&ServerKey, &str)> = {
            let mut seen: HashSet<(&str, &str)> = HashSet::with_capacity(live_flag_dirs.len() + 1);
            seen.extend(live_flag_dirs.iter().map(|(srv, dir)| (srv.as_str(), dir.as_str())));
            let mut pending = Vec::new();
            for tab in &tabs[idx..] {
                if !tab.directory.is_empty() && seen.insert((tab.server.as_str(), tab.directory.as_str())) {
                    pending.push((&tab.server, tab.directory.as_str()));
                }
            }
            pending
        };
        live_flag_dirs.extend(pending.into_iter().map(|(srv, dir)| (srv.clone(), dir.to_owned())));
    }
    if let Route::Session { server, id } = Tracked::untracked(&s.route) {
        add_srv(server);
        add_kept(server, id);
    }
    if let Some(o) = Tracked::untracked(&s.opening) {
        add_kept(s.checkout.active_untracked(), &o.id);
        if let Route::Session { server, id } = &o.from {
            add_srv(server);
            add_kept(server, id);
        }
    }
    for (srv, id) in windows::other_windows_all_shown_scoped(win_id) {
        add_kept(&srv, &id);
    }
}

/// Seeds normalized review `dir_key` entries for every open tab directory across active and
/// parked servers so incremental maintenance slices never evict a newly opened tab's review cache.
pub(super) fn seed_tab_review_dirs(s: &App, keep_dirs: &mut HashSet<String>) {
    for tab in Tracked::untracked(&s.tabs) {
        if !tab.directory.is_empty() {
            let d = crate::review::dir_key(&tab.directory);
            if !d.is_empty() {
                keep_dirs.insert(d);
            }
        }
    }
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
    let same_srv = |srv: &ServerKey| crate::servers::runtime::same_peer_key(srv, active_server);
    for tab in Tracked::untracked(&s.tabs) {
        if !tab.is_draft() && same_srv(&tab.server) {
            chain(&tab.id);
        }
    }
    if let Route::Session { server, id } = Tracked::untracked(&s.route)
        && same_srv(server)
    {
        chain(id);
    }
    if let Some(o) = Tracked::untracked(&s.opening) {
        chain(&o.id);
        if let Route::Session { server, id } = &o.from
            && same_srv(server)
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
        if starts.has_for(active_server, sid) || stops.has(sid) || unsent.has_unresolved_for_session(sid) {
            chain(sid);
        }
    }
    holds
}

fn window_keeps_on_server(s: &App, server: &ServerKey, sid: &str) -> bool {
    let same = |srv: &ServerKey| crate::servers::runtime::same_peer_key(srv, server);
    Tracked::untracked(&s.tabs).iter().any(|t| !t.is_draft() && same(&t.server) && t.id == sid)
        || matches!(Tracked::untracked(&s.route), Route::Session { server: srv, id } if same(srv) && id == sid)
        || Tracked::untracked(&s.opening).as_ref().is_some_and(|o| {
            o.id == sid || matches!(&o.from, Route::Session { server: srv, id } if same(srv) && id == sid)
        })
        || Tracked::untracked(&s.queue.starts).has_for(server, sid)
}

fn has_active_inbox_work(s: &App, server: &ServerKey, sid: &str) -> bool {
    let unsent = Tracked::untracked(&s.unsent);
    unsent.has_unresolved_for_session(sid)
        || s.kernel
            .slots
            .try_untracked(&crate::queue::QUEUE_OPS)
            .is_some_and(|q| q.has_active(server, sid))
        || crate::queue::QueueHost::queue_runs(s).has_session(sid)
}

pub(crate) fn trim_inboxes_map(map: &mut std::collections::HashMap<String, opencode_kit::model::Inbox>) {
    if map.is_empty() {
        if map.capacity() > 0 {
            *map = std::collections::HashMap::new();
        }
    } else if map.capacity() > map.len().saturating_mul(2).saturating_add(16) {
        map.shrink_to(map.len());
    }
}

/// Immediately drops an empty, unsynced inbox entry once an SSE delivery/cancel/revert drains it,
/// unless `sid` is currently held by an open tab, route, opening hold, sibling window, or active write.
pub(crate) fn prune_empty_inbox(s: &mut App, sid: &str) {
    if !Tracked::untracked(&s.inboxes)
        .get(sid)
        .is_some_and(opencode_kit::model::Inbox::is_prunable)
    {
        return;
    }
    let server = crate::servers::runtime::active(s);
    if window_keeps_on_server(s, server, sid) || has_active_inbox_work(s, server, sid) {
        return;
    }
    let win_id = &Tracked::untracked(&s.window).id;
    if windows::any_other_window_unreported(win_id)
        || windows::other_windows_shown(win_id, server).iter().any(|r| r == sid)
    {
        return;
    }
    s.inboxes.remove(sid);
    trim_inboxes_map(&mut s.inboxes);
}

/// Drops an empty inbox entry with no remaining in-flight list reads once a `Request::Inbox`
/// settles (or is rolled back/cleared) if no window, running session, ancestor tab, or active
/// inbox write still holds `sid`.
pub(crate) fn prune_settled_inbox(s: &mut App, sid: &str) {
    if !Tracked::untracked(&s.inboxes)
        .get(sid)
        .is_some_and(|ib| ib.is_empty() && !ib.has_pending_list_read())
    {
        return;
    }
    let server = crate::servers::runtime::active(s);
    if has_active_inbox_work(s, server, sid) {
        return;
    }
    let win_id = &Tracked::untracked(&s.window).id;
    if windows::any_other_window_unreported(win_id) {
        return;
    }
    let other_shown = windows::other_windows_shown(win_id, server);
    let running = Tracked::untracked(&s.running);
    let kept = s.ancestors(sid).any(|anc| {
        window_keeps_on_server(s, server, anc)
            || running.contains(anc)
            || other_shown.iter().any(|r| r == anc)
    });
    if kept {
        return;
    }
    s.inboxes.remove(sid);
    trim_inboxes_map(&mut s.inboxes);
}

/// Cleans per-window queue reveal channels, idle queue state, and empty shared `s.inboxes` entries
/// when `sid` closes on `server`.
pub(super) fn on_tab_closed_session(s: &mut App, server: &ServerKey, sid: &str, prune_shared: bool) {
    if !window_keeps_on_server(s, server, sid) {
        if let Some(ops) = s.kernel.slots.try_untracked(&crate::queue::QUEUE_OPS) {
            ops.forget_reveals_session(server, sid);
        }
        let drop_op = !crate::queue::QueueHost::queue_runs(s).has_session(sid)
            && s.kernel
                .slots
                .try_untracked(&crate::queue::QUEUE_OPS)
                .and_then(|ops| ops.for_server(server).get(sid))
                .is_some_and(crate::queue::machine::Queue::is_prunable);
        if drop_op {
            crate::queue::QueueHost::queue_ops_mut(s).remove(sid);
        }
    }
    if prune_shared
        && Tracked::untracked(&s.inboxes)
            .get(sid)
            .is_some_and(|ib| ib.is_empty() && !ib.has_pending_list_read())
        && !has_active_inbox_work(s, server, sid)
    {
        s.inboxes.remove(sid);
        trim_inboxes_map(&mut s.inboxes);
    }
}

/// Sweeps stale row reveals, idle `Queue` machines, and empty unkept `s.inboxes` entries on `server`.
pub(super) fn prune_server_inboxes(
    s: &mut App,
    server: &ServerKey,
    other_unreported: bool,
    other_shown: &[String],
    extra_keep: impl Fn(&str) -> bool,
) {
    if let Some(ops) = s.kernel.slots.try_untracked(&crate::queue::QUEUE_OPS) {
        ops.retain_reveals_sessions(server, |sid| window_keeps_on_server(s, server, sid));
    }
    let drop_ops: Vec<String> = s
        .kernel
        .slots
        .try_untracked(&crate::queue::QUEUE_OPS)
        .map(|ops| {
            ops.for_server(server)
                .iter()
                .filter(|(sid, q)| q.is_prunable() && !crate::queue::QueueHost::queue_runs(s).has_session(sid))
                .map(|(sid, _)| sid.clone())
                .collect()
        })
        .unwrap_or_default();
    if !drop_ops.is_empty() {
        let map = crate::queue::QueueHost::queue_ops_mut(s);
        for sid in drop_ops {
            map.remove(&sid);
        }
        if map.is_empty() && map.capacity() > 0 {
            *map = std::collections::HashMap::new();
        } else if map.capacity() > map.len().saturating_mul(2).saturating_add(16) {
            map.shrink_to(map.len());
        }
    }
    // A dropped job or reply never calls end_background_read. Reap it even
    // when the inbox itself is kept open by this or another window.
    if Tracked::untracked(&s.inboxes).values().any(|ib| ib.has_abandoned_reads()) {
        for ib in s.inboxes.values_mut() {
            ib.trim_reads();
        }
    }
    if other_unreported {
        return;
    }
    let keep_entry = |sid: &str, ib: &opencode_kit::model::Inbox| {
        !ib.is_empty()
            || ib.has_pending_list_read()
            || window_keeps_on_server(s, server, sid)
            || extra_keep(sid)
            || other_shown.iter().any(|r| r == sid)
            || has_active_inbox_work(s, server, sid)
    };
    let (drop_ids, needs_shrink) = {
        let map = Tracked::untracked(&s.inboxes);
        let drops: Vec<String> = map
            .iter()
            .filter(|(sid, ib)| !keep_entry(sid, ib))
            .map(|(sid, _)| sid.clone())
            .collect();
        let over_cap = (map.is_empty() && map.capacity() > 0)
            || map.capacity() > map.len().saturating_mul(2).saturating_add(16);
        (drops, over_cap)
    };
    if !drop_ids.is_empty() {
        for sid in drop_ids {
            s.inboxes.remove(&sid);
        }
        trim_inboxes_map(&mut s.inboxes);
    } else if needs_shrink {
        trim_inboxes_map(&mut s.inboxes);
    }
}

/// Retains session-scoped side tables on `Maintenance`, `FullRest`, or after transcript eviction,
/// preserving every session in `kept_ids` and the active panel root.
pub(super) fn prune_side_tables(s: &mut App, kept_ids: &HashSet<String>, kept_scoped: &ScopedKept) {
    let active_srv = crate::servers::runtime::active(s).clone();
    let win_id = Tracked::untracked(&s.window).id.clone();
    let other_unreported = windows::any_other_window_unreported(&win_id);
    let other_shown = if other_unreported {
        Vec::new()
    } else {
        windows::other_windows_shown(&win_id, &active_srv)
    };
    prune_server_inboxes(s, &active_srv, other_unreported, &other_shown, |id| kept_ids.contains(id));
    s.turn_diffs.retain(&|id| kept_ids.contains(id));
    s.timeline_fx.ends.retain_bounded(&|id| kept_ids.contains(id), 50);
    if Tracked::untracked(&s.timeline_fx.working).has_prunable_sessions(&|id| kept_ids.contains(id)) {
        s.timeline_fx.working.retain_sessions(&|id| kept_ids.contains(id));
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
        .try_untracked(&crate::view::TABLE_VIEW)
        .is_some_and(|tv| tv.has_prunable_sessions(|id| kept_ids.contains(id)))
    {
        let _ = s.kernel.slots.get_mut(&crate::view::TABLE_VIEW).retain_sessions(|id| kept_ids.contains(id));
    }
    {
        let starts = Tracked::untracked(&s.queue.starts);
        let keep_lc = |srv: &ServerKey, sid: &str| {
            starts.has_for(srv, sid)
                || kept_scoped.get(srv).is_some_and(|m| m.contains(sid))
                || kept_scoped
                    .iter()
                    .any(|(k, m)| k != srv && crate::servers::runtime::same_peer_key(k, srv) && m.contains(sid))
        };
        if s.kernel
            .slots
            .try_untracked(&crate::line_comments::LINE_COMMENTS)
            .is_some_and(|lc| lc.has_prunable_sessions(&keep_lc))
        {
            let _ = s
                .kernel
                .slots
                .get_mut(&crate::line_comments::LINE_COMMENTS)
                .retain_sessions(&keep_lc);
        }
    }
    let now_ms = *s.now_ms;
    if s.kernel
        .slots
        .try_untracked(&crate::agent_rows::AGENT_ROWS)
        .is_some_and(|ar| ar.has_prunable(now_ms))
    {
        let _ = s.kernel.slots.get_mut(&crate::agent_rows::AGENT_ROWS).prune_expired(now_ms);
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
    opencode_ui::scroller::trim_fits();
}

/// Prunes per-server `Branches` (active and parked `Half::branches`) and `NewWorktree` (active and
/// parked `Half::new_worktree`) during maintenance/rest sweeps with untracked pre-checks so clean
/// windows bump zero reactive `Tracked` cells.
pub(super) fn prune_server_worktree_and_branches(
    s: &mut App,
    active_server: &ServerKey,
    is_initial: bool,
    keep_servers: &[ServerKey],
) {
    let same_srv = |srv: &ServerKey| crate::servers::runtime::same_peer_key(srv, active_server);
    let mut live_dirs: HashSet<String> = HashSet::new();
    let mut add_dir = |dir: &str| {
        if !dir.is_empty() {
            live_dirs.insert(opencode_servers::home::same_directory_key(dir));
        }
    };
    let mut live_drafts: HashSet<String> = HashSet::new();
    {
        let tabs = Tracked::untracked(&s.tabs);
        let starts = Tracked::untracked(&s.queue.starts);
        for tab in tabs {
            if tab.is_draft() {
                live_drafts.insert(tab.id.clone());
            } else if same_srv(&tab.server)
                && let Some(dir) = starts.directory(&tab.id)
            {
                add_dir(dir);
            }
            if same_srv(&tab.server) {
                add_dir(&tab.directory);
            }
        }
        if let Route::Draft(id) = Tracked::untracked(&s.route) {
            live_drafts.insert(id.clone());
        }
        if let Some(opening) = Tracked::untracked(&s.opening)
            && let Route::Draft(id) = &opening.from
        {
            live_drafts.insert(id.clone());
        }
        for sess in Tracked::untracked(&s.sessions) {
            add_dir(&sess.directory);
        }
        for proj in Tracked::untracked(&s.projects) {
            add_dir(&proj.directory);
        }
        let default_dir = Tracked::untracked(&s.default_dir);
        add_dir(default_dir);
        if is_initial {
            let draft_dir = match Tracked::untracked(&s.route) {
                Route::Draft(id) => tabs.iter().find(|t| t.id == *id).map_or(default_dir.as_str(), |t| t.directory.as_str()),
                _ => default_dir.as_str(),
            };
            add_dir(draft_dir);
        }
        if let Some(archive) = s.sidebar_inbox.state_untracked().archives.get(active_server) {
            for sess in &archive.list {
                add_dir(&sess.directory);
            }
        }
        if let Some(dir) = Tracked::untracked(&s.location).active_reading_dir() {
            add_dir(dir);
        }
    }
    let keep_srv = |srv: &ServerKey| keep_servers.contains(srv);
    let keep_branch_dir = |srv: &ServerKey, norm: &str| same_srv(srv) && live_dirs.contains(norm);
    if Tracked::untracked(&s.sidebar_inbox.branches).has_prunable(&keep_srv, &keep_branch_dir) {
        let _ = s.sidebar_inbox.branches.prune_maintenance(&keep_srv, &keep_branch_dir);
    }
    let known_projects: HashSet<String> = Tracked::untracked(&s.projects)
        .iter()
        .map(|p| p.id.clone())
        .collect();
    let keep_draft = |id: &str| live_drafts.contains(id);
    let keep_project = |pid: &str| known_projects.is_empty() || known_projects.contains(pid);
    let keep_srv_str = |srv: &str| keep_servers.iter().any(|k| k.as_str() == srv);
    let keep_raw_dir = |dir: &str| !dir.is_empty() && live_dirs.contains(&opencode_servers::home::same_directory_key(dir));
    if s.kernel
        .slots
        .try_untracked(&crate::new_worktree::NEW_WORKTREE)
        .is_some_and(|nw| nw.has_prunable(&keep_draft, &keep_project, &keep_srv_str, &keep_raw_dir))
    {
        let _ = s
            .kernel
            .slots
            .get_mut(&crate::new_worktree::NEW_WORKTREE)
            .prune_maintenance(&keep_draft, &keep_project, &keep_srv_str, &keep_raw_dir);
    }
}

/// Runs maintenance/rest pruning for long-soak metadata maps (`MENTIONS`, `SESSION_REFS`, `Slash`,
/// `Location`, `LocationFlags`, `viewed::REPORTS`, and native `github_pr::CACHE`).
pub(super) fn prune_maintenance_maps(
    s: &mut App,
    initial_active: &ServerKey,
    single_window: bool,
    keep_servers: &[ServerKey],
    kept_ids: &HashSet<String>,
    live_flag_dirs: &mut Vec<(ServerKey, String)>,
) {
    let keep_mention_srv = |srv: &ServerKey| {
        keep_servers.iter().any(|k| crate::servers::runtime::same_peer_key(k, srv))
    };
    if s.kernel
        .slots
        .try_untracked(&crate::mentions::MENTIONS)
        .is_some_and(|m| m.has_prunable(&keep_mention_srv, &|id| kept_ids.contains(id)))
    {
        let _ = s.kernel.slots.get_mut(&crate::mentions::MENTIONS).prune_maintenance(
            &keep_mention_srv,
            &|id| kept_ids.contains(id),
        );
    }
    if let Some(refs) = s.kernel.slots.try_untracked(&crate::mentions::SESSION_REFS) {
        let _ = refs.prune_for(&keep_mention_srv, &|id| kept_ids.contains(id), 128);
    }
    let draft_dir = s.draft_dir().to_owned();
    if !draft_dir.is_empty() {
        live_flag_dirs.push((initial_active.clone(), draft_dir));
    }
    let composer_dir = match Tracked::untracked(&s.route) {
        Route::Session { id, .. } => s.session_untracked(id).map(|i| i.directory.clone()).unwrap_or_default(),
        _ => String::new(),
    };
    if !composer_dir.is_empty() {
        live_flag_dirs.push((initial_active.clone(), composer_dir));
    }
    let mut live_norm_dirs: HashSet<(ServerKey, String)> = HashSet::with_capacity(live_flag_dirs.len());
    for (srv, raw) in live_flag_dirs.iter() {
        if !raw.is_empty() && keep_servers.contains(srv) {
            live_norm_dirs.insert((srv.clone(), opencode_servers::home::same_directory_key(raw)));
        }
    }
    let keep_srv = |srv: &ServerKey| keep_servers.contains(srv);
    let keep_slash_dir = |srv: &ServerKey, dir: &str| {
        if dir.is_empty() {
            return true;
        }
        let norm = opencode_servers::home::same_directory_key(dir);
        live_norm_dirs.iter().any(|(k, d)| k == srv && *d == norm)
    };
    if s.kernel
        .slots
        .try_untracked(&crate::add_menu::ADD_MENU)
        .is_some_and(|m| m.slash.has_prunable(&keep_srv, &keep_slash_dir))
    {
        let _ = s
            .kernel
            .slots
            .get_mut(&crate::add_menu::ADD_MENU)
            .slash
            .prune_maintenance(&keep_srv, &keep_slash_dir);
    }
    for proj in Tracked::untracked(&s.projects) {
        if !proj.directory.is_empty() {
            live_norm_dirs.insert((initial_active.clone(), opencode_servers::home::same_directory_key(&proj.directory)));
        }
    }
    for (srv, raw) in live_flag_dirs.iter() {
        if srv != initial_active
            && !raw.is_empty()
            && keep_servers.contains(srv)
            && let Some(proj) = s.checkout.parked_project_for_dir(srv, None, raw)
            && !proj.directory.is_empty()
        {
            live_norm_dirs.insert((srv.clone(), opencode_servers::home::same_directory_key(&proj.directory)));
        }
    }
    let keep_loc_dir = |srv: &ServerKey, norm: &str| live_norm_dirs.iter().any(|(k, d)| k == srv && d == norm);
    if Tracked::untracked(&s.location).has_prunable(&keep_srv, &keep_loc_dir) {
        let _ = s.location.prune_maintenance(&keep_srv, &keep_loc_dir);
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
