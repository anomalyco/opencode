//! `poll`'s server messages: the replies to this window's own reads and writes (its inbox), and
//! its server's stream events, which the server's copy took once and each window reacts to
//! (`windows::peer`, `events`).

use std::collections::{HashMap, HashSet};

use opencode_kit::client::{FlagsOutcome, Incoming, Ticket, TicketKind};
use opencode_kit::model::{Project, SessionInfo};
use rune::{Tracked, Tx};

use crate::{App, Route, attachments, fork, permission, reconnect, status_toast, stop};

mod batch;
mod deleted;
mod resync;

#[cfg(feature = "perf-monitor")]
pub(crate) use batch::backlog_bytes;
pub(crate) use batch::{
    begin_frame_slice, has_backlog, has_backlog_or_catch_up, poll, poll_background,
    stream_slice_exhausted,
};
pub(crate) use resync::{alerts_held, flush_resync_sound, on_focus, on_hidden, on_minimized, on_power, on_visibility};

fn has_session_tab(s: &App, server: &opencode_kit::servers::ServerKey, id: &str) -> bool {
    Tracked::untracked(&s.tabs).iter().any(|t| !t.is_draft() && t.server == *server && t.id == id)
}

fn borrow_in<'a>(slice: &'a [String], set: Option<&HashSet<&'a str>>, key: &str) -> Option<&'a str> {
    set.map_or_else(|| slice.iter().find(|d| d.as_str() == key).map(String::as_str), |m| m.get(key).copied())
}

fn surviving_parent_for(s: &App, id: &str, ids: &[String], snap: Option<&str>, open_deleted: Option<&str>) -> Option<String> {
    let alive = |cand: &str| !ids.iter().any(|d| d == cand) && !crate::session_state::is_missing(s, cand);
    snap.filter(|p| alive(p))
        .or_else(|| s.ancestors(id).skip(1).find(|a| alive(a)))
        .or_else(|| {
            let open = open_deleted?;
            let root = crate::launch::saved::page_tab::root_of(s, open);
            s.ancestors(open).skip(1).chain((root != open).then_some(root)).find(|a| alive(a))
        })
        .map(str::to_owned)
}

fn is_non_heard(m: &Incoming) -> bool {
    matches!(
        m,
        Incoming::Status(_)
            | Incoming::Failed(_)
            | Incoming::Inbox { result: Err(_), .. }
            | Incoming::Branches { result: Err(_), .. }
            | Incoming::Settled { result: Err(_), .. }
            | Incoming::SessionWrite { error: Some(_), .. }
            | Incoming::Pending { permissions: Err(_), forms: Err(_), .. }
            | Incoming::Flags { outcome: FlagsOutcome::Failed, .. }
            | Incoming::ProjectOpenFailed { .. }
            | Incoming::WorktreesFailed { .. }
            | Incoming::ActiveFailed { .. }
            | Incoming::SessionsFailed { .. }
            | Incoming::ProjectsFailed { .. }
            | Incoming::StreamDown(_)
            | Incoming::Unanswered(_)
            | Incoming::SendFailed { .. }
            | Incoming::Reconnected
            | Incoming::Opened
    ) || matches!(m, Incoming::DefaultDirectory(_, d) if d.is_empty())
}

