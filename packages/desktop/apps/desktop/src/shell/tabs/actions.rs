use rune::Tx;
use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::pickers::PickerHost as _;
use crate::tabs::{self, ClosedGroup, ClosedTab, Tab, TabKind};
use crate::{App, Route, TabStatus};

/// Active session/tab list layout presented by the sidebar or titlebar (`App::nav_surface`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavSurface {
    /// A narrow window's plain tabs.
    Narrow,
    /// Sidebar: the sessions list.
    Sessions,
    /// Tabs: pins and open tabs, at the side or the top.
    Tabs,
}

impl App {
    /// Syncs cached title and directory on active-server session tabs without bumping
    /// `Tracked::version(&self.tabs)` when nothing changed. Returns `true` if any tab changed.
    fn sync_tab_titles(&mut self) -> bool {
        let here = crate::servers::runtime::active(self);
        let sessions = rune::Tracked::untracked(&self.sessions);
        let tabs = rune::Tracked::untracked(&self.tabs);
        if sessions.is_empty() || !tabs.iter().any(|t| t.kind == TabKind::Session && t.server == *here) { return false; }
        // Forward insert keeps the last match, matching `sessions.iter().rev().find(...)`.
        let mut by_id = FxHashMap::with_capacity_and_hasher(sessions.len(), Default::default());
        for s in sessions { by_id.insert(s.id.as_str(), s); }
        let stale = tabs.iter().filter(|t| t.kind == TabKind::Session && t.server == *here).any(|t| {
            by_id.get(t.id.as_str()).is_some_and(|&s| &*s.title != t.title.as_str() || s.directory.as_str() != t.directory.as_str() || s.is_archived() != t.archived)
        });
        if !stale { return false; }
        let here = here.clone();
        for t in self.tabs.iter_mut().filter(|t| t.kind == TabKind::Session && t.server == here) {
            if let Some(&s) = by_id.get(t.id.as_str()) {
                let (title, dir): (&str, &str) = (&s.title, s.directory.as_str());
                if t.title.as_str() != title { title.clone_into(&mut t.title); }
                if t.directory.as_str() != dir { dir.clone_into(&mut t.directory); }
                t.archived = s.is_archived();
            }
        }
        true
    }

    pub(crate) fn save_tabs(&mut self) {
        // Keep titles fresh for sessions outside the loaded list next launch.
        self.sync_tab_titles();
        self.persist_tabs();
    }

    fn persist_tabs(&self) {
        if self.persists() {
            // The mixed list and what `tabs.info` keeps of each, as Desktop's window file has them.
            let (mut list, info): (Vec<_>, serde_json::Map<String, Value>) = crate::session_menu::tabs_with_pending_deletes(self)
                .iter()
                .map(Tab::to_doc)
                .fold((Vec::new(), serde_json::Map::new()), |(mut list, mut info), (tab, i)| {
                    if !i.is_empty() {
                        info.insert(tab.key().encode(), i.to_json());
                    }
                    list.push(tab.to_json());
                    (list, info)
                });
            list.extend(self.kernel.slots.untracked(&crate::restore::RESTORE).unread_tabs.iter().cloned());
            crate::windows::store::save_owned(&self.window, "tabs", Value::Array(list));
            crate::windows::store::save_owned(&self.window, "tabs.info", Value::Object(info));
        }
    }

    /// The server listed its sessions or one session's info: a tab whose saved title or folder that
    /// changed is saved again, so a launch that can't reach the server still names its tabs (it was
    /// saved only when the tabs themselves changed).
    pub(crate) fn note_tab_titles(&mut self) {
        if self.sync_tab_titles() {
            self.persist_tabs();
        }
    }

    /// Returns the root session ID for active-server session tab `t` when it should be collapsed
    /// or promoted, or `None` when it is already a root (including cyclic lineages, where
    /// [`Self::root_of`] returns `t.id` unchanged) or targets a known-missing root with no tab.
    fn child_tab_root<'a>(&'a self, here: &opencode_kit::servers::ServerKey, all_tabs: &[Tab], t: &'a Tab) -> Option<&'a str> {
        if t.kind != TabKind::Session || t.server != *here {
            return None;
        }
        let root = self.root_of(&t.id);
        if root == t.id.as_str() {
            return None;
        }
        let has_root = all_tabs.iter().any(|o| o.kind == TabKind::Session && o.server == *here && o.id == root);
        if !has_root && crate::session_state::is_missing(self, root) {
            return None;
        }
        Some(root)
    }

