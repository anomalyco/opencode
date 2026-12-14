//! Optimistic tab teardown, stash/restore, bulk delete, and permanent cleanup for session deletion.

use opencode_kernel::Slot;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::{SessionMenuHost, send_delete, undelete};
use crate::archive_trail::TabWas;
use crate::tabs::{ClosedTab, Tab, TabKind};
use crate::{App, Route};

/// A tab (or active tabless Inbox page) hidden on delete confirm so Undo or server failure
/// restores it in its exact prior place without leaking into "Recently closed".
#[derive(Clone, Debug)]
pub(crate) enum DeletedTab {
    Tab { entry: ClosedTab, was: TabWas },
    Page { server: ServerKey, id: String },
}

/// One pending bulk-deleted session tree and the tabs closed when it was hidden.
#[derive(Clone, Debug)]
pub(crate) struct DeletedEntry {
    pub server: ServerKey,
    pub session: String,
    pub hidden: Vec<SessionInfo>,
    pub tabs: Vec<DeletedTab>,
}

#[derive(Default)]
pub(crate) struct DeletedTabs {
    pub(super) staged: Vec<DeletedTab>,
    pub(super) in_flight: Vec<(ServerKey, String, Vec<DeletedTab>)>,
}

pub(crate) static DELETED_TABS: Slot<DeletedTabs> = Slot::new();

impl App {
    pub(super) fn on_sessions_hidden_impl(&mut self, server: &ServerKey, ids: &[String], tx: &mut Tx) {
        if let Some(arch) = self.sidebar_inbox.archives.get_mut(server) {
            arch.list.retain(|a| !ids.iter().any(|id| id.as_str() == a.id.as_str()));
        }
        self.hide_home_project_sessions(server, ids);
        self.session_search.invalidate();
        let tabs = self.hide_deleted_session_tabs(server, ids, tx);
        self.kernel.slots.get_mut(&DELETED_TABS).staged = tabs;
    }

    pub(super) fn on_sessions_unhidden_impl(&mut self, server: &ServerKey, session: &str, restored: &[SessionInfo], tx: &mut Tx) {
        crate::servers::runtime::with_server(self, server, |s| {
            for info in restored {
                if info.is_archived() {
                    s.inbox_file(info.clone());
                }
            }
        });
        self.invalidate_home_project_sessions(server);
        self.session_search.invalidate();
        let mut tabs = Vec::new();
        {
            let in_flight = &mut self.kernel.slots.get_mut(&DELETED_TABS).in_flight;
            let mut keep = Vec::with_capacity(in_flight.len());
            for entry in in_flight.drain(..) {
                if entry.0 == *server
                    && (entry.1 == session || restored.iter().any(|info| info.id.as_str() == entry.1.as_str()))
                {
                    tabs.extend(entry.2);
                } else {
                    keep.push(entry);
                }
            }
            *in_flight = keep;
        }
        self.restore_deleted_session_tabs(tabs, tx);
    }