fn react_heard(s: &mut App, h: &crate::events::Heard, motion_wanted: bool, need_heard_check: &mut bool, tx: &mut Tx) -> bool {
    let mut changed = false;
    let is_status = matches!(h, crate::events::Heard::Message(m) if is_non_heard(m));
    if is_status {
        *need_heard_check = true;
    } else if *need_heard_check {
        changed |= reconnect::heard(s);
        *need_heard_check = false;
    }
    changed |= match h {
        crate::events::Heard::Event(e) => {
            if motion_wanted { s.diag.motion_events.note(&e.ty); }
            let deleted = (e.ty == "session.deleted")
                .then(|| e.data["sessionID"].as_str().filter(|sid| !sid.is_empty()))
                .flatten()
                .map(|id| {
                    let server = crate::servers::runtime::active(s).clone();
                    let (ids, gone) = deleted::deleted_ids(s, &server, id, &e.done.deleted);
                    (id, server, ids, gone)
                });
            let gone = deleted.as_ref().is_some_and(|(_, _, _, gone)| *gone);
            let reacted = s.react_live(e, tx);
            let (mut moved, mut pruned, mut marked_missing) = (false, false, false);
            if let Some((id, server, ids, _)) = deleted {
                let id_set: Option<HashSet<&str>> = (ids.len() > 16
                    || (ids.len() > 2 && s.sidebar_inbox.state_untracked().archives.get(&server).is_some_and(|a| a.list.len() > 16)))
                    .then(|| ids.iter().map(String::as_str).collect());
                if let Some(archive) = s.sidebar_inbox.archives.get_mut(&server) { archive.list.retain(|a| borrow_in(&ids, id_set.as_ref(), a.id.as_str()).is_none()); }
                for del in &ids { s.close_browser_tabs_for_session(&server, del); }
                crate::session_menu::unread::set(s, &server, id, false);
                crate::notifications::seen(s, id);
                crate::session_menu::preferences::forget(s, &server, id);
                crate::pickers::saved::forget(s, id);
                for del in &ids { crate::panels::width::forget_session_compact(s, del); }
                s.forget_session_queues(&ids);
                crate::restore::prune_promoted_sessions(s, &server, &ids);
                #[cfg(not(target_arch = "wasm32"))]
                crate::restore::copies::meta::forget_copies(s, &server, &ids);
                let open_here = match &*s.route { Route::Session { id: open, server: on } if *on == server => Some(open.clone()), _ => None };
                let open_deleted = open_here.as_deref().is_some_and(|open| borrow_in(&ids, id_set.as_ref(), open).is_some());
                let open_chain: Vec<&str> = open_here.as_deref().filter(|_| open_deleted)
                    .map_or_else(Vec::new, |open| s.ancestors(open).filter_map(|a| borrow_in(&ids, id_set.as_ref(), a)).collect());
                let surviving_parent = surviving_parent_for(s, id, &ids, e.done.deleted_parent.as_deref(), open_here.as_deref().filter(|_| open_deleted));
                let keep_child = open_deleted && surviving_parent.is_some() && !open_here.as_deref().is_some_and(|open| has_session_tab(s, &server, open));
                let starts = Tracked::untracked(&s.queue.starts);
                let to_prune: Vec<String> = ids
                    .iter()
                    .filter(|d| !starts.has_rollback(d) && (!keep_child || open_here.as_deref() != Some(d.as_str())))
                    .cloned()
                    .collect();
                pruned = s.prune_deleted_session_tabs(&server, &to_prune, tx);
                moved = pruned && open_deleted && !keep_child;
                let mark_missing = !pruned || keep_child;
                let tab_hits: Option<HashSet<&str>> = (mark_missing && ids.len() > 2 && Tracked::untracked(&s.tabs).len() > 16).then(|| {
                    Tracked::untracked(&s.tabs).iter().filter(|t| !t.is_draft() && t.server == server).filter_map(|t| borrow_in(&ids, id_set.as_ref(), t.id.as_str())).collect()
                });
                let mut fork_sources: Option<HashSet<&str>> = (ids.len() > 2 && Tracked::untracked(&s.sessions).len() > 16).then(|| {
                    Tracked::untracked(&s.sessions).iter().filter_map(SessionInfo::fork_source).filter_map(|src| borrow_in(&ids, id_set.as_ref(), src)).collect()
                });
                let chain_set: Option<HashSet<&str>> = (mark_missing && ids.len() > 2 && open_chain.len() > 16).then(|| open_chain.iter().copied().collect());
                let mut parent_counts = mark_missing
                    .then(|| Tracked::untracked(&s.services.session_states).parent_counts_in(server.as_str(), &ids, id_set.as_ref()))
                    .flatten();
                let mark_root = mark_missing && (open_deleted || ids.iter().any(|d| {
                    tab_hits.as_ref().map_or_else(|| has_session_tab(s, &server, d), |m| m.contains(d.as_str()))
                        || deleted::has_state_hit(Tracked::untracked(&s.services.session_states), server.as_str(), parent_counts.as_ref(), d)
                }));
                for del in &ids {
                    let is_fork = fork_sources.as_ref().map_or_else(|| Tracked::untracked(&s.sessions).iter().any(|x| x.fork_source() == Some(del.as_str())), |m| m.contains(del.as_str()));
                    let should_mark = is_fork || (mark_missing && ((del == id && mark_root)
                        || chain_set.as_ref().map_or_else(|| open_chain.contains(&del.as_str()), |m| m.contains(del.as_str()))
                        || tab_hits.as_ref().map_or_else(|| has_session_tab(s, &server, del), |m| m.contains(del.as_str()))
                        || deleted::has_state_hit(Tracked::untracked(&s.services.session_states), server.as_str(), parent_counts.as_ref(), del)));
                    if should_mark {
                        let parent_hint = if del == id { surviving_parent.as_deref() } else { surviving_parent.as_deref().or(Some(id)) };
                        let prev_parent = parent_counts.as_ref().and_then(|_| {
                            Tracked::untracked(&s.services.session_states)
                                .parent(server.as_str(), del)
                                .and_then(|p| borrow_in(&ids, id_set.as_ref(), p))
                        });
                        let before = Tracked::untracked(&s.sessions).len();
                        marked_missing |= crate::session_state::missing_on_server(s, &server, del, parent_hint, gone.then_some(&mut *tx));
                        if Tracked::untracked(&s.sessions).len() != before { fork_sources = None; }
                        if let Some(counts) = &mut parent_counts {
                            let next_parent = Tracked::untracked(&s.services.session_states)
                                .parent(server.as_str(), del)
                                .and_then(|p| borrow_in(&ids, id_set.as_ref(), p));
                            deleted::update_parent_counts(counts, prev_parent, next_parent);
                        }
                    }
                }
            } else if e.ty == "session.archived" && let Some(id) = e.data["sessionID"].as_str() {
                let server = crate::servers::runtime::active(s).clone();
                (moved, pruned) = s.close_archived_session_tabs(&server, id, tx);
            }
            if moved || pruned { *need_heard_check = true; }
            // A session deleted or archived elsewhere leaves the sidebar on its springs, as an
            // archive here does (`tabs::strip_motion`), unless its page was showing: that
            // page changes, and lands at once.
            if matches!(e.ty.as_ref(), "session.deleted" | "session.archived") && !gone && !moved {
                tx.animated();
            }
            reacted | gone | moved | pruned | marked_missing
        }
        crate::events::Heard::Message(m) => { *need_heard_check = true; message(s, (**m).clone(), tx) }
    };
    changed
}

