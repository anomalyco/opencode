//! Optimistic tab teardown, stash/restore, bulk delete, and permanent cleanup for session deletion.

use std::borrow::Cow;

use opencode_kernel::Slot;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::{SessionMenuHost, send_delete, send_deletes, undelete};
use crate::archive_trail::TabWas;
use crate::pickers::PickerHost as _;
use crate::tabs::{ClosedGroup, ClosedTab, Tab, TabKind};
use crate::{App, Route};

/// State hidden on delete confirm so Undo or server failure restores it cleanly without
/// mutating "Recently closed" (`gestures.closed`) or `tab_closed_ms` during the undo window.
#[derive(Clone, Debug)]
pub(crate) enum DeletedTab {
    /// An open session tab detached directly from `App::tabs`, with the UIDs of tabs (and
    /// group/section peers) that sat to its right before any removal in the delete batch so Undo
    /// and out-of-order async rejections both re-insert it in its exact original slot.
    Tab {
        entry: ClosedTab,
        was: TabWas,
        after_uids: Vec<String>,
        group_after_uids: Vec<String>,
    },
    /// An active session shown under the tabless Inbox layout.
    Page { server: ServerKey, id: String },
    /// An entry already in `gestures.closed`, detached during the undo window so `⇧⌘T` and
    /// "Recently closed" cannot reopen a pending-delete session.
    ClosedOnly { entry: ClosedTab },
}