    pub(super) fn on_sessions_removed_impl(&mut self, server: &ServerKey, gone: &[String], tx: &mut Tx) {
        self.kernel
            .slots
            .get_mut(&DELETED_TABS)
            .in_flight
            .retain(|(srv, sid, _)| !(*srv == *server && gone.iter().any(|g| g == sid)));
        if let Some(arch) = self.sidebar_inbox.archives.get_mut(server) {
            arch.list.retain(|a| !gone.iter().any(|g| g.as_str() == a.id.as_str()));
        }
        self.hide_home_project_sessions(server, gone);
        self.invalidate_home_project_sessions(server);
        self.session_search.invalidate();
        for sid in gone {
            self.close_browser_tabs_for_session(sid);
            let recent_key = crate::view::sidebar::state::key(server.as_str(), sid);
            self.project_state.recent.unpin(&recent_key);
        }
        crate::tabs::pins::update(self, |d| {
            let mut changed = false;
            for sid in gone {
                changed |= d.unpin(&crate::tabs::pins::PinRef::new(server.clone(), sid.as_str()));
            }
            changed
        });
        crate::shell::navigation::groups::update(self, |d| {
            let mut changed = false;
            for sid in gone {
                let key = crate::shell::navigation::groups::nav_key(server, sid);
                changed |= d.assign_group(&key, None);
            }
            changed
        });
        crate::servers::runtime::with_server(self, server, |s| {
            s.forget_history(|_, x| gone.iter().any(|g| g == x));
        });
        let open_gone = matches!(
            &*self.route,
            Route::Session { id: open, server: on }
                if on == server && (gone.iter().any(|g| g == open) || {
                    let root = crate::session_state::tab_root_of(self, server, open);
                    gone.iter().any(|g| g.as_str() == root.as_ref())
                })
        );
        self.clear_deleted_tab_refs(server, gone, tx);
        let removed_indices: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.is_draft() && t.server == *server && gone.iter().any(|g| g == &t.id))
            .map(|(i, _)| i)
            .collect();
        let mut closed_sessions = Vec::new();
        for i in removed_indices.into_iter().rev() {
            let tab = self.tabs.remove(i);
            self.notify_tab_closed_groups(&tab);
            closed_sessions.push((tab.server, tab.id));
        }
        self.gestures.closed.remove_on(server, |id| gone.iter().any(|g| g == id));
        crate::tabs::snooze::forget(self, server, gone);
        if open_gone {
            if let Some(next) = self.pick_inbox_successor(server, gone) {
                self.open_inbox_session(&next, tx);
            } else {
                self.go_home(tx);
            }
        }
        for (srv, sid) in closed_sessions {
            crate::shell::memory_reclaim::on_tab_closed(self, &srv, &sid, open_gone, tx);
            let still_open = self.tabs.iter().any(|t| !t.is_draft() && t.id == sid)
                || matches!(&*self.route, Route::Session { id: rid, .. } if rid == &sid);
            if !still_open {
                self.leave_session_queue_edit(&sid);
                self.hibernate_browser_tabs_for_session(&sid);
            }
        }
        App::save_tabs(self);
    }

    pub(crate) fn send_delete(&mut self, server: ServerKey, session: String, hidden: Vec<SessionInfo>, tabs: Vec<DeletedTab>, tx: &mut Tx) {
        if !tabs.is_empty() {
            let in_flight = &mut self.kernel.slots.get_mut(&DELETED_TABS).in_flight;
            in_flight.retain(|(srv, sid, _)| !(*srv == server && *sid == session));
            in_flight.push((server.clone(), session.clone(), tabs));
        }
        send_delete(self, server, session, hidden, tx);
    }

    pub(crate) fn undelete(&mut self, server: &ServerKey, session: &str, hidden: Vec<SessionInfo>, tabs: Vec<DeletedTab>, tx: &mut Tx) {
        undelete(self, server, session, hidden, tx);
        self.restore_deleted_session_tabs(tabs, tx);
    }

    fn clear_deleted_tab_refs(&mut self, server: &ServerKey, ids: &[String], tx: &mut Tx) {
        if self
            .previewed_tab()
            .and_then(|uid| self.tab(uid))
            .is_some_and(|t| !t.is_draft() && t.server == *server && ids.iter().any(|id| id == &t.id))
        {
            self.clear_preview(tx);
        }
        if self
            .gestures
            .home_return_tab
            .as_deref()
            .and_then(|uid| self.tab(uid))
            .is_some_and(|t| !t.is_draft() && t.server == *server && ids.iter().any(|id| id == &t.id))
        {
            *self.gestures.home_return_tab = None;
        }
    }

    /// Closes open session tabs matching `(server, ids)` on Frame 0 and detaches their
    /// `ClosedTab` entries out of `gestures.closed` so pending deletes never leak into
    /// "Recently closed", while returning them for Undo or server failure restore.
    pub(crate) fn hide_deleted_session_tabs(&mut self, server: &ServerKey, ids: &[String], tx: &mut Tx) -> Vec<DeletedTab> {
        self.clear_deleted_tab_refs(server, ids, tx);
        let current_uid = self.current_tab();
        let open_route_id = match &*self.route {
            Route::Session { id: open, server: on } if on == server => {
                let root = crate::session_state::tab_root_of(self, server, open);
                (ids.iter().any(|g| g == open) || ids.iter().any(|g| g.as_str() == root.as_ref())).then(|| open.clone())
            }
            _ => None,
        };
        let delete_current = open_route_id.is_some();
        let successor = delete_current.then(|| self.pick_inbox_successor(server, ids)).flatten();
        let mut matching: Vec<(String, String, TabWas)> = Vec::new();
        for sid in ids {
            if let Some(uid) = self.tabs.iter().find(|t| !t.is_draft() && t.is(server, sid)).map(Tab::uid)
                && !matching.iter().any(|(u, _, _)| u == &uid)
            {
                let was = if current_uid.as_deref() == Some(uid.as_str()) { TabWas::Shown } else { TabWas::Behind };
                matching.push((uid, sid.clone(), was));
            }
        }
        matching.sort_by_key(|(_, _, was)| *was == TabWas::Shown);
        let had_shown_tab = matching.iter().any(|(_, _, was)| *was == TabWas::Shown);
        let has_successor = successor.is_some();
        if let Some(next) = successor {
            self.open_inbox_session(&next, tx);
        }
        let mut detached = Vec::new();
        for (uid, sid, was) in matching {
            App::close_tab(self, &uid, tx);
            if let Some(entry) = self.gestures.closed.take_on(&self.tabs, server, &sid) {
                detached.push(DeletedTab::Tab { entry, was });
            }
        }
        if !detached.is_empty() {
            App::save_tabs(self);
        }
        if delete_current && !had_shown_tab {
            if !has_successor {
                self.go_home(tx);
            }
            if let Some(id) = open_route_id {
                detached.push(DeletedTab::Page { server: server.clone(), id });
            }
        }
        detached
    }

    fn restore_deleted_session_tabs(&mut self, tabs: Vec<DeletedTab>, tx: &mut Tx) {
        if tabs.is_empty() {
            return;
        }
        let mut saved = false;
        let mut reopen_page: Option<(ServerKey, String)> = None;
        let mut select_uid: Option<String> = None;
        for item in tabs.into_iter().rev() {
            match item {
                DeletedTab::Tab { entry, was } => {
                    let already = self
                        .tabs
                        .iter()
                        .any(|t| t.kind == TabKind::Session && t.is(&entry.tab.server, &entry.tab.id));
                    let uid = if already {
                        entry.tab.uid()
                    } else {
                        let activate = was == TabWas::Shown;
                        let (_, uid) = self.insert_closed_entry(entry, false, activate, false);
                        if self.animate_sidebar_tabs() {
                            crate::tabs::strip_motion::mark_coming(self, &uid, tx);
                        }
                        saved = true;
                        uid
                    };
                    if was == TabWas::Shown {
                        select_uid = Some(uid);
                    }
                }
                DeletedTab::Page { server, id } => {
                    reopen_page = Some((server, id));
                }
            }
        }
        if saved {
            App::save_tabs(self);
        }
        if let Some(uid) = select_uid {
            self.select_tab(&uid, tx);
        } else if let Some((server, id)) = reopen_page {
            crate::servers::runtime::switch(self, &server);
            self.open(&id, tx);
        }
    }

    /// Bulk-deletes `targets` (sidebar selection and sections multi-select) through the shared
    /// optimistic tab-close and undoable delete pipeline.
    pub(crate) fn delete_sessions_bulk(&mut self, targets: Vec<(ServerKey, String)>, tx: &mut Tx) {
        let mut deduped: Vec<(ServerKey, String)> = Vec::new();
        for target in targets {
            if !deduped.contains(&target) {
                deduped.push(target);
            }
        }
        if deduped.is_empty() {
            return;
        }
        App::record_inbox_shown(self);
        let active_target = match &*self.route {
            Route::Session { id, server } => Some((server.clone(), crate::session_state::tab_root_of(self, server, id).into_owned())),
            _ => None,
        };
        // Process non-active targets before the currently shown session so closing background
        // tabs never triggers transient navigation into another tab being deleted in this batch.
        deduped.sort_by_key(|(srv, sid)| active_target.as_ref().is_some_and(|(asrv, aid)| asrv == srv && aid == sid));
        let mut gone = Vec::new();
        for (server, id) in deduped {
            let hidden_tree = crate::servers::runtime::with_server(self, &server, |s| {
                let mut tree = vec![id.clone()];
                let mut at = 0;
                while at < tree.len() {
                    let parent = tree[at].clone();
                    tree.extend(
                        s.sessions
                            .iter()
                            .filter(|x| x.parent.as_deref() == Some(parent.as_str()))
                            .map(|x| x.id.to_string()),
                    );
                    at += 1;
                }
                let hidden: Vec<SessionInfo> = tree.iter().filter_map(|g| SessionMenuHost::session(s, g).cloned()).collect();
                s.sessions.retain(|x| !tree.iter().any(|tid| tid.as_str() == x.id.as_str()));
                if let Some(arch) = s.sidebar_inbox.archives.get_mut(&server) {
                    arch.list.retain(|a| !tree.iter().any(|tid| tid.as_str() == a.id.as_str()));
                }
                s.hide_home_project_sessions(&server, &tree);
                s.session_search.invalidate();
                (tree, hidden)
            });
            let (tree, hidden) = hidden_tree.unwrap_or_else(|| (vec![id.clone()], Vec::new()));
            let tabs = self.hide_deleted_session_tabs(&server, &tree, tx);
            gone.push(DeletedEntry { server, session: id, hidden, tabs });
        }
        if gone.is_empty() {
            return;
        }
        let n = gone.len();
        let label = if n == 1 {
            opencode_i18n::t!("rune.undo.sessionDeleted").to_owned()
        } else {
            opencode_i18n::t!("rune.undo.sessionsDeleted", count = n)
        };
        crate::undo::offer(self, &label, crate::undo::Undoable::DeletedMany(gone));
    }
}