    /// Collapses or promotes any active-server session tab whose session resolves to a distinct
    /// root (`root_of(&t.id) != t.id`), including while an intermediate ancestor is still loading
    /// so `current_tab()` and `close_tab()` stay aligned.
    pub(crate) fn reconcile_child_tabs(&mut self, mut tx: Option<&mut Tx>) -> bool {
        if self.session_list_surface() { return false; }
        let here = self.checkout.active_untracked();
        let all_tabs = rune::Tracked::untracked(&self.tabs);
        if !all_tabs.iter().any(|t| self.child_tab_root(here, all_tabs, t).is_some()) {
            return false;
        }
        let here = here.clone();
        let plan: Vec<(usize, String, String)> = all_tabs
            .iter()
            .enumerate()
            .filter_map(|(i, t)| self.child_tab_root(&here, all_tabs, t).map(|root| (i, t.uid(), root.to_owned())))
            .collect();
        let mut remove_indices: Vec<usize> = Vec::new();
        let mut remaps: Vec<(String, String)> = Vec::with_capacity(plan.len());
        for (i, old_uid, root) in plan {
            let root_exists = rune::Tracked::untracked(&self.tabs).iter().enumerate().any(|(j, o)| {
                j != i
                    && !remove_indices.contains(&j)
                    && o.kind == TabKind::Session
                    && o.server == here
                    && o.id == root
            });
            let root_uid = if root_exists {
                remove_indices.push(i);
                tabs::session_uid(&here, &root)
            } else {
                let (title, directory) = self
                    .session_untracked(&root)
                    .map(|s| (s.title.to_string(), s.directory.clone()))
                    .unwrap_or_default();
                let tab = Tab::session_on(root, here.clone(), title, directory);
                let uid = tab.uid();
                self.tabs[i] = tab;
                uid
            };
            remaps.push((old_uid, root_uid));
        }
        for i in remove_indices.into_iter().rev() {
            self.tabs.remove(i);
        }
        for (old_uid, root_uid) in remaps {
            if rune::Tracked::untracked(&self.gestures.home_return_tab).as_deref() == Some(old_uid.as_str()) {
                *self.gestures.home_return_tab = Some(root_uid);
            }
            tabs::strip_motion::cancel_user_close(self, &old_uid);
        }
        let routed_child = match rune::Tracked::untracked(&self.route) {
            Route::Session { server, id } if *server == here => self.root_of(id) != id.as_str(),
            _ => false,
        };
        if routed_child {
            if rune::Tracked::untracked(&self.composer).focused {
                self.composer.focused = false;
            }
            if let Some(tx) = tx.as_deref_mut()
                && tx.focused() == Some("prompt")
            {
                tx.blur();
            }
        }
        self.save_tabs();
        true
    }

    /// Whether `tab` belongs to an active, visible (non-hidden, non-disabled) server
    /// (`tabs.visible`, `opencode#67520`).
    pub(crate) fn tab_visible(&self, tab: &Tab) -> bool {
        !(tab.server.is_sidecar() && crate::servers::local_server_disabled())
            && !crate::servers::registry::is_hidden(self, &tab.server)
            && (tab.is_draft() || !crate::plugin_host::services::session::owners::is_hidden(self, &tab.id))
    }

    /// Updates server visibility and immediately leaves any session/draft/preview on a hidden
    /// server (`packages/app/src/shell/tabs/tabs.tsx:373-398`, `opencode#67520`).
    pub(crate) fn set_server_hidden_tx(&mut self, key: &opencode_kit::servers::ServerKey, hidden: bool, tx: &mut Tx) {
        if hidden && !crate::servers::registry::can_hide(self, key) {
            return;
        }
        crate::projects::home::set_hidden(key, hidden);
        if hidden {
            self.leave_hidden_server(tx);
        }
    }

    /// Leaves any preview, session route, or draft route belonging to a hidden or disabled server.
    pub(crate) fn leave_hidden_server(&mut self, tx: &mut Tx) {
        let excluded = |s: &App, key: &opencode_kit::servers::ServerKey| {
            (key.is_sidecar() && crate::servers::local_server_disabled())
                || crate::servers::registry::is_hidden(s, key)
        };
        if self.previewed_tab().and_then(|uid| self.tab(uid)).is_some_and(|t| !self.tab_visible(t)) {
            self.clear_preview(tx);
        }
        let hidden_route = match &*self.route {
            Route::Session { server, .. } => excluded(self, server),
            Route::Draft(id) => self.tabs.iter().any(|t| t.is_draft() && t.id == *id && !self.tab_visible(t)),
            Route::Home | Route::Automations => false,
        };
        if hidden_route {
            let next = self
                .gestures
                .home_return_tab
                .as_deref()
                .and_then(|uid| self.tabs.iter().find(|t| t.uid() == uid && self.tab_visible(t)).map(Tab::uid))
                .or_else(|| self.tabs.iter().rev().find(|t| self.tab_visible(t)).map(Tab::uid));
            match next {
                Some(uid) => self.select_tab(&uid, tx),
                None => self.go_home(tx),
            }
        }
        let active = crate::servers::runtime::active(self).clone();
        if excluded(self, &active)
            && let Some(first) = crate::servers::registry::visible(self).first()
        {
            crate::servers::runtime::switch(self, &first.key());
        }
    }

