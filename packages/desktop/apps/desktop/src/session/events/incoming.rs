//! `poll`'s server messages: the replies to this window's own reads and writes (its inbox), and
//! its server's stream events, which the server's copy took once and each window reacts to
//! (`windows::peer`, `events`).

use std::collections::HashMap;

use opencode_kit::client::{Incoming, Ticket, TicketKind};
use opencode_kit::model::{Pending, SessionInfo};
use rune::{Tracked, Tx};

use crate::{App, Route, attachments, fork, permission, reconnect, status_toast, stop};

mod batch;

#[cfg(feature = "perf-monitor")]
pub(crate) use batch::backlog_bytes;
pub(crate) use batch::{begin_frame_slice, has_backlog, poll, poll_background, stream_slice_exhausted};

fn has_session_tab(s: &App, server: &opencode_kit::servers::ServerKey, id: &str) -> bool {
    Tracked::untracked(&s.tabs).iter().any(|t| !t.is_draft() && t.server == *server && t.id == id)
}

fn deleted_ids(s: &App, server: &opencode_kit::servers::ServerKey, id: &str, deleted: &[String]) -> (Vec<String>, bool) {
    let mut ids = Vec::with_capacity(deleted.len().max(1));
    ids.push(id.to_owned());
    for del in deleted {
        if !ids.iter().any(|x| x == del) {
            ids.push(del.clone());
        }
    }
    Tracked::untracked(&s.services.session_states).extend_descendants(server.as_str(), &mut ids);
    let mut open_deleted = false;
    if let Route::Session { id: open, server: on } = &*s.route && on == server {
        let chain: Vec<&str> = s.ancestors(open).collect();
        let open_root = crate::launch::saved::page_tab::root_of(s, open);
        let below = if ids.iter().any(|d| d == open_root) {
            open_deleted = true;
            &chain[..]
        } else if let Some(hit) = chain.iter().rposition(|a| ids.iter().any(|d| d == a)) {
            open_deleted = true;
            &chain[..hit]
        } else {
            &[][..]
        };
        let before = ids.len();
        for anc in below.iter().rev() {
            if !ids.iter().any(|d| d == anc) {
                ids.push((*anc).to_owned());
            }
        }
        if ids.len() != before {
            Tracked::untracked(&s.services.session_states).extend_descendants(server.as_str(), &mut ids);
        }
    }
    (ids, open_deleted)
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

fn react_heard(s: &mut App, h: &crate::events::Heard, motion_wanted: bool, need_heard_check: &mut bool, tx: &mut Tx) -> bool {
    let mut changed = false;
    let is_status = matches!(
        h,
        crate::events::Heard::Message(m)
            if matches!(**m, Incoming::Status(_) | Incoming::Failed(_) | Incoming::Inbox { result: Err(_), .. } | Incoming::ProjectOpenFailed { .. } | Incoming::ActiveFailed(_) | Incoming::StreamDown(_) | Incoming::Unanswered(_))
    );
    if is_status {
        *need_heard_check = true;
    } else if *need_heard_check {
        changed |= reconnect::heard(s);
        *need_heard_check = false;
    }
    changed |= match h {
        crate::events::Heard::Event(e) => {
            if motion_wanted { s.diag.motion_events.note(&e.ty); }
            // Snapshot pre-removal inbox order before `react_live` mutates `sessions`, then
            // let Inbox layout open the successor on server-pushed `session.deleted` / `session.archived`
            // (`packages/app/src/shell/tabs/tabs.tsx:739-810`, `opencode#66558`).
            if matches!(e.ty.as_str(), "session.deleted" | "session.archived") {
                s.record_inbox_shown();
            }
            let deleted = (e.ty == "session.deleted")
                .then(|| e.data["sessionID"].as_str().filter(|sid| !sid.is_empty()))
                .flatten()
                .map(|id| {
                    let server = crate::servers::runtime::active(s).clone();
                    let (ids, gone) = deleted_ids(s, &server, id, &e.done.deleted);
                    (id, server, ids, gone)
                });
            let gone = deleted.as_ref().is_some_and(|(_, _, _, gone)| *gone);
            let reacted = s.react_live(e, tx);
            let mut moved = false;
            let mut marked_missing = false;
            if let Some((id, server, ids, _)) = deleted {
                if let Some(archive) = s.sidebar_inbox.archives.get_mut(&server) {
                    archive.list.retain(|a| !ids.iter().any(|d| d == a.id));
                }
                s.close_browser_tabs_for_session(id);
                crate::session_menu::unread::set(s, &server, id, false);
                crate::notifications::seen(s, id);
                crate::session_menu::preferences::forget(s, &server, id);
                crate::pickers::saved::forget(s, id);
                for del in &ids {
                    crate::panels::width::forget_session_compact(s, del);
                }
                s.forget_session_queues(&ids);
                crate::tabs::snooze::forget(s, &server, &ids);
                moved = s.on_server_inbox_removed(&server, id, &ids, false, tx);
                if !moved {
                    let open_here = match &*s.route {
                        Route::Session { id: open, server: on } if *on == server => Some(open.clone()),
                        _ => None,
                    };
                    let open_deleted = open_here.as_deref().is_some_and(|open| ids.iter().any(|d| d == open));
                    let open_chain: Vec<String> = match open_here.as_deref() {
                        Some(open) if open_deleted => s.ancestors(open).filter(|a| ids.iter().any(|d| d == a)).map(str::to_owned).collect(),
                        _ => Vec::new(),
                    };
                    let surviving_parent = surviving_parent_for(s, id, &ids, e.done.deleted_parent.as_deref(), open_here.as_deref().filter(|_| open_deleted));
                    let mark_root = open_deleted
                        || ids.iter().any(|d| {
                            has_session_tab(s, &server, d)
                                || Tracked::untracked(&s.services.session_states).has_or_is_parent(server.as_str(), d)
                        });
                    for del in &ids {
                        let should_mark = (del == id && mark_root)
                            || open_chain.iter().any(|a| a == del)
                            || has_session_tab(s, &server, del)
                            || Tracked::untracked(&s.services.session_states).has_or_is_parent(server.as_str(), del);
                        if should_mark {
                            let parent_hint = if del == id {
                                surviving_parent.as_deref()
                            } else {
                                surviving_parent.as_deref().or(Some(id))
                            };
                            marked_missing |= crate::session_state::missing_on_server(
                                s,
                                &server,
                                del,
                                parent_hint,
                                gone.then_some(&mut *tx),
                            );
                        }
                    }
                }
            } else if e.ty == "session.archived" && let Some(id) = e.data["sessionID"].as_str() {
                let server = crate::servers::runtime::active(s).clone();
                moved = s.on_server_inbox_removed(&server, id, &[], true, tx);
            }
            if moved { *need_heard_check = true; }
            // A session deleted or archived elsewhere leaves the sidebar on its springs, as an
            // archive here does (`tabs::strip_motion`), unless its page was showing: that
            // page changes, and lands at once.
            if matches!(e.ty.as_str(), "session.deleted" | "session.archived") && !gone && !moved {
                tx.animated();
            }
            reacted | gone | moved | marked_missing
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
            crate::location_missing::reconnected(s, tx);
            s.sidebar_inbox.branches.reconnected(&active_server);
            // Re-fetch slash commands and mention catalogs after reconnect (`packages/client/src/solid/data.ts:2541-2544`).
            s.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.invalidate(&active_server, None);
            s.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_catalog(&active_server, None);
            reconnect::back(s);
            crate::plugin_host::bridge::servers::on_stream_up(s, &active_server);
            // Terminals that failed under the old connection attach again (`server.connected`).
            s.kernel.slots.get_mut(&crate::terminal::TERMINAL).connections += 1;
            s.pump_outbox();
            crate::session_viewed::connected(s);
            s.stream_back();
            s.check_sends();
            s.reconnected_starts(tx);
            s.resync_view();
            crate::session_state::reconnected(s, tx);
            crate::settings::pages::extensions::on_server_reconnected(s, &active_server);
            crate::session::meta::flags::reset_server(s);
            #[cfg(not(target_arch = "wasm32"))]
            {
                crate::surfaces::browser::rpc::on_sse_connected(s, &active_server);
                if crate::servers::runtime::is_local_sidecar(&active_server) { crate::plugin_host::on_sidecar_plugins_updated(s, &active_server); }
            }
            // A restarted server forgets its file watches (`server.connected` in Desktop), and a
            // change made meanwhile went unreported.
            crate::files::watch::connected(s);
            crate::files::watch::reread(s);
        }
        // The first open: the link was never down, but the health poll can stand down now.
        Incoming::Opened => {
            reconnect::back(s);
            crate::inbox_model::retry_failed_archived(s);
            let active_server = crate::servers::runtime::active(s).clone();
            reconnect::note_server_version(s, &active_server);
            crate::plugin_host::bridge::servers::on_stream_up(s, &active_server);
            crate::start_location::ask(s);
            s.reconnected_starts(tx);
            crate::files::watch::connected(s);
            #[cfg(not(target_arch = "wasm32"))]
            crate::surfaces::browser::rpc::on_sse_connected(s, &active_server);
        }
        Incoming::Status(e) => status_toast::from_server(s, e),
        Incoming::Failed(e) => failed(s, e, tx),
        Incoming::ActiveFailed(e) => reconnect::active_failed(s, &e, tx),
        Incoming::StreamDown(e) => {
            let active_server = crate::servers::runtime::active(s).clone();
            #[cfg(not(target_arch = "wasm32"))]
            crate::surfaces::browser::rpc::on_sse_disconnected(s, &active_server);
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
    if reconnect::shared_failed(s, &e, tx) || permission::failed(s, &e) {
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
        TicketKind::TakeBack => crate::rewind::take_back::settled(s, session, attempt, result.is_ok()),
    }
}

/// One reply to this window's own reads and writes.
pub(crate) fn reply(s: &mut App, m: Incoming, tx: &mut Tx) -> bool {
    let link_changed = !matches!(m, Incoming::Status(_) | Incoming::Failed(_) | Incoming::Inbox { result: Err(_), .. } | Incoming::ProjectOpenFailed { .. } | Incoming::ActiveFailed(_) | Incoming::StreamDown(_) | Incoming::Unanswered(_) | Incoming::SendFailed { .. })
        && reconnect::heard(s);
    match m {
        Incoming::Sessions(list) => {
            s.stops.active_sync.sessions_landed();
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
            let revert_sid = info.revert().map(|b| (info.id.clone(), b.to_owned()));
            let (visible_meta, cost_changed, root_and_tab) = match s.session_index(&info.id) {
                Some(idx) => {
                    let old = &rune::Tracked::untracked(&s.sessions)[idx];
                    info.viewed = info.viewed.max(old.viewed);
                    let meta = old.title != info.title
                        || old.directory != info.directory
                        || old.parent != info.parent
                        || old.project != info.project
                        || old.revert() != info.revert()
                        || old.outcome_str() != info.outcome_str()
                        || old.archived() != info.archived()
                        || old.browser != info.browser
                        || old.model != info.model
                        || old.agent != info.agent;
                    let cost_changed = old.cost.to_bits() != info.cost.to_bits();
                    let any = meta || cost_changed || !crate::session_cost::session_info_eq(old, &info);
                    if any {
                        let same_lineage = old.parent == info.parent && old.directory == info.directory;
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
                    let root = s.root_of(&info.id).to_owned();
                    let tab_before = s.tab_status(&root);
                    s.sessions.push(info);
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
                || s.tab_layout() == crate::layout_state::TabLayout::Inbox
                || s.kernel.slots.get(&crate::switcher::SWITCHER).is_open()
                || matches!(&*s.route, crate::Route::Session { id, .. } if s.root_of(id) == root);
            return link_changed
                || promoted
                || recent_changed
                || visible_meta
                || tab_before != tab_after
                || shown_here
                || (cost_changed && s.shows_session_usage(&sid));
        }
        Incoming::Children { sessions, .. } => return s.children_listed(sessions) || link_changed,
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
            let has_inbox = Tracked::untracked(&s.inboxes).contains_key(&session);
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
            if Tracked::untracked(&s.queue.starts).has_promoted_rollback(&session) && s.has_server_turn(&session) { s.confirm_start_turn(&session); }
            crate::subagents::marks::note_transcript(s, &session);
            reconnect::page_in(s, &session);
            if has_inbox {
                s.settle_inbox(&session, &delivered);
            }
            if (first || cold) && s.route == Route::here(session.clone()) {
                // Guarantee 8: the first load of the open session lands, nothing grows in. One
                // read up from its end (a place kept from the last run) stays where it is: landing
                // the end's follow would carry it there.
                session_view::jump::settle(s, tx);
            }
        }
        Incoming::LookupMissing(id) => {
            if s.start_lookup_missing(&id, tx) {
                return true;
            }
            // A restored or `--session` route verified via `Request::Lookup` returned 404: fall back
            // to Home only when no open tab owns `id` or its parent family.
            let here = crate::servers::runtime::active(s);
            let root = crate::session_state::tab_root_of(s, here, &id);
            let has_tab = s.tabs.iter().any(|t| !t.is_draft() && t.server == *here && t.id == *root);
            if s.route == Route::here(id.clone()) && !has_tab {
                if Tracked::untracked(&s.launch).cold_transcripts.contains_key(&id) {
                    s.launch.cold_transcripts.remove(&id);
                }
                *s.route = Route::Home;
                return true;
            }
            if has_tab || s.services.session_states.get(here.as_str(), &id).is_some() {
                if Tracked::untracked(&s.launch).cold_transcripts.contains_key(&id) {
                    s.launch.cold_transcripts.remove(&id);
                }
                return crate::session_state::missing(s, &id, tx);
            }
            return false;
        }
        Incoming::Inbox { session, since, result } => match result {
            Ok(items) => return s.settle_inbox_read(&session, since, Some(&items), tx) || link_changed,
            Err(e) => { s.settle_inbox_read(&session, since, None, tx); failed(s, e, tx); }
        },
        Incoming::Worktrees { project, directories, managed } => s.worktrees_listed(project, directories, managed),
        Incoming::Branches { directory, search, result } => return s.branches_listed(&directory, &search, result.ok()),
        Incoming::InterruptAcknowledged { session, attempt, interrupted } => {
            stop::acknowledged(s, &session, attempt, interrupted);
        }
        Incoming::WorktreeCreated { project } => s.worktree_updated(&project),
        Incoming::RequestReplied(id) => s.reply_answered(&id, Ok(())),
        Incoming::SecretFormSettled { form, name, error } => s.secret_form_settled(&form, &name, error),
        Incoming::PromptAccepted { session, id } => {
            let promoted = Tracked::untracked(&s.queue.starts).has(&session) && s.promote_start(&session, None, tx);
            if Tracked::untracked(&s.queue.starts).has_promoted_rollback(&session) { s.confirm_start_turn(&session); }
            let admitted = promoted | s.prompt_accepted(&session, &id) | s.admitted_send(&id);
            s.pump_outbox();
            return admitted;
        }
        Incoming::Event { ty, data } => {
            if crate::motion_log::wanted() { s.diag.motion_events.note(&ty); }
            return s.live_event(ty, data, tx);
        }
        Incoming::ToolProgress { session_id, assistant_message_id, id, location, raw_metadata, prepared } => {
            if crate::motion_log::wanted() { s.diag.motion_events.note("session.tool.progress"); }
            let crate::events::Heard::Event(e) = s.apply_shared(Incoming::ToolProgress {
                session_id,
                assistant_message_id,
                id,
                location,
                raw_metadata,
                prepared,
            }) else {
                return false;
            };
            return s.react_live(&e, tx);
        }
        Incoming::ToolEvent(ev) => {
            if crate::motion_log::wanted() { s.diag.motion_events.note(ev.event_type()); }
            let crate::events::Heard::Event(e) = s.apply_shared(Incoming::ToolEvent(ev)) else {
                return false;
            };
            return s.react_live(&e, tx);
        }
        Incoming::Status(e) => status_toast::from_server(s, e),
        Incoming::Failed(e) => failed(s, e, tx),
        Incoming::ActiveFailed(e) => {
            reconnect::active_failed(s, &e, tx);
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
                if Tracked::untracked(&s.queue.starts).has_rollback(&session) && s.unsent.state(&id) == Some(crate::send_failed::State::Failed) {
                    s.start_failed(&session, &id, &error, tx);
                }
            } else if !s.start_failed(&session, &id, &error, tx) && !s.send_failed(&id, &error) {
                status_toast::from_wire(s, error);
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
                changed |= apply_pending_kind(s, &session, directory.as_deref(), epoch, false, items);
            }
            if let Ok(items) = forms {
                changed |= apply_pending_kind(s, &session, directory.as_deref(), epoch, true, items);
            }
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
            return message(s, Incoming::Opened, tx);
        }
        Incoming::Active(ids) => {
            tx.animated();
            // Overlay execution SSE events received while `Request::Active` was in flight so live
            // transitions supersede the snapshot (`packages/client/src/solid/data.ts:783-807`).
            let deltas = s.stops.active_sync.landed();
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
            reconnect::active(s, &reconciled);
            // A stop the server hasn't confirmed yet stays stopped, whichever window pressed it.
            let next: std::collections::HashSet<String> = merged.into_iter().filter(|id| !s.stops.pending(id)).collect();
            if *Tracked::untracked(&s.running) != next {
                let old = std::mem::replace(&mut *s.running, next);
                if !old.is_empty() { opencode_ui::drop_off_ui(old); }
            }
        }
        Incoming::Projects(mut projects) => {
            s.stops.active_sync.projects_landed();
            let latest: HashMap<&str, i64> = Tracked::untracked(&s.sessions).iter().fold(HashMap::new(), |mut m, info| {
                let e = m.entry(info.project.as_str()).or_insert(0);
                *e = (*e).max(Tracked::untracked(&s.recent_page).active_ms(info));
                m
            });
            projects.sort_by_key(|p| std::cmp::Reverse(latest.get(p.id.as_str()).copied().unwrap_or(0).max(p.active)));
            if projects_eq(Tracked::untracked(&s.projects), &projects) {
                if !projects.is_empty() { opencode_ui::drop_off_ui(projects); }
                return link_changed;
            }
            s.session_search.invalidate();
            tx.animated();
            let old = std::mem::replace(&mut *s.projects, projects);
            if !old.is_empty() { opencode_ui::drop_off_ui(old); }
        }
        Incoming::DefaultDirectory(directory) => crate::start_location::answered(s, directory),
        Incoming::Flags { directory, req, outcome } => crate::session::meta::flags::answered(s, req, directory, outcome, tx),
        Incoming::ProjectOpened { requested, location, projects, session } => {
            let pid = location.project_id.clone();
            s.apply_project_opened(&requested, location, projects, session, tx);
            if opencode_kit::model::project_git(&pid)
                && !s.kernel.slots.untracked(&crate::new_worktree::NEW_WORKTREE).is_listed(&pid)
            {
                s.list_worktrees(&pid);
            }
        }
        Incoming::ProjectOpenFailed { directory, error } => {
            crate::projects::home::note_project_open_failed(s, &directory, tx);
            failed(s, error, tx);
        }
        Incoming::Settled { ticket, result } => settled(s, ticket, result, tx),
        #[cfg(not(target_arch = "wasm32"))]
        Incoming::PromptGate { session, directory, release } => {
            crate::surfaces::browser::rpc::hold_start_gate(s, &session, &directory, release);
            return false;
        }
        Incoming::Created(mut info) => {
            if let Some(changed) = s.created_ack(&mut info, tx) { return changed; }
            let id = info.id.clone();
            // A command sent from a draft started it: the draft's tab becomes its tab.
            if let Some(draft) = s.promote_draft(&id, &info.directory) {
                s.composer_ext.pickers.promote_draft(&draft, &id);
                crate::pickers::saved::save(s, &draft);
                crate::pickers::saved::save(s, &id);
            }
            if s.session(&id).is_none() {
                s.sessions.insert(0, info);
            }
            *s.diag.status = s.live_status();
            s.open(&id, tx);
        }
    }
    true
}

impl App {
    /// Removes `sid` and any descendant subagents from the server's shared session data when
    /// `session.deleted` arrives over SSE. Returns `(removed_any, deleted_ids, surviving_parent)`
    /// where `deleted_ids` always begins with `sid` plus any descendants found in `self.sessions`,
    /// and `surviving_parent` is the first surviving ancestor of `sid` snapshotted before removal.
    pub(super) fn apply_deleted(&mut self, sid: &str) -> (bool, Vec<String>, Option<String>) {
        let mut gone = vec![sid.to_owned()];
        let mut at = 0;
        {
            let sessions = Tracked::untracked(&self.sessions);
            while at < gone.len() {
                let children: Vec<String> = sessions
                    .iter()
                    .filter(|s| {
                        s.parent.as_deref() == Some(gone[at].as_str())
                            && !gone.iter().any(|g| g == s.id.as_ref())
                    })
                    .map(|s| s.id.to_string())
                    .collect();
                gone.extend(children);
                at += 1;
            }
        }
        let surviving_parent = self
            .ancestors(sid)
            .skip(1)
            .find(|anc| {
                !gone.iter().any(|g| g == anc)
                    && (self.session_untracked(anc).is_some()
                        || !crate::session_state::is_missing(self, anc))
            })
            .map(str::to_owned);
        let mut removed = if Tracked::untracked(&self.sessions).iter().any(|s| gone.iter().any(|id| id == s.id)) {
            let before = Tracked::untracked(&self.sessions).len();
            self.sessions.retain(|s| !gone.iter().any(|id| id == s.id));
            Tracked::untracked(&self.sessions).len() != before
        } else {
            false
        };
        for id in &gone {
            if Tracked::untracked(&self.running).contains(id) { removed |= self.running.remove(id); }
            if Tracked::untracked(&self.inboxes).contains_key(id) { removed |= self.inboxes.remove(id).is_some(); }
        }
        (removed, gone, surviving_parent)
    }
}

/// Applies one successful `/permission` (`is_form = false`) or `/form` (`is_form = true`) snapshot
/// for `session` at `epoch`: prunes only entries of that kind (and matching `directory` for
/// `session == "global"`) absent from `items` and NOT received over SSE after `epoch` was stamped,
/// then merges `items`.
fn apply_pending_kind(s: &mut App, session: &str, directory: Option<&str>, epoch: u64, is_form: bool, items: Vec<Pending>) -> bool {
    let matches_kind = |p: &Pending| matches!(p, Pending::Form { .. }) == is_form;
    let matches_dir = |p: &Pending| {
        session != "global"
            || match (p.directory(), directory.filter(|d| !d.is_empty())) {
                (Some(a), Some(b)) => opencode_kit::path::same(opencode_kit::path::trim(a), opencode_kit::path::trim(b)),
                (None, None) => true,
                _ => false,
            }
    };
    let to_drop: Vec<String> = s.requests.iter().filter(|(sid, id)| {
        sid == session
            && !items.iter().any(|i| i.id() == id)
            && !s.request_reads.arrived_after(id, epoch)
            && match s.pending.iter().find(|p| p.id() == id) {
                Some(p) => matches_kind(p) && matches_dir(p),
                None => session != "global" && (!id.starts_with("per")) == is_form,
            }
    }).map(|(_, id)| id.clone()).collect();
    let mut changed = false;
    let mut dropped: Vec<String> = s.pending.iter().filter(|p| {
        p.session() == session && matches_kind(p) && matches_dir(p)
            && !items.iter().any(|i| i.id() == p.id())
            && !s.request_reads.arrived_after(p.id(), epoch)
    }).map(|p| p.id().to_owned()).collect();
    if !dropped.is_empty() {
        let reads = &s.request_reads;
        s.pending.retain(|p| {
            p.session() != session || !matches_kind(p) || !matches_dir(p)
                || items.iter().any(|i| i.id() == p.id()) || reads.arrived_after(p.id(), epoch)
        });
        changed = true;
    }
    if !to_drop.is_empty() {
        s.requests.retain(|(sid, id)| sid != session || !to_drop.iter().any(|d| d == id));
        for id in to_drop { if !dropped.iter().any(|d| d == &id) { dropped.push(id); } }
        changed = true;
    }
    for id in &dropped {
        s.request_reads.forget_sse(id);
        s.kernel.slots.get_mut(&crate::question::QUESTION).forget(id);
        s.kernel.slots.get_mut(&crate::permission::PERMISSION_SENT).0.remove(id);
        crate::notifications::answered(s, id);
    }
    for p in items { changed |= s.add_pending(p); }
    changed
}

fn projects_eq(a: &[opencode_kit::model::Project], b: &[opencode_kit::model::Project]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.id == y.id && x.name == y.name && x.directory == y.directory && x.active == y.active && x.icon == y.icon
        })
}