impl DeletedTab {
    fn matches(&self, server: &ServerKey, gone: &[String]) -> bool {
        match self {
            Self::Tab { entry, .. } | Self::ClosedOnly { entry } => {
                !entry.tab.is_draft() && entry.tab.server == *server && gone.iter().any(|g| g == &entry.tab.id)
            }
            Self::Page { server: srv, id } => srv == server && gone.iter().any(|g| g == id),
        }
    }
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

/// Pre-batch tab strip and group/section membership snapshot captured before any tab in a delete
/// batch is removed so every detached tab records its true original index, group membership, and
/// right-hand neighbor UIDs for arrival-order-independent restoration.
struct BatchSnapshot {
    uids: Vec<String>,
    groups: Vec<(String, ClosedGroup, Vec<String>)>,
}

impl BatchSnapshot {
    fn capture(s: &App) -> Self {
        let uids: Vec<String> = s.tabs.iter().map(Tab::uid).collect();
        let mut groups = Vec::new();
        for (pos, tab) in s.tabs.iter().enumerate() {
            let Some(group) = s.closed_tab_group(tab) else { continue };
            let uid = tab.uid();
            let group_after = match &group {
                ClosedGroup::Section { id, member_index, .. } => crate::tabs::sections::state(s)
                    .doc
                    .get(id)
                    .map(|sec| sec.members.get(*member_index + 1..).unwrap_or(&[]).to_vec())
                    .unwrap_or_else(|| uids[pos + 1..].to_vec()),
                ClosedGroup::ManualGroup { id, .. } => {
                    let doc = &s.kernel.slots.untracked(&crate::tabs::groups::TAB_GROUPS).doc;
                    s.tabs[pos + 1..]
                        .iter()
                        .filter(|t| {
                            doc.manual_assignments
                                .get(&crate::tabs::groups::tab_key(t))
                                .map(String::as_str)
                                == Some(id.as_str())
                        })
                        .map(Tab::uid)
                        .collect()
                }
            };
            groups.push((uid, group, group_after));
        }
        Self { uids, groups }
    }
}

/// Computes the insertion index for a detached tab: right before the earliest tab in `after_uids`
/// currently present in `tabs`, falling back to `orig_index.min(tabs.len())`.
fn anchored_insert_index(tabs: &[Tab], after_uids: &[String], orig_index: usize) -> usize {
    for after in after_uids {
        if let Some(pos) = tabs.iter().position(|t| t.uid() == *after) {
            return pos;
        }
    }
    orig_index.min(tabs.len())
}

/// Computes the member insertion index within a group/section's live `members` UID list: right
/// before the earliest UID in `after_uids` currently present, falling back to
/// `orig_member_index.min(members.len())`.
fn anchored_uid_index(members: &[String], after_uids: &[String], orig_member_index: usize) -> usize {
    for after in after_uids {
        if let Some(pos) = members.iter().position(|m| m == after) {
            return pos;
        }
    }
    orig_member_index.min(members.len())
}

/// Returns `s.tabs` merged with any open session tabs detached for unsent (undo-window) deletes,
/// in their original order, so an unrelated `save_tabs()` during the 8 s undo window preserves
/// surviving tabs across crashes/restarts. Already-committed `in_flight` deletes are excluded so
/// clean close/quit (which commits pending undos before flushing tabs) never writes deleted tabs
/// back to disk.
pub(crate) fn tabs_with_pending_deletes<'a>(s: &'a App) -> Cow<'a, [Tab]> {
    let mut pending: Vec<(&'a ClosedTab, &'a [String])> = Vec::new();
    crate::undo::visit_pending_deleted_tabs(s, |item| {
        if let DeletedTab::Tab { entry, after_uids, .. } = item {
            pending.push((entry, after_uids.as_slice()));
        }
    });
    let slot = s.kernel.slots.untracked(&DELETED_TABS);
    for item in &slot.staged {
        if let DeletedTab::Tab { entry, after_uids, .. } = item {
            pending.push((entry, after_uids.as_slice()));
        }
    }
    let current = rune::Tracked::untracked(&s.tabs);
    if pending.is_empty() {
        return Cow::Borrowed(current.as_slice());
    }
    let mut merged = current.to_vec();
    for (entry, after_uids) in pending.into_iter().rev() {
        let already = merged
            .iter()
            .any(|t| t.kind == TabKind::Session && t.is(&entry.tab.server, &entry.tab.id));
        if !already {
            let at = anchored_insert_index(&merged, after_uids, entry.index);
            merged.insert(at, entry.tab.clone());
        }
    }
    Cow::Owned(merged)
}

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

    pub(super) fn on_sessions_unhidden_impl(
        &mut self,
        server: &ServerKey,
        session: &str,
        restored: &[SessionInfo],
        restore_focus: bool,
        tx: &mut Tx,
    ) {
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
        self.restore_deleted_session_tabs(tabs, restore_focus, tx);
    }

    pub(super) fn on_sessions_removed_impl(&mut self, server: &ServerKey, gone: &[String], tx: &mut Tx) {
        if let Some(arch) = self.sidebar_inbox.archives.get_mut(server) {
            arch.list.retain(|a| !gone.iter().any(|g| g.as_str() == a.id.as_str()));
        }
        self.hide_home_project_sessions(server, gone);
        self.invalidate_home_project_sessions(server);
        self.session_search.invalidate();
        for sid in gone {
            self.close_browser_tabs_for_session(server, sid);
        }
        if !self.prune_deleted_session_tabs(server, gone, tx) {
            App::save_tabs(self);
        }
    }

    /// Permanently removes open tabs, closed-tab entries, pending deletes, and persisted references
    /// for `(server, gone)` without pushing into `gestures.closed` or bumping `tab_closed_ms`.
    /// Returns `true` when any open tab, closed tab, pending delete, or active route changed.
    pub(crate) fn prune_deleted_session_tabs(&mut self, server: &ServerKey, gone: &[String], tx: &mut Tx) -> bool {
        if gone.is_empty() {
            return false;
        }
        let is_gone = |id: &str| gone.iter().any(|g| g == id);
        let mut pending_changed = false;
        let has_pending_slot = {
            let slot = self.kernel.slots.untracked(&DELETED_TABS);
            slot.staged.iter().any(|item| item.matches(server, gone))
                || slot.in_flight.iter().any(|(srv, sid, tabs)| {
                    (*srv == *server && is_gone(sid)) || tabs.iter().any(|item| item.matches(server, gone))
                })
        };
        if has_pending_slot {
            let slot = self.kernel.slots.get_mut(&DELETED_TABS);
            let before_staged = slot.staged.len();
            slot.staged.retain(|item| !item.matches(server, gone));
            pending_changed |= slot.staged.len() != before_staged;
            let before_in_flight = slot.in_flight.len();
            slot.in_flight.retain_mut(|(srv, sid, tabs)| {
                if *srv == *server && is_gone(sid) {
                    return false;
                }
                let before = tabs.len();
                tabs.retain(|item| !item.matches(server, gone));
                pending_changed |= tabs.len() != before;
                !tabs.is_empty()
            });
            pending_changed |= slot.in_flight.len() != before_in_flight;
        }
        pending_changed |= crate::undo::prune_pending_deleted(self, server, gone, |item| item.matches(server, gone));
        if self
            .kernel
            .slots
            .try_untracked(&super::MENUS)
            .is_some_and(|m| m.has_sent_delete(server, gone))
        {
            self.kernel.slots.get_mut(&super::MENUS).prune_sent_deletes(server, gone);
            pending_changed = true;
        }

        let is_inbox = self.tab_layout() == crate::layout_state::TabLayout::Inbox;
        let shown_uid = self.current_tab().and_then(|uid| {
            self.tab(&uid)
                .filter(|t| !t.is_draft() && t.server == *server && is_gone(&t.id))
                .map(|_| uid)
        });
        let open_gone = is_inbox
            && matches!(
                &*self.route,
                Route::Session { id: open, server: on }
                    if on == server && (is_gone(open) || {
                        let root = crate::session_state::tab_root_of(self, server, open);
                        is_gone(root.as_ref())
                    })
            );
        let is_removed_tab = |t: &Tab| !t.is_draft() && t.server == *server && is_gone(&t.id);
        let next_tab = if !is_inbox && let Some(active_uid) = shown_uid.as_deref() {
            let mut before_shown = 0usize;
            let mut seen_shown = false;
            let mut surviving_vis: Vec<String> = Vec::new();
            for t in self.tabs.iter() {
                if t.uid_eq(active_uid) {
                    seen_shown = true;
                }
                if !self.tab_visible(t) || is_removed_tab(t) {
                    continue;
                }
                if !seen_shown {
                    before_shown += 1;
                }
                surviving_vis.push(t.uid());
            }
            (!surviving_vis.is_empty()).then(|| {
                let idx = before_shown.min(surviving_vis.len() - 1);
                surviving_vis.swap_remove(idx)
            })
        } else {
            None
        };
        let inbox_next = open_gone.then(|| self.pick_inbox_successor(server, gone)).flatten();

        self.clear_deleted_tab_refs(server, gone, tx);
        let removed_indices: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| is_removed_tab(t))
            .map(|(i, _)| i)
            .collect();
        let mut closed_sessions = Vec::with_capacity(removed_indices.len());
        if !removed_indices.is_empty() {
            crate::tabs::groups::remember_auto(self);
            for i in removed_indices.into_iter().rev() {
                let uid = self.tabs[i].uid();
                crate::tabs::strip_motion::cancel_user_close(self, &uid);
                let tab = self.tabs.remove(i);
                self.notify_tab_closed_groups(&tab);
                closed_sessions.push(tab.into_server_id());
            }
        }
        for sid in gone {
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
        crate::tabs::snooze::forget(self, server, gone);
        crate::servers::runtime::with_server(self, server, |s| {
            s.forget_history(|_, x| gone.iter().any(|g| g == x));
        });
        if self.persists()
            && !self.window.is_settings()
            && crate::storage::is_ready()
            && self.kernel.slots.try_untracked(&crate::restore::RESTORE).is_some_and(|r| !r.hydrated())
        {
            let _ = self.hydrate_restore();
        }
        let closed_changed = rune::Tracked::untracked(&self.gestures.closed)
            .entries()
            .any(|e| !e.tab.is_draft() && e.tab.server == *server && is_gone(&e.tab.id));
        if closed_changed {
            self.gestures.closed.remove_on(server, is_gone);
        }
        let navigated = if is_inbox && open_gone {
            tx.instant();
            if let Some(next) = inbox_next {
                self.open_inbox_session(&next, tx);
            } else {
                self.go_home(tx);
            }
            true
        } else if !is_inbox && shown_uid.is_some() {
            tx.instant();
            match next_tab {
                Some(next) => self.select_tab(&next, tx),
                None => {
                    self.close_picker(false);
                    self.go_home(tx);
                    tx.blur();
                }
            }
            true
        } else {
            false
        };
        let tabs_changed = !closed_sessions.is_empty();
        for (srv, sid) in closed_sessions {
            crate::shell::memory_reclaim::on_tab_closed(self, &srv, &sid, navigated, tx);
            let still_open = self.tabs.iter().any(|t| !t.is_draft() && t.server == srv && t.id == sid)
                || matches!(&*self.route, Route::Session { server: rsrv, id: rid } if *rsrv == srv && rid == &sid);
            if !still_open {
                crate::servers::runtime::with_server(self, &srv, |s| {
                    s.leave_session_queue_edit_local(&sid);
                });
                self.hibernate_browser_tabs_for_session(&srv, &sid);
                let any_server_open = self.tabs.iter().any(|t| !t.is_draft() && t.id == sid)
                    || matches!(&*self.route, Route::Session { id: rid, .. } if rid == &sid);
                if !any_server_open && self.kernel.slots.try_untracked(&crate::panels::SIDE).is_some_and(|side| {
                    side.sessions.contains_key(&sid)
                        || side.closed_order.iter().any(|id| id == &sid)
                        || side.shared_mounted.contains(&sid)
                        || side.adding.iter().any(|n| n.session_id == sid)
                }) {
                    let side = self.kernel.slots.get_mut(&crate::panels::SIDE);
                    side.sessions.remove(&sid);
                    side.closed_order.retain(|id| id != &sid);
                    side.shared_mounted.remove(&sid);
                    side.adding.retain(|n| n.session_id != sid);
                }
            }
        }
        if tabs_changed {
            tx.request_cold_trim();
        }
        if tabs_changed || closed_changed || pending_changed {
            App::save_tabs(self);
        }
        tabs_changed || navigated || closed_changed || pending_changed
    }

    pub(crate) fn send_delete(&mut self, server: ServerKey, session: String, hidden: Vec<SessionInfo>, tabs: Vec<DeletedTab>, tx: &mut Tx) {
        let had_tabs = !tabs.is_empty();
        if had_tabs {
            let in_flight = &mut self.kernel.slots.get_mut(&DELETED_TABS).in_flight;
            in_flight.retain(|(srv, sid, _)| !(*srv == server && *sid == session));
            in_flight.push((server.clone(), session.clone(), tabs));
            App::save_tabs(self);
        }
        send_delete(self, server, session, hidden, tx);
    }

    pub(crate) fn send_deletes_bulk(&mut self, all: Vec<DeletedEntry>, tx: &mut Tx) {
        let mut batch = Vec::with_capacity(all.len());
        let mut had_tabs = false;
        {
            let in_flight = &mut self.kernel.slots.get_mut(&DELETED_TABS).in_flight;
            for entry in all {
                if !entry.tabs.is_empty() {
                    had_tabs = true;
                    in_flight.retain(|(srv, sid, _)| !(*srv == entry.server && *sid == entry.session));
                    in_flight.push((entry.server.clone(), entry.session.clone(), entry.tabs));
                }
                batch.push((entry.server, entry.session, entry.hidden));
            }
        }
        if had_tabs {
            App::save_tabs(self);
        }
        send_deletes(self, batch, tx);
    }

    pub(crate) fn undelete(&mut self, server: &ServerKey, session: &str, hidden: Vec<SessionInfo>, tabs: Vec<DeletedTab>, tx: &mut Tx) {
        undelete(self, server, session, hidden, tx);
        self.restore_deleted_session_tabs(tabs, true, tx);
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

    /// Removes open session tab `uid` directly on Frame 0 without pushing into `gestures.closed`,
    /// bumping `tab_closed_ms`, or persisting via `save_tabs`, returning its detached `ClosedTab`
    /// with its pre-batch index and right-hand tab/group neighbor UIDs.
    fn detach_open_session_tab(
        &mut self,
        uid: &str,
        snapshot: &BatchSnapshot,
        tx: &mut Tx,
    ) -> Option<(ClosedTab, Vec<String>, Vec<String>)> {
        let i = self.tab_at(uid)?;
        crate::tabs::groups::remember_auto(self);
        crate::tabs::strip_motion::cancel_user_close(self, uid);
        let shown = self.current_tab().as_deref() == Some(uid);
        if !shown && self.animate_sidebar_tabs() {
            tx.animated();
        } else {
            tx.instant();
        }
        let next = if shown { self.next_tab_after_closing(uid) } else { None };
        let (orig_index, after_uids) = match snapshot.uids.iter().position(|u| u == uid) {
            Some(pos) => (pos, snapshot.uids[pos + 1..].to_vec()),
            None => (i, self.tabs[i + 1..].iter().map(Tab::uid).collect()),
        };
        let (group, group_after_uids) = match snapshot.groups.iter().find(|(u, _, _)| u == uid) {
            Some((_, g, after)) => (Some(g.clone()), after.clone()),
            None => (self.closed_tab_group(&self.tabs[i]), after_uids.clone()),
        };
        let tab = self.tabs.remove(i);
        self.notify_tab_closed_groups(&tab);
        let (server, id) = (tab.server.clone(), tab.id.clone());
        let prompted = crate::servers::runtime::with_server(self, &server, |s| {
            s.transcripts.get(&id).map_or(true, |t| t.has_user_message())
        })
        .unwrap_or(false);
        let entry = ClosedTab { tab, index: orig_index, prompted, group };
        if shown {
            match next {
                Some(next) => self.select_tab(&next, tx),
                None => {
                    self.close_picker(false);
                    self.go_home(tx);
                    tx.blur();
                }
            }
        }
        crate::shell::memory_reclaim::on_tab_closed(self, &server, &id, shown, tx);
        let still_open = self.tabs.iter().any(|t| !t.is_draft() && t.server == server && t.id == id)
            || matches!(&*self.route, Route::Session { server: rsrv, id: rid } if *rsrv == server && rid == &id);
        if !still_open {
            crate::servers::runtime::with_server(self, &server, |s| {
                s.leave_session_queue_edit_local(&id);
            });
            self.hibernate_browser_tabs_for_session(&server, &id);
        }
        tx.request_cold_trim();
        Some((entry, after_uids, group_after_uids))
    }

    /// Detaches open session tabs and already-closed `Closed` entries matching `(server, ids)` on
    /// Frame 0 without pushing into `gestures.closed`, bumping `tab_closed_ms`, or calling
    /// `save_tabs` before the delete commits, returning them for Undo or server failure restore.
    pub(crate) fn hide_deleted_session_tabs(&mut self, server: &ServerKey, ids: &[String], tx: &mut Tx) -> Vec<DeletedTab> {
        let snapshot = BatchSnapshot::capture(self);
        self.hide_deleted_session_tabs_with(server, ids, &snapshot, tx)
    }

    fn hide_deleted_session_tabs_with(
        &mut self,
        server: &ServerKey,
        ids: &[String],
        snapshot: &BatchSnapshot,
        tx: &mut Tx,
    ) -> Vec<DeletedTab> {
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
        let mut open_ids: Vec<String> = Vec::with_capacity(matching.len());
        for (uid, sid, was) in matching {
            open_ids.push(sid.clone());
            if let Some((entry, after_uids, group_after_uids)) = self.detach_open_session_tab(&uid, snapshot, tx) {
                detached.push(DeletedTab::Tab { entry, was, after_uids, group_after_uids });
            }
            // Drop any stale closed duplicate for the same session so `⇧⌘T` cannot reopen it.
            self.gestures.closed.remove_on(server, |cid| cid == sid.as_str());
        }
        // Also detach already-closed entries so pending-delete sessions cannot reopen via `⇧⌘T`
        // during the 8 s undo window, and come back to "Recently closed" on Undo/failure.
        for sid in ids {
            if !open_ids.iter().any(|o| o == sid)
                && let Some(entry) = self.gestures.closed.take_on(&self.tabs, server, sid)
            {
                detached.push(DeletedTab::ClosedOnly { entry });
            }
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

    fn restore_deleted_session_tabs(&mut self, tabs: Vec<DeletedTab>, restore_focus: bool, tx: &mut Tx) {
        if tabs.is_empty() {
            return;
        }
        let mut saved = false;
        let mut reopen_page: Option<(ServerKey, String)> = None;
        let mut select_uid: Option<String> = None;
        for item in tabs.into_iter().rev() {
            match item {
                DeletedTab::Tab { mut entry, was, after_uids, group_after_uids } => {
                    let already = self
                        .tabs
                        .iter()
                        .any(|t| t.kind == TabKind::Session && t.is(&entry.tab.server, &entry.tab.id));
                    let uid = if already {
                        entry.tab.uid()
                    } else {
                        let activate = restore_focus && was == TabWas::Shown;
                        entry.index = anchored_insert_index(&self.tabs, &after_uids, entry.index);
                        if let Some(group) = &mut entry.group {
                            match group {
                                ClosedGroup::Section { id, member_index, .. } => {
                                    if let Some(sec) = crate::tabs::sections::state(self).doc.get(id) {
                                        *member_index = anchored_uid_index(&sec.members, &group_after_uids, *member_index);
                                    }
                                }
                                ClosedGroup::ManualGroup { id, member_index, .. } => {
                                    let live_members: Vec<String> = {
                                        let doc = &self.kernel.slots.untracked(&crate::tabs::groups::TAB_GROUPS).doc;
                                        self.tabs
                                            .iter()
                                            .filter(|t| {
                                                doc.manual_assignments
                                                    .get(&crate::tabs::groups::tab_key(t))
                                                    .map(String::as_str)
                                                    == Some(id.as_str())
                                            })
                                            .map(Tab::uid)
                                            .collect()
                                    };
                                    *member_index = anchored_uid_index(&live_members, &group_after_uids, *member_index);
                                }
                            }
                        }
                        let (_, uid) = self.insert_closed_entry(entry, false, activate, false);
                        if self.animate_sidebar_tabs() {
                            crate::tabs::strip_motion::mark_coming(self, &uid, tx);
                        }
                        saved = true;
                        uid
                    };
                    if restore_focus && was == TabWas::Shown {
                        select_uid = Some(uid);
                    }
                }
                DeletedTab::ClosedOnly { entry } => {
                    let already_open = self
                        .tabs
                        .iter()
                        .any(|t| t.kind == TabKind::Session && t.is(&entry.tab.server, &entry.tab.id));
                    if !already_open {
                        self.gestures.closed.push(entry);
                        saved = true;
                    }
                }
                DeletedTab::Page { server, id } => {
                    if restore_focus {
                        reopen_page = Some((server, id));
                    }
                }
            }
        }
        if saved {
            App::save_tabs(self);
        }
        if restore_focus {
            if let Some(uid) = select_uid {
                self.select_tab(&uid, tx);
            } else if let Some((server, id)) = reopen_page {
                crate::servers::runtime::switch(self, &server);
                self.open(&id, tx);
            }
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
        // Snapshot the full pre-batch tab strip and group/section order once before any removal
        // so every detached tab captures its true original index, group membership, and right-hand
        // neighbor UIDs for arrival-order-independent restoration on Undo or async failures.
        let snapshot = BatchSnapshot::capture(self);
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
            let tabs = self.hide_deleted_session_tabs_with(&server, &tree, &snapshot, tx);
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