    /// A dropped tab: it takes its new place, and ⌘1–9 follow the new order.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.save_tabs();
    }

    /// Reorders `visible_indices` from `from` to `to` while keeping unlisted (e.g. hidden-server)
    /// tabs at their original slots (`packages/app/src/shell/tabs/tabs.tsx:583-599`, `opencode#67520`).
    pub fn reorder_visible_tabs(&mut self, visible_indices: &[usize], from: usize, to: usize) {
        if from >= visible_indices.len() || to >= visible_indices.len() || from == to {
            return;
        }
        if visible_indices.len() == self.tabs.len() {
            self.move_tab(visible_indices[from], visible_indices[to]);
            return;
        }
        let mut slots = visible_indices.to_vec();
        slots.sort_unstable();
        let mut ordered: Vec<Tab> = visible_indices.iter().filter_map(|&i| self.tabs.get(i).cloned()).collect();
        if ordered.len() != visible_indices.len() {
            return;
        }
        let moved = ordered.remove(from);
        ordered.insert(to, moved);
        for (slot, tab) in slots.into_iter().zip(ordered) {
            if let Some(dest) = self.tabs.get_mut(slot) {
                *dest = tab;
            }
        }
        self.save_tabs();
    }

    fn parent_here<'a>(&'a self, cur: &str) -> Option<&'a str> {
        match self.session_untracked(cur) {
            Some(info) => info.parent.as_deref(),
            None => crate::session_state::known_parent_here(self, cur),
        }
        .filter(|p| !p.is_empty() && *p != cur)
    }

    /// The root of a session's family (matching `session_state::ancestors_here` without its
    /// 32-hop cap), or `id` unchanged when its parent chain enters a cycle.
    pub fn root_of<'a>(&'a self, id: &'a str) -> &'a str {
        let (mut slow, mut fast) = (id, id);
        while let Some(mid) = self.parent_here(fast) {
            let Some(next_fast) = self.parent_here(mid) else { return mid };
            let Some(next_slow) = self.parent_here(slow) else { return slow };
            slow = next_slow;
            fast = next_fast;
            if slow == fast { return id; }
        }
        fast
    }

    /// A tab's mark, from its family's marks: busy while a turn runs (unless it's waiting on you),
    /// then attention before unread, neither on the open tab, then background work left running.
    pub fn tab_status(&self, id: &str) -> Option<TabStatus> {
        match self.tab(id) {
            Some(t) if !t.is_draft() => self.tab_status_of(t),
            _ => self.status_here(id),
        }
    }

    /// Tab `t`'s mark: on a server the window isn't working against, as of when it last did.
    pub fn tab_status_of(&self, t: &Tab) -> Option<TabStatus> {
        if t.server != *crate::servers::runtime::active(self) {
            return self.checkout.snap(&t.server, &t.id);
        }
        self.status_here(&t.id)
    }

    /// Tab `t`'s mark using a precomputed `MarksSnapshot` for active-server tabs.
    pub(crate) fn tab_status_of_with(&self, t: &Tab, snap: &crate::session::meta::status::MarksSnapshot<'_>) -> Option<TabStatus> {
        if t.server != *crate::servers::runtime::active(self) {
            return self.checkout.snap(&t.server, &t.id);
        }
        self.status_from_marks(&t.id, snap.marks_for_root(&t.id))
    }

    /// Session `id`'s tab mark using a precomputed `MarksSnapshot` for active-server sessions.
    pub(crate) fn tab_status_with(&self, id: &str, snap: &crate::session::meta::status::MarksSnapshot<'_>) -> Option<TabStatus> {
        match self.tab(id) {
            Some(t) if !t.is_draft() => self.tab_status_of_with(t, snap),
            _ => self.status_from_marks(id, snap.marks_for_root(id)),
        }
    }

    /// Session `id`'s mark on the server the window works against.
    pub(super) fn status_here(&self, id: &str) -> Option<TabStatus> {
        self.status_from_marks(id, self.marks(id))
    }

    pub(crate) fn status_from_marks(&self, id: &str, marks: crate::session::meta::status::Marks) -> Option<TabStatus> {
        let open = matches!(&*self.route, Route::Session { server, id: open } if server == crate::servers::runtime::active(self) && open == id);
        self.status_from_marks_as(id, marks, open)
    }

    /// Session `id`'s mark as if it were open or not (`open`), whatever the route.
    pub(crate) fn status_from_marks_as(&self, id: &str, marks: crate::session::meta::status::Marks, open: bool) -> Option<TabStatus> {
        if marks.busy {
            return Some(TabStatus::Busy);
        }
        let background = marks.background.then_some(TabStatus::Background);
        if open && !crate::session_menu::unread::manual(self, crate::servers::runtime::active(self), id) {
            return background;
        }
        if marks.attention {
            return Some(TabStatus::Attention);
        }
        let Some(info) = self.session_untracked(id).filter(|_| marks.unread) else { return background };
        // As in the inbox, an unread run that failed gets the danger dot.
        Some(if info.outcome_str() == Some("failed") { TabStatus::Failed } else { TabStatus::Unread })
    }

    /// Where the tab `key` names is: its `Tab::uid`, else the draft or session with that id, the
    /// checked-out server's first (a session id alone can name tabs on two keys of one server).
    pub(crate) fn tab_at(&self, key: &str) -> Option<usize> {
        let here = crate::servers::runtime::active(self);
        self.tabs
            .iter()
            .position(|t| t.uid_eq(key))
            .or_else(|| self.tabs.iter().position(|t| t.id == key && (t.is_draft() || t.server == *here)))
            .or_else(|| self.tabs.iter().position(|t| t.id == key))
    }

    /// The tab `key` names (`tab_at`).
    pub(crate) fn tab(&self, key: &str) -> Option<&Tab> {
        self.tab_at(key).map(|i| &self.tabs[i])
    }