/// The stream's own news: it came back, or a line about it.
fn message(s: &mut App, m: Incoming, tx: &mut Tx) -> bool {
    match m {
        Incoming::Reconnected => {
            tx.animated();
            if let crate::Source::Live { server, .. } = Tracked::untracked(&s.source) {
                server.invalidate_inflight_gets();
            }
            let active_server = crate::servers::runtime::active(s).clone();
            // Match official `case "server.connected"` (`packages/client/src/solid/data.ts:706-745`):
            // keep brief transient reconnects lean via `ensure_active` (retrying only missing/failed
            // catalogs including Integrations), while running a full `refresh` after prolonged
            // outages, offline/auth recovery, server version changes, or empty loaded catalogs.
            if reconnect::should_refresh_catalogs(s, &active_server) {
                crate::connect::picker_reads::refresh(s);
            } else {
                const RECONNECT_LISTS: [crate::connect::PickerList; 5] = [
                    crate::connect::PickerList::Providers,
                    crate::connect::PickerList::Config,
                    crate::connect::PickerList::Models,
                    crate::connect::PickerList::Agents,
                    crate::connect::PickerList::Integrations,
                ];
                crate::connect::picker_reads::ensure_active(s, &RECONNECT_LISTS, true, tx);
            }
            s.windows_forgotten();
            crate::session::media::invalidate(s, None);
            crate::start_location::ask_on_connect(s);
            crate::location_missing::reconnected(s, tx);
            s.sidebar_inbox.branches.reconnected(&active_server);
            // Re-fetch slash commands and mention catalogs after reconnect (`packages/client/src/solid/data.ts:2541-2544`).
            s.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.invalidate(&active_server, None);
            crate::automations::source::invalidate_commands(s, &active_server, None, true);
            s.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_catalog(&active_server, None, crate::servers::runtime::same_peer_key);
            reconnect::back(s);
            reconnect::sync_current_retry_wakes(s, tx);
            crate::plugin_host::bridge::servers::on_stream_up(s, &active_server);
            // Terminals that failed under the old connection attach again (`server.connected`).
            crate::terminal::split::note_server_connected(s);
            s.pump_outbox();
            crate::session_viewed::connected(s);
            s.stream_back();
            s.check_sends();
            s.reconnected_starts(tx);
            s.resync_view();
            crate::session_state::reconnected(s, tx);
            s.kernel.slots.get_mut(&crate::mentions::SESSION_REFS).clear();
            crate::settings::on_invalidate(s, crate::settings::SettingsInvalidation::ServerReconnected(&active_server));
            crate::session::meta::flags::reset_server(s);
            #[cfg(not(target_arch = "wasm32"))]
            crate::surfaces::browser::tunnel::on_sse_connected(s, &active_server);
            crate::plugin_host::on_sidecar_plugins_updated(s, &active_server);
            // A restarted server forgets its file watches (`server.connected` in Desktop), and a
            // change made meanwhile went unreported.
            if let Some(m) = crate::files::split::ready_module(s) { (m.watch_connected)(s, true); }
        }
        // The first open: the link was never down, but the health poll can stand down now.
        Incoming::Opened => {
            reconnect::back(s);
            reconnect::sync_current_retry_wakes(s, tx);
            crate::inbox_model::retry_failed_archived(s);
            let active_server = crate::servers::runtime::active(s).clone();
            reconnect::note_server_version(s, &active_server);
            crate::plugin_host::bridge::servers::on_stream_up(s, &active_server);
            crate::start_location::ask_on_connect(s);
            s.reconnected_starts(tx);
            if let Some(m) = crate::files::split::ready_module(s) { (m.watch_connected)(s, false); }
            #[cfg(not(target_arch = "wasm32"))]
            {
                crate::surfaces::browser::tunnel::on_sse_connected(s, &active_server);
                if crate::servers::sidecar::managed() && crate::servers::runtime::is_local_sidecar(&active_server) { crate::plugin_host::on_sidecar_plugins_updated(s, &active_server); }
            }
        }
        Incoming::Status(e) => status_toast::from_server(s, e),
        Incoming::Failed(e) => failed(s, e, tx),
        Incoming::ActiveFailed { error, epoch } => reconnect::active_failed(s, &error, epoch, tx),
        Incoming::SessionsFailed { error, epoch } => if !reconnect::shared_failed(s, &error, epoch, true, tx) { status_toast::from_wire(s, error); },
        Incoming::ProjectsFailed { error, epoch } => if !reconnect::shared_failed(s, &error, epoch, false, tx) { status_toast::from_wire(s, error); },
        Incoming::StreamDown(e) => {
            let active_server = crate::servers::runtime::active(s).clone();
            #[cfg(not(target_arch = "wasm32"))]
            crate::surfaces::browser::tunnel::on_sse_disconnected(s, &active_server);
            crate::plugin_host::bridge::servers::on_stream_down(s, &active_server, tx);
            reconnect::stream_down(s, e, tx);
        }
        Incoming::Unanswered(e) => {
            let active_server = crate::servers::runtime::active(s).clone();
            crate::plugin_host::bridge::servers::on_stream_down(s, &active_server, tx);
            reconnect::unanswered(s, e, tx);
        }
        _ => {}
    }
    true
}