/// Home: every server's projects and their sessions by day.
    pub(crate) fn open_home(&mut self, tx: &mut Tx) {
        self.go_home(tx);
        *self.gestures.home_open = true;
    }

    /// Whether Home is what the window shows.
    pub(crate) fn home_shown(&self) -> bool {
        *self.route == Route::Home && *self.gestures.home_open && !self.settings_open()
    }

    /// Home's button and its key: Home, or back to the tab that opened Home if it's still here.
    pub(crate) fn toggle_home(&mut self, tx: &mut Tx) -> bool {
        if self.home_shown() {
            if let Some(uid) = self.gestures.home_return_tab.take()
                && self.tabs.iter().any(|tab| tab.uid() == uid && self.tab_visible(tab))
            {
                self.select_tab(&uid, tx);
            } else {
                // Nothing to go back to: let the landing pick the last tab or a new draft.
                crate::start_location::cancel_pending_new_session(self);
                *self.gestures.home_open = false; tx.settle();
            }
            return false;
        }
        self.open_home(tx);
        true
    }

    /// ⇧⌘B and the sidebar toggle. Top tabs have no sidebar, so it does nothing there.
    pub(crate) fn toggle_sidebar(&mut self, tx: &mut Tx) -> bool {
        if !self.shows_sidebar() {
            return false;
        }
        crate::view::sidebar::toggle_dock(self, tx);
        *self.sidebar_open = !*self.sidebar_open;
        let event = if *self.sidebar_open { crate::layout_state::PeekEvent::DockOpened } else { crate::layout_state::PeekEvent::DockClosed };
        self.peek_event(event, *self.clock);
        if self.peek_state().due().is_some() {
            tx.wake_after(std::time::Duration::from_secs_f64(crate::layout_state::PEEK_HANDOFF_TIMEOUT));
        }
        true
    }

    /// How wide the docked sidebar is: none for top tabs, or while it's closed.
    pub(crate) fn sidebar_shown_w(&self) -> f32 {
        if *self.sidebar_open && self.shows_sidebar() { crate::view::sidebar::effective_w(self) } else { 0.0 }
    }

    /// The open draft's folder, where its session will start; off a draft, the folder last picked.
    pub fn draft_dir(&self) -> &str {
        match &*self.route {
            Route::Draft(id) => self.tabs.iter().find(|t| t.id == *id).map_or(self.default_dir.as_str(), |t| t.directory.as_str()),
            _ => &self.default_dir,
        }
    }

    /// Picks the folder for the open draft (Desktop's `updateDraft`), and for drafts to come.
    pub(crate) fn update_draft_dir(&mut self, dir: String) {
        if self.can_reveal_outside() && !dir.is_empty() {
            let _ = self.pinned_local_root(&dir);
        }
        self.forget_new_worktree();
        let open = match &*self.route {
            Route::Draft(id) => self.tabs.iter_mut().find(|t| t.id == *id && t.directory != dir),
            _ => None,
        };
        if let Some(tab) = open {
            tab.directory.clone_from(&dir);
            self.save_tabs();
        }
        *self.default_dir = dir;
    }

    /// Whether the active layout lists sessions rather than open tabs, surfacing drafts in a
    /// dedicated Drafts section (the Sidebar's list).
    pub(crate) fn uses_drafts_section(&self) -> bool {
        self.settings.new_navigation.recent_list()
    }

    fn dispose_empty_draft_state(&mut self, id: String) {
        self.forget_draft_history(&id);
        crate::view::forget_editor_scroll(self, &id);
        self.kernel.slots.get_mut(&crate::restore::RESTORE).clear_draft_memory(&id);
        self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).park(id, session_view::composer::mode::Mode::Normal);
    }

    /// Drops empty draft tabs (other than `keep`) and clears their parked/history entries.
    fn prune_empty_drafts(&mut self, keep: Option<&str>) {
        let stale: Vec<String> = self.tabs.iter()
            .filter(|t| t.is_draft() && keep != Some(t.id.as_str()) && !self.draft_has_content(&t.id))
            .map(|t| t.id.clone())
            .collect();
        if stale.is_empty() { return; }
        self.tabs.retain(|t| !stale.iter().any(|id| t.is_draft() && t.id == *id));
        for id in stale { self.dispose_empty_draft_state(id); }
    }

    pub(crate) fn new_draft_tab(&mut self, tx: &mut Tx) {
        *self.opening = None;
        self.open_draft_tab();
        crate::view::sidebar::rows::start_at_top(self, tx);
    }

    /// Adds a "New session" draft tab in the last folder picked and shows it (`newDraft`).
    ///
    /// In session-list layouts (`uses_drafts_section`), where inactive empty drafts are omitted
    /// from the sidebar, reuses an already-active empty draft on the active server and prunes stale
    /// empty drafts so repeated "New session" clicks never accumulate hidden empty tabs.
    pub(crate) fn open_draft_tab(&mut self) {
        self.clear_header_launch();
        let dir = (*self.default_dir).clone();
        let here = crate::servers::runtime::active(self).clone();
        let reused = self.uses_drafts_section() && {
            let current_empty = match &*self.route {
                Route::Draft(id) if !self.draft_has_content(id) => {
                    self.tabs.iter().find(|t| t.is_draft() && t.id == *id && t.server == here).map(|t| t.id.clone())
                }
                _ => None,
            };
            self.prune_empty_drafts(current_empty.as_deref());
            if let Some(id) = current_empty.as_deref()
                && let Some(tab) = self.tabs.iter_mut().find(|t| t.is_draft() && t.id == id)
                && tab.directory != dir
            {
                tab.directory.clone_from(&dir);
                self.forget_new_worktree();
            }
            current_empty.is_some()
        };
        if !reused {
            let id = tabs::draft_id();
            self.tabs.push(Tab::draft(id.clone(), dir.clone()));
            *self.route = Route::Draft(id);
        }
        let _ = self.show_draft();
        self.apply_default_destination();
        // Official's `LocationProvider` (`workspaces/location.tsx:63-64`) resolves the draft's
        // directory on mount, bumping the project's `time.active` above untouched projects.
        if let Some(pid) = self.project_at(&dir).map(|p| p.id.clone()) {
            self.touch_project(&pid);
        }
        self.composer.focused = self.fixture_run.stage.is_none()
            && !crate::location_missing::replaces_composer(self)
            && !session_view::style::touch_controls();
        self.save_tabs();
    }

    /// Shows tab `key` (`tab_at`): a session tab opens its session, a draft tab its new-session
    /// page.
    pub fn select_tab(&mut self, key: &str, tx: &mut Tx) { self.select_tab_with_focus(key, false, tx); }

    /// Like [`Self::select_tab`] from a `tablist` tab, preserving keyboard roving focus.
    pub(crate) fn select_tab_from_tablist(&mut self, key: &str, tx: &mut Tx) { self.select_tab_with_focus(key, tx.by_keys(), tx); }

    fn select_tab_with_focus(&mut self, key: &str, keep_tablist_focus: bool, tx: &mut Tx) {
        let perf_spans = crate::shell::perf::active_span_handle(self);
        crate::shell::perf::spans::record_opt(
            perf_spans.as_ref(),
            crate::shell::perf::spans::INPUT_ACTION,
            Some("tabs.select"),
            || self.select_tab_mode_with_focus(key, crate::session::meta::open::OpenMode::Immediate, keep_tablist_focus, tx),
        );
    }

    pub(crate) fn select_tab_mode(&mut self, key: &str, mode: crate::session::meta::open::OpenMode, tx: &mut Tx) { self.select_tab_mode_with_focus(key, mode, false, tx); }

    fn select_tab_mode_with_focus(&mut self, key: &str, mode: crate::session::meta::open::OpenMode, keep_tablist_focus: bool, tx: &mut Tx) {
        #[cfg(feature = "frame-profile")]
        let _profile = crate::tab_profile::scope("select_tab");
        crate::start_location::cancel_pending_new_session(self);
        let Some(tab) = self.tab(key).cloned() else { return self.open_mode_with_focus(key, mode, keep_tablist_focus, tx) };
        crate::tabs::strip_motion::cancel_user_close(self, &tab.uid());
        let changing = self.current_tab().as_deref() != Some(tab.uid().as_str());
        // The window works against the tab's server from here on (`servers::runtime`); switching
        // servers already parks the outgoing server's `MediaStore`, so `open_mode` / draft reclaim
        // below runs once on the incoming server instead of duplicating `on_tab_switched`.
        crate::servers::runtime::switch(self, &tab.server);
        if !tab.is_draft() {
            return self.open_mode_with_focus(&tab.id, mode, keep_tablist_focus, tx);
        }
        self.close_settings();
        self.close_picker(false);
        *self.opening = None;
        *self.route = Route::Draft(tab.id.clone());
        self.pages.set_active(None);
        crate::session::meta::open::arm_draft_side_effects(self, &tab.id, mode, tx);
        let _ = self.show_draft();
        if changing { crate::shell::memory_reclaim::on_tab_switched(self, None); }
        self.focus_opened_entry(true, keep_tablist_focus, tx);
        tx.settle();
    }

    /// The draft the open page shows becomes session `id`'s tab, in its place (Desktop's
    /// `prepareSession`). The draft's id, or None when no draft is open.
    pub(crate) fn promote_draft(&mut self, id: &str, directory: &str, tx: &mut Tx) -> Option<String> {
        let Route::Draft(draft) = (*self.route).clone() else { return None };
        let idx = self.tabs.iter().position(|t| t.id == draft)?;
        let next = Tab::session(id, "", directory); let to = next.uid();
        if self.session_list_surface() { self.tabs.remove(idx); } else { self.tabs[idx] = next; }
        crate::tabs::sections::rekey(self, &draft, &to);
        crate::view::sidebar::rows::start_at_top(self, tx);
        self.promote_draft_blobs(&draft, id);
        self.forget_draft_history(&draft);
        crate::view::forget_editor_scroll(self, &draft);
        self.save_tabs();
        Some(draft)
    }

    /// A start failed: session `id`'s tab on `server` turns back into draft `draft` in its place
    /// (the promotion's rollback), or comes back at the end while its page is still showing.
    pub(crate) fn demote_session(&mut self, server: &opencode_kit::servers::ServerKey, id: &str, draft: &str, directory: &str) {
        let (session_list, from, back) = (self.session_list_surface(), tabs::session_uid(server, id), Tab::draft(draft, directory).on(server.clone()));
        match self.tabs.iter_mut().find(|t| !t.is_draft() && t.server == *server && t.id == id) {
            Some(tab) => *tab = back,
            None if session_list || matches!(&*self.route, Route::Session { server: s, id: r } if s == server && r == id) => self.tabs.push(back),
            None => { crate::tabs::sections::sessions::remove(self, &from); return; }
        }
        crate::tabs::sections::rekey(self, &from, draft);
        self.save_tabs();
    }

    fn record_closed_or_dispose_tab(&mut self, tab: Tab, index: usize, group: Option<ClosedGroup>, was_shown: bool) -> Option<(opencode_kit::servers::ServerKey, String)> {
        crate::tabs::sections::on_tab_closed(self, &tab);
        let (id, server) = (tab.id.clone(), tab.server.clone());
        match tab.kind {
            TabKind::Session => {
                // Its history goes where its server's sessions are known: the window's own fields
                // while it works against that server.
                crate::servers::runtime::with_server(self, &server, |s| s.forget_history(|s, x| s.root_of(x) == id));
                let prompted = crate::servers::runtime::with_server(self, &server, |s| s.prompted(&id)).unwrap_or(false);
                self.gestures.closed.push(ClosedTab { tab, index, prompted, group });
                *self.gestures.tab_closed_ms = Some(*self.now_ms);
                Some((server, id))
            }
            // A draft with something in it is kept, words, files and all, and can be reopened
            // (⇧⌘T, or the toast's Undo); Desktop disposes of it (`disposeTab`).
            TabKind::Draft if self.draft_has_content(&id) => {
                self.forget_draft_history(&id);
                if was_shown { self.park_shown_draft(); }
                let now = *self.now_ms;
                self.gestures.closed.push_draft(ClosedTab { tab, index, prompted: false, group }, now);
                *self.gestures.tab_closed_ms = Some(now);
                crate::undo::offer(self, opencode_i18n::t!("rune.undo.draftClosed"), crate::undo::Undoable::DraftTab { draft: id });
                None
            }
            // An empty one just goes.
            TabKind::Draft => {
                self.dispose_empty_draft_state(id);
                if was_shown { self.drop_shown_draft(); }
                None
            }
        }
    }

    fn finish_close_tabs(&mut self, shown: bool, next: Option<String>, closed_sessions: impl IntoIterator<Item = (opencode_kit::servers::ServerKey, String)>, tx: &mut Tx) {
        if shown {
            match next {
                Some(next) => self.select_tab(&next, tx),
                None => {
                    self.close_picker(false);
                    self.open_home(tx);
                    // Desktop leaves nothing focused on Home after its last tab (`fn-key-tab.close`),
                    // where the closed page's focus would fall to New session.
                    tx.blur();
                }
            }
        }
        for (server, id) in closed_sessions {
            crate::shell::memory_reclaim::on_tab_closed(self, &server, &id, shown, tx);
            let still_open = self.tabs.iter().any(|t| !t.is_draft() && t.server == server && t.id == id)
                || matches!(&*self.route, Route::Session { server: rsrv, id: rid } if *rsrv == server && rid == &id);
            if !still_open {
                crate::servers::runtime::with_server(self, &server, |s| {
                    s.leave_session_queue_edit_local(&id);
                });
                self.hibernate_browser_tabs_for_session(&server, &id);
            }
        }
        tx.request_cold_trim();
        self.save_tabs();
    }

    /// Closes tab `key` (`tab_at`).
    pub fn close_tab(&mut self, key: &str, tx: &mut Tx) {
        let Some(i) = self.tab_at(key) else { return };
        let uid = self.tabs[i].uid();
        let shown = self.current_tab().as_deref() == Some(uid.as_str());
        if !shown && self.animate_sidebar_tabs() { tx.animated(); } else { tx.instant(); }
        let next = if shown { self.next_tab_after_closing(&uid) } else { None };
        let group = crate::tabs::sections::closed_membership(self, &uid);
        let tab = self.tabs.remove(i);
        let closed_session = self.record_closed_or_dispose_tab(tab, i, group, shown);
        self.finish_close_tabs(shown, next, closed_session, tx);
    }

    /// Closes several tabs at once (`tabs.tsx`'s `closeTabs(keys)`): records closed tabs
    /// right-to-left so successive ⇧⌘T reopens restore original positions, removes them in one
    /// pass, and navigates once to a surviving tab (or Home) if the active tab was among them.
    pub fn close_tabs_bulk(&mut self, keys: &[String], tx: &mut Tx) {
        if keys.is_empty() { return; }
        tx.instant();
        let removed: std::collections::HashSet<&str> = keys.iter().map(String::as_str).collect();
        let indices: Vec<usize> = self.tabs.iter().enumerate().filter(|(_, t)| removed.contains(t.uid().as_str())).map(|(i, _)| i).collect();
        if indices.is_empty() { return; }
        let (first_idx, current) = (indices[0], self.current_tab());
        let shown = current.as_deref().is_some_and(|c| indices.iter().any(|&i| self.tabs[i].uid() == c));
        let remaining_uids: Vec<String> = self.tabs.iter().filter(|t| !removed.contains(t.uid().as_str())).map(Tab::uid).collect();
        let next = (!remaining_uids.is_empty()).then(|| remaining_uids[first_idx.min(remaining_uids.len() - 1)].clone());

        if !shown && self.animate_sidebar_tabs() { tx.animated(); }
        let mut groups: Vec<Option<ClosedGroup>> = indices.iter().map(|&i| crate::tabs::sections::closed_membership(self, &self.tabs[i].uid())).collect();
        let mut closed_sessions = Vec::new();
        for i in indices.into_iter().rev() {
            let group = groups.pop().flatten();
            let tab = self.tabs.remove(i);
            let was_shown = current.as_deref() == Some(tab.uid().as_str());
            if let Some(closed) = self.record_closed_or_dispose_tab(tab, i, group, was_shown) {
                closed_sessions.push(closed);
            }
        }
        self.finish_close_tabs(shown, next, closed_sessions, tx);
    }

    /// ⇧⌘T: cancels a pending interactive close first, else reopens the newest closed tab.
    pub(crate) fn reopen_tab(&mut self, tx: &mut Tx) {
        if crate::tabs::strip_motion::cancel_closing_tab(self, tx) {
            return;
        }
        // The side panel's tab when it closed since the last titlebar tab (`reopensSideTab`,
        // `use-session-commands.tsx:129-136`), wherever focus is.
        let side = self.panel_session_id().and_then(|sid| self.kernel.slots.get(&crate::panels::SIDE).sessions.get(sid)).and_then(|s| s.closed.first()).map(|c| c.closed_ms);
        if side.is_some_and(|side| self.gestures.tab_closed_ms.is_none_or(|tab| side >= tab)) && self.reopen_closed_side_tab(None, tx) {
            return;
        }
        self.reopen_closed(None, false, tx);
    }

    pub(crate) fn insert_closed_entry(&mut self, entry: ClosedTab, append: bool, activate: bool, switch_server: bool) -> (Tab, String) {
        let at = self.reopen_insert_index(&entry, append);
        let (tab, group) = (entry.tab, entry.group);
        let uid = tab.uid();
        if switch_server { crate::servers::runtime::switch(self, &tab.server); }
        self.tabs.insert(at, tab.clone());
        if !append && let Some(g) = &group {
            crate::tabs::sections::restore_closed(self, &uid, g, activate);
        }
        (tab, uid)
    }

    /// Reopens closed tab `target` (or the newest), at its old index or, with `append`, at the
    /// end as "Recently closed" does (`reopenClosedTab`).
    pub(crate) fn reopen_closed(&mut self, target: Option<&str>, append: bool, tx: &mut Tx) {
        let visible: std::collections::BTreeSet<_> = crate::servers::registry::visible(self).into_iter().map(|e| e.key()).collect();
        let hidden = crate::projects::home::hidden();
        let sidecar_off = crate::servers::local_server_disabled();
        let Some(entry) = self.gestures.closed.take_skip(&self.tabs, target, |e| {
            (e.tab.server.is_sidecar() && sidecar_off) || (hidden.contains(&e.tab.server) && !visible.contains(&e.tab.server))
        }) else { return };
        let (tab, uid) = self.insert_closed_entry(entry, append, true, true);
        if !append && self.animate_sidebar_tabs() { crate::tabs::strip_motion::mark_coming(self, &uid, tx); }
        // A draft comes back with what it held (its words and the rest stayed parked).
        if tab.is_draft() { self.select_tab(&uid, tx) } else { self.open(&tab.id, tx) }
        self.save_tabs();
    }

    /// Puts closed tab `target` back at its old index without showing it: the page stays where
    /// it is. Its uid, if it was kept.
    pub(crate) fn put_back_closed(&mut self, server: &opencode_kit::servers::ServerKey, target: &str) -> Option<String> {
        let entry = self.gestures.closed.take_on(&self.tabs, server, target)?;
        let (_, uid) = self.insert_closed_entry(entry, false, false, false);
        self.save_tabs();
        Some(uid)
    }

    /// Whether session `id` had a prompt, so "Recently closed" lists it once closed (Desktop's
    /// `TabInfo.prompted`). One whose messages never loaded counts when the server has it.
    fn prompted(&self, id: &str) -> bool {
        match self.transcripts.get(id) {
            Some(t) => t.has_user_message(),
            None => self.session(id).is_some(),
        }
    }

    pub(crate) fn forget_draft_history(&mut self, draft: &str) {
        self.sync_history();
        self.nav.forget(|p| matches!(&p.route, Route::Draft(id) if id == draft));
    }

    /// Open window tabs in strip order as canonical pure-data descriptors.
    pub(crate) fn tab_summaries(&self) -> Vec<opencode_runtime::TabSummary> {
        self.tabs.iter().map(Tab::summary).collect()
    }

    /// The tab the open page belongs to, if any (its `Tab::uid`): a draft's, or the root
    /// session's on the page's server.
    pub(crate) fn current_tab_str(&self) -> Option<&str> {
        match &*self.route {
            Route::Draft(id) => self.tabs.iter().find(|t| t.id == *id).map(Tab::uid_str),
            Route::Session { id, server } => {
                let root = crate::session_state::tab_root_of(self, server, id);
                self.tabs.iter().find(|t| t.id.as_str() == &*root && !t.is_draft() && t.server == *server).map(Tab::uid_str)
            }
            Route::Home | Route::Automations => None,
        }
    }

    pub(crate) fn current_tab(&self) -> Option<String> {
        self.current_tab_str().map(str::to_owned)
    }

    /// The active session/tab list layout currently presented by the window chrome.
    ///
    /// Shared by `view::sidebar::list` and `nav_order` / `nav_current` / `nav_select` so
    /// keyboard shortcuts (⌥↑/⌥↓, ⌃Tab, ⌘1–⌘9, ⌥⇧↑/⌥⇧↓) always match the visible sidebar order.
    /// The Sidebar sorted by Manual is side tabs (`NavSurface::Tabs` in the vertical layout).
    pub(crate) fn nav_surface(&self) -> NavSurface {
        if self.narrow() { return NavSurface::Narrow; }
        if self.settings.new_navigation.recent_list() { NavSurface::Sessions } else { NavSurface::Tabs }
    }

    /// The exact top-to-bottom (or left-to-right for top tabs) visible session/draft order shown by
    /// the active sidebar or titlebar layout, read from the same helpers each view renders.
    pub(crate) fn nav_order(&self) -> Vec<String> {
        let order = match self.nav_surface() {
            NavSurface::Sessions => crate::shell::navigation::list::visible_uids(self),
            NavSurface::Tabs => crate::shell::navigation::tabs::visible_uids(self),
            NavSurface::Narrow => crate::shell::narrow::nav_order(self),
        };
        crate::tabs::strip_motion::without_closing(self, order)
    }

    /// The tab, pinned session or list row the open page belongs to.
    pub(crate) fn nav_current(&self) -> Option<String> {
        let surface = self.nav_surface();
        let Route::Session { id, server } = &*self.route else { return self.current_tab() };
        if self.settings_open() || surface == NavSurface::Narrow {
            return self.current_tab();
        }
        let target = match surface {
            NavSurface::Sessions if self.settings.new_navigation.subagents && !self.session(id).is_some_and(|i| crate::view::is_automation(&i.title)) => id.as_str(),
            _ => self.root_of(id),
        };
        Some(tabs::session_uid(server, target))
    }
}