/// A read or write that failed: the link hears it, a reply's dock takes its own, and the rest
/// is the toast for a failed write (a read stays in the debug bar: the app retries those).
fn failed(s: &mut App, e: opencode_kit::wire_error::WireError, tx: &mut Tx) {
    reconnect::call_failed(s, &e, tx);
    if permission::failed(s, &e) {
        return;
    }
    status_toast::from_wire(s, e);
}

/// A tracked write's outcome, for the machine that asked under the attempt it asked with.
fn settled(s: &mut App, ticket: Ticket, result: Result<Option<SessionInfo>, opencode_kit::wire_error::WireError>, tx: &mut Tx) {
    let (session, attempt) = (ticket.session.as_str(), ticket.attempt);
    match ticket.kind {
        TicketKind::Stop => {
            if let Err(e) = result {
                stop::failed(s, session, attempt, &e);
            }
        }
        TicketKind::Revert => s.revert_settled(session, attempt, result.map(|_| ())),
        TicketKind::Fork => fork::settled(s, attempt, result, tx),
        TicketKind::Inbox => s.queue_settled(session, attempt, result.map(|_| ()).map_err(Some), Some(tx)),
        TicketKind::View => crate::session_viewed::settled(s, session, attempt, result),
    }
}

/// One reply to this window's own reads and writes.
pub(crate) fn reply(s: &mut App, m: Incoming, tx: &mut Tx) -> bool {
    let link_changed = !is_non_heard(&m) && reconnect::heard(s);
    match m {
        Incoming::Sessions { sessions: list, epoch } => {
            if !s.stops.active_sync.sessions_landed(epoch) {
                if !list.is_empty() { opencode_ui::drop_off_ui(list); }
                return link_changed;
            }
            reconnect::sync_current_retry_wakes(s, tx);
            let pre_list = resync::snapshot_resident_meta(s);
            let promoted: Vec<SessionInfo> = if s.queue.starts.is_empty() {
                Vec::new()
            } else {
                list.iter().filter(|i| s.queue.starts.has(&i.id)).cloned().collect()
            };
            s.session_search.invalidate();
            s.sessions_listed(list);
            s.sort_projects();
            crate::rewind::read_sessions(s);
            for info in promoted {
                s.started(info, tx);
            }
            resync::on_sessions_landed(s, &pre_list, epoch, tx);
            s.reconcile_child_tabs(Some(tx));
        }
        Incoming::Info(mut info) => {
            let sid = info.id.clone();
            let promoted = Tracked::untracked(&s.queue.starts).has(&sid) && s.promote_start(&sid, Some(info.clone()), tx);
            if !promoted && info.busy.is_some() && Tracked::untracked(&s.queue.starts).has_promoted_rollback(&sid) { s.confirm_start_turn(&sid); }
            // The interrupted run's Info read may land after its successor starts.
            if Tracked::untracked(&s.running).contains(sid.as_str())
                && let Some(old) = s.session_untracked(&sid)
                && old.busy.is_some() && old.busy >= info.busy && old.busy >= info.idle
            {
                info.busy = old.busy;
                info.idle = old.idle;
                info.set_outcome(old.outcome_str());
            }
            if rune::Tracked::untracked(&s.recent_page).would_record_info(&info) {
                s.recent_page.record_info(&info);
            }
            let recent_changed = rune::Tracked::untracked(&s.recent_page).would_observe(&info);
            if recent_changed {
                s.recent_page.observe(&info);
            }
            let parent = info.parent.clone();
            let now_archived = info.is_archived();
            let mut was_unarchived = false;
            let revert_sid = info.revert().map(|b| (info.id.clone(), b.to_owned()));
            let (visible_meta, cost_changed, root_and_tab) = match s.session_index(&info.id) {
                Some(idx) => {
                    let old = &rune::Tracked::untracked(&s.sessions)[idx];
                    was_unarchived = !old.is_archived();
                    info.viewed = info.viewed.max(old.viewed);
                    let meta = old.title != info.title
                        || old.directory != info.directory
                        || old.parent != info.parent
                        || old.project != info.project
                        || old.revert() != info.revert()
                        || old.fork_source() != info.fork_source()
                        || old.outcome_str() != info.outcome_str()
                        || old.archived() != info.archived()
                        || old.model != info.model
                        || old.agent != info.agent;
                    let cost_changed = old.cost.to_bits() != info.cost.to_bits();
                    let any = meta || cost_changed || !crate::session_cost::session_info_eq(old, &info);
                    if any {
                        let same_lineage = old.parent == info.parent && old.directory == info.directory && old.project == info.project;
                        let old_cost = old.cost;
                        let new_cost = info.cost;
                        let same_cost = !cost_changed;
                        info.id = old.id.clone();
                        let root = s.root_of(&info.id).to_owned();
                        let tab_before = s.tab_status(&root);
                        let cell_id = rune::Tracked::id(&s.sessions);
                        let before = rune::Tracked::version(&s.sessions);
                        let before_cost_epoch = crate::session_cost::sessions_cost_version(s);
                        s.sessions[idx] = info;
                        let after = rune::Tracked::version(&s.sessions);
                        if same_lineage {
                            if same_cost {
                                crate::session_cost::record_non_cost_lineage_bump(s, cell_id, before, after);
                            } else {
                                crate::session_cost::record_non_lineage_bump(s, cell_id, before, after);
                                if let Some(catalog) = s.kernel.slots.try_untracked(&crate::session_catalog::CATALOG) {
                                    let after_epochs = crate::session_cost::sessions_catalog_epochs(s);
                                    catalog.note_cost_delta(
                                        &s.sessions,
                                        crate::session_catalog::CostDelta {
                                            idx,
                                            old_cost,
                                            new_cost,
                                            before_ver: before,
                                            before_cost_epoch,
                                            after_epochs,
                                        },
                                    );
                                }
                            }
                        }
                        (meta, cost_changed, Some((root, tab_before)))
                    } else {
                        (false, false, None)
                    }
                }
                None => {
                    let root = info
                        .parent
                        .as_deref()
                        .filter(|p| !p.is_empty() && *p != info.id.as_str())
                        .map_or_else(|| s.root_of(&info.id), |p| s.root_of(p))
                        .to_owned();
                    let tab_before = s.tab_status(&root);
                    s.push_session(info);
                    (true, false, Some((root, tab_before)))
                }
            };
            if let Some((sid, boundary)) = revert_sid {
                s.unpack_cold_for_revert(&sid, &boundary);
            }
            if root_and_tab.is_some() {
                s.session_search.invalidate();
            }
            if let Some(missing) = parent.and_then(|p| s.missing_ancestor(&p)) {
                s.fetch_info(&missing);
            }
            let reconciled = root_and_tab.is_some() && s.reconcile_child_tabs(Some(tx));
            let boot_verify = crate::launch::boot::evict::take_verify_archived(s, &sid);
            if now_archived && (was_unarchived || boot_verify) {
                let here = crate::servers::runtime::active(s).clone();
                let still_unarchived_tab = was_unarchived
                    || Tracked::untracked(&s.tabs).iter().any(|t| !t.is_draft() && t.server == here && t.id.as_str() == sid.as_str() && !t.archived);
                if still_unarchived_tab {
                    crate::rewind::read_sessions(s);
                    let (moved, closed) = s.close_archived_session_tabs(&here, &sid, tx);
                    if moved || closed {
                        if !moved { tx.animated(); }
                        return true;
                    }
                }
            }
            let worktree_id = match &*s.route {
                Route::Session { id, server }
                    if server == crate::servers::runtime::active(s)
                        && (id.as_str() == sid.as_str()
                            || s.root_of(id) == root_and_tab.as_ref().map_or_else(|| s.root_of(&sid), |(r, _)| r.as_str())) =>
                {
                    Some(id.clone())
                }
                _ => None,
            };
            if let Some(id) = worktree_id {
                s.ensure_session_worktrees(&id, false);
            }
            crate::rewind::read_sessions(s);
            if visible_meta {
                s.note_tab_titles();
                if matches!(&*s.route, Route::Session { id, server } if id.as_str() == sid.as_str() && server == crate::servers::runtime::active(s)) {
                    s.refresh_catalog_if_model_unavailable(&sid);
                }
            }
            let Some((root, tab_before)) = root_and_tab else {
                return link_changed || promoted || recent_changed;
            };
            let tab_after = s.tab_status(&root);
            let shown_here = matches!(&*s.route, crate::Route::Home)
                || s.kernel.slots.get(&crate::switcher::SWITCHER).is_open()
                || matches!(&*s.route, crate::Route::Session { id, .. } if s.root_of(id) == root);
            return link_changed
                || promoted
                || recent_changed
                || visible_meta
                || reconciled
                || tab_before != tab_after
                || shown_here
                || (cost_changed && s.shows_session_usage(&sid));
        }
        Incoming::Children { parent, sessions } => {
            let changed = crate::shell::navigation::subagents::note(s, &parent, !sessions.is_empty());
            #[cfg(not(target_arch = "wasm32"))]
            crate::surfaces::browser::maybe_fetch_nested_children(s, &parent, &sessions);
            let listed = s.children_listed(sessions);
            if listed {
                s.reconcile_child_tabs(Some(tx));
            }
            return listed || changed || link_changed;
        }
        Incoming::Messages { session, messages } => {
            s.pages.sync.server_read(&session);
            if s.queue.starts.has(&session) {
                s.promote_start(&session, None, tx);
            }
            s.tail_page(&session);
            s.judge_sends_by_page(&session, &messages);
            s.check_sends();
            let active_srv = crate::servers::runtime::active(s).clone();
            crate::restore::clear_boot_preview(s, &active_srv, &session);
            let cold = Tracked::untracked(&s.launch).cold_transcripts.contains_key(&session);
            if cold {
                s.launch.cold_transcripts.remove(&session);
            }
            let had_gap = s.transcript_edits.has_unhealed_gap(&session);
            let has_inbox = Tracked::untracked(&s.inboxes).contains_key(&session);
            let last_id = messages.iter().rev().map(opencode_kit::model::Message::id).find(|mid| !mid.is_empty()).map(str::to_owned);
            let echoes = &mut s.composer_ext.attach.echoes;
            let (first, delivered) = s.transcript_edits.edit_or_insert_with_gap(&mut s.transcripts, &session, |t, first, gapped| {
                let before_reconcile = t.messages.len();
                attachments::reconcile(echoes, t, &messages);
                let echo_dropped = t.messages.len() != before_reconcile;
                let delivered: Vec<String> = if has_inbox {
                    messages.iter().map(|m| m.id().to_owned()).collect()
                } else {
                    Vec::new()
                };
                let dirty = match gapped {
                    Some(gapped) => { t.merge_caught(messages, gapped); 0 }
                    None => t.merge_from(messages),
                };
                let dirty = if echo_dropped { 0 } else { dirty };
                ((dirty != usize::MAX).then_some(dirty), (first, delivered))
            });
            s.transcript_edits.clear_gap_anchor(&session);
            let t = Tracked::untracked(&s.transcripts).get(&session);
            s.transcript_edits.note_page_anchor(&session, last_id.as_deref(), t, false);
            if Tracked::untracked(&s.queue.starts).has_promoted_rollback(&session) && s.has_server_turn(&session) { s.confirm_start_turn(&session); }
            crate::subagents::marks::note_transcript(s, &session);
            reconnect::page_in(s, &session);
            if has_inbox {
                s.settle_inbox(&session, &delivered);
            }
            if (first || cold || had_gap) && s.route == Route::here(session.clone()) {
                // Guarantee 8: the first load or post-gap resync of the open session lands settled,
                // nothing grows or drips in. One read up from its end stays where it is.
                session_view::line_reveal::settle(s, tx);
                if first || cold {
                    session_view::jump::settle(s, tx);
                } else {
                    session_view::jump::settle_in_place(s, tx);
                }
            }
        }
        Incoming::LookupMissing(id) => {
            crate::launch::boot::evict::take_verify_archived(s, &id);
            if s.start_lookup_missing(&id, tx) {
                return true;
            }
            let starts = Tracked::untracked(&s.queue.starts);
            if starts.has(&id) || starts.has_rollback(&id) {
                return false;
            }
            let here = crate::servers::runtime::active(s).clone();
            crate::restore::prune_promoted_sessions(s, &here, std::slice::from_ref(&id));
            let owns_tab = has_session_tab(s, &here, &id);
            let is_routed = s.route == Route::here(id.clone());
            let has_parent = is_routed && !owns_tab && surviving_parent_for(s, &id, std::slice::from_ref(&id), None, Some(&id)).is_some();
            let in_closed = !owns_tab && Tracked::untracked(&s.gestures.closed).entries().any(|e| !e.tab.is_draft() && e.tab.server == here && e.tab.id == id);
            let mut pruned = false;
            if owns_tab || (in_closed && !has_parent) {
                if Tracked::untracked(&s.launch).cold_transcripts.contains_key(&id) {
                    s.launch.cold_transcripts.remove(&id);
                }
                pruned = s.prune_deleted_session_tabs(&here, std::slice::from_ref(&id), tx);
                if owns_tab {
                    return pruned;
                }
            } else if in_closed {
                s.gestures.closed.remove_on(&here, |cid| cid == id);
                s.save_tabs();
                pruned = true;
            }
            // A restored or `--session` route verified via `Request::Lookup` returned 404: fall back
            // to Home only when no open tab owns `id` or its parent family and no surviving parent exists.
            let root = crate::session_state::tab_root_of(s, &here, &id);
            let has_tab = s.tabs.iter().any(|t| !t.is_draft() && t.server == here && t.id == *root);
            if is_routed && !has_tab && !has_parent {
                if Tracked::untracked(&s.launch).cold_transcripts.contains_key(&id) {
                    s.launch.cold_transcripts.remove(&id);
                }
                *s.route = Route::Home;
                return true;
            }
            let is_fork_source = Tracked::untracked(&s.sessions)
                .iter()
                .any(|x| x.fork_source() == Some(id.as_str()));
            if has_tab || has_parent || is_fork_source || s.services.session_states.get(here.as_str(), &id).is_some() {
                if Tracked::untracked(&s.launch).cold_transcripts.contains_key(&id) {
                    s.launch.cold_transcripts.remove(&id);
                }
                return crate::session_state::missing(s, &id, tx) || pruned;
            }
            return pruned;
        }
        Incoming::Inbox { session, since, result } => match result {
            Ok(items) => return s.settle_inbox_read(&session, since, Some(&items), tx) || link_changed,
            Err(e) => { s.settle_inbox_read(&session, since, None, tx); failed(s, e, tx); }
        },
        Incoming::Worktrees { project, directories, managed } => {
            if s.worktrees_listed(project, directories, managed) {
                tx.wake_after(std::time::Duration::ZERO);
            }
        }
        Incoming::WorktreesFailed { project, error } => {
            if crate::projects::home::note_worktrees_listed(s, &project, false) {
                tx.wake_after(std::time::Duration::ZERO);
            }
            failed(s, error, tx);
        }
        Incoming::Branches { directory, search, generation, result } => return s.branches_listed(&directory, &search, generation, result.ok()),
        Incoming::InterruptAcknowledged { session, attempt, interrupted } => {
            stop::acknowledged(s, &session, attempt, interrupted);
        }
        Incoming::WorktreeCreated { project } => s.worktree_updated(&project),
        Incoming::RequestReplied(id) => s.reply_answered(&id, Ok(())),
        Incoming::PromptAccepted { session, id } => {
            let promoted = Tracked::untracked(&s.queue.starts).has(&session) && s.promote_start(&session, None, tx);
            if Tracked::untracked(&s.queue.starts).has_promoted_rollback(&session) { s.confirm_start_turn(&session); }
            let admitted = promoted | s.prompt_accepted(&session, &id) | s.admitted_send(&id);
            stop::note_idle_send_accepted(s, &session, &id);
            s.pump_outbox();
            return admitted;
        }
        Incoming::Event { ty, data } => {
            if crate::motion_log::wanted() { s.diag.motion_events.note(&ty); }
            return s.live_event(ty, data, tx);
        }
        m @ (Incoming::Delta(_)
        | Incoming::StepStreamed(_)
        | Incoming::PartLifecycle(_)
        | Incoming::UsageUpdated(_)
        | Incoming::ToolProgress { .. }
        | Incoming::ToolEvent(_)) => {
            let crate::events::Heard::Event(e) = s.apply_shared(m) else {
                return false;
            };
            if crate::motion_log::wanted() { s.diag.motion_events.note(&e.ty); }
            return s.react_live(&e, tx);
        }
        Incoming::Status(e) => status_toast::from_server(s, e),
        Incoming::Failed(e) => failed(s, e, tx),
        Incoming::ActiveFailed { error, epoch } => {
            reconnect::active_failed(s, &error, epoch, tx);
            return false;
        }
        Incoming::SessionsFailed { error, epoch } => {
            if !reconnect::shared_failed(s, &error, epoch, true, tx) { status_toast::from_wire(s, error); }
            return false;
        }
        Incoming::ProjectsFailed { error, epoch } => {
            if !reconnect::shared_failed(s, &error, epoch, false, tx) { status_toast::from_wire(s, error); }
            return false;
        }
        Incoming::StreamDown(e) => reconnect::stream_down(s, e, tx),
        Incoming::Unanswered(e) => reconnect::unanswered(s, e, tx),
        Incoming::SessionWrite { data, error } => {
            s.session_write_replied(&data, error, tx);
            return true;
        }
        Incoming::SendFailed { session, id, error } => {
            if s.handle_cancelled_failed(&session) { return false; }
            if s.unsent.journaled(&id) {
                s.send_failed(&id, &error);
                if s.unsent.state(&id) == Some(crate::send_failed::State::Failed) {
                    stop::send_failed(s, &session, &id);
                    if Tracked::untracked(&s.queue.starts).has_rollback(&session) {
                        s.start_failed(&session, &id, &error, tx);
                    }
                }
            } else {
                let handled = s.start_failed(&session, &id, &error, tx) || s.send_failed_in(&session, &id, &error);
                if s.unsent.state(&id) == Some(crate::send_failed::State::Failed) {
                    stop::send_failed(s, &session, &id);
                }
                if !handled {
                    status_toast::from_wire(s, error);
                }
            }
        }
        Incoming::Pending { session, directory, epoch, permissions, forms } => {
            if s.request_reads.is_stale(&session, directory.as_deref(), epoch) {
                return false;
            }
            let is_not_found = |e: &opencode_kit::wire_error::WireError| {
                matches!(e.kind, opencode_kit::wire_error::WireKind::Status { status: 404, .. })
            };
            let perm_failed = matches!(&permissions, Err(e) if !is_not_found(e));
            let form_failed = matches!(&forms, Err(e) if !is_not_found(e));
            let any_failed = perm_failed || form_failed;
            s.settle_pending(&session, directory.as_deref(), epoch, any_failed, tx);
            let mut changed = false;
            // Sync permissions and forms independently: a transient HTTP error on either endpoint
            // never prunes cached items, and a delayed GET never deletes a request that arrived
            // over SSE after `epoch` was stamped (`data.ts:2132,2182`).
            if let Ok(items) = permissions {
                changed |= resync::apply_pending_kind(s, &session, directory.as_deref(), epoch, false, items);
            }
            if let Ok(items) = forms {
                changed |= resync::apply_pending_kind(s, &session, directory.as_deref(), epoch, true, items);
            }
            resync::on_pending_landed(s, epoch, tx);
            return changed;
        }
        // Only the stream sends this in the app (`windows::peer::heard`); a test's or the fuzz
        // link's inbox gets the same resync.
        Incoming::Reconnected => {
            reconnect::arm_stream_gaps(s);
            s.resync_shared();
            return message(s, Incoming::Reconnected, tx);
        }
        Incoming::Opened => {
            reconnect::request_active(s, false);
            reconnect::request_shared(s, false);
            return message(s, Incoming::Opened, tx);
        }
        Incoming::Active { ids, epoch } => {
            // Overlay execution SSE events received while `Request::Active` was in flight so live
            // transitions supersede the snapshot (`packages/client/src/solid/data.ts:783-807`).
            let Some(deltas) = s.stops.active_sync.landed(epoch) else {
                return link_changed;
            };
            tx.animated();
            s.stops.note_active_snapshot(epoch);
            reconnect::sync_current_retry_wakes(s, tx);
            let mut merged: std::collections::HashSet<String> = ids.into_iter().collect();
            for (sid, started) in deltas {
                if started {
                    merged.insert(sid);
                } else {
                    merged.remove(&sid);
                }
            }
            let reconciled: Vec<String> = merged.iter().cloned().collect();
            if Tracked::untracked(&s.queue.starts).has_any_rollback() {
                for id in &reconciled {
                    if Tracked::untracked(&s.queue.starts).has(id) { s.promote_start(id, None, tx); }
                    if Tracked::untracked(&s.queue.starts).has_promoted_rollback(id) { s.confirm_start_turn(id); }
                }
            }
            s.stops.reconcile(&reconciled);
            stop::reconcile_idle_sends(s, &merged, epoch);
            stop::reconcile_held_stops(s, &merged, epoch);
            reconnect::active(s, &reconciled);
            // A stop the server hasn't confirmed yet stays stopped, whichever window pressed it.
            let next: std::collections::HashSet<String> = merged.into_iter().filter(|id| !s.stops.pending(id)).collect();
            if *Tracked::untracked(&s.running) != next {
                let old = std::mem::replace(&mut *s.running, next);
                if !old.is_empty() { opencode_ui::drop_off_ui(old); }
            }
            resync::on_active_landed(s, epoch, tx);
        }
        Incoming::Projects { mut projects, epoch } => {
            if !s.stops.active_sync.projects_landed(epoch) {
                if !projects.is_empty() { opencode_ui::drop_off_ui(projects); }
                return link_changed;
            }
            reconnect::sync_current_retry_wakes(s, tx);
            crate::projects::preserve_project_activity(Tracked::untracked(&s.projects), &mut projects);
            let latest: HashMap<&str, i64> = Tracked::untracked(&s.sessions).iter().fold(HashMap::new(), |mut m, info| {
                let e = m.entry(info.project.as_str()).or_insert(0);
                *e = (*e).max(Tracked::untracked(&s.recent_page).active_ms(info));
                m
            });
            let key = |p: &Project| latest.get(p.id.as_str()).copied().unwrap_or(0).max(p.active);
            projects.sort_by(|a, b| crate::projects::cmp_projects_at(a, key(a), b, key(b)));
            if resync::projects_eq(Tracked::untracked(&s.projects), &projects) {
                if !projects.is_empty() { opencode_ui::drop_off_ui(projects); }
                return link_changed;
            }
            s.session_search.invalidate();
            tx.animated();
            let old = std::mem::replace(&mut *s.projects, projects);
            if !old.is_empty() {
                s.migrate_closed_from_prior(&old);
                opencode_ui::drop_off_ui(old);
            }
        }
        Incoming::DefaultDirectory(seq, directory) => { let empty = directory.is_empty(); crate::start_location::answered(s, seq, directory); if empty { return false; } }
        Incoming::Flags { directory, req, outcome } => crate::session::meta::flags::answered(s, req, directory, outcome, tx),
        Incoming::ProjectOpened { requested, location, projects, session } => {
            s.stops.active_sync.note_projects_opened();
            reconnect::sync_current_retry_wakes(s, tx);
            let pid = location.project_id.clone();
            s.apply_project_opened(&requested, location, projects, session, tx);
            // Home already lists worktrees when its selection settles.
            if !matches!(*s.route, Route::Home) {
                s.ensure_project_worktrees(&pid);
            }
        }
        Incoming::ProjectOpenFailed { directory, error } => {
            crate::projects::registration_finished(s, &directory);
            crate::projects::home::note_project_open_failed(s, &directory, tx);
            failed(s, error, tx);
        }
        Incoming::Settled { ticket, result } => settled(s, ticket, result, tx),
        Incoming::Created(mut info, req_id) => {
            if let Some(changed) = s.created_ack(&mut info, tx) { return changed; }
            let id = info.id.clone();
            // A command sent from a draft started it: promote its originating draft by `req_id`.
            let open_now = s.promote_created(req_id.as_deref(), &id, &info.directory, tx);
            if s.session(&id).is_none() {
                let rows = &mut *s.sessions;
                opencode_runtime::recent_page::reserve_sessions_for_push(rows, 1);
                rows.insert(0, info);
            }
            *s.diag.status = s.live_status();
            if open_now {
                s.open(&id, tx);
            }
        }
    }
    true
}
