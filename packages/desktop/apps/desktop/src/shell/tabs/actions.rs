use opencode_kit::model::SessionInfo;
use rune::Tx;
use serde_json::Value;

use crate::pickers::PickerHost as _;
use crate::tabs::{self, ClosedGroup, ClosedTab, Tab, TabKind};
use crate::{App, Route, TabStatus};

/// Active session/tab list layout presented by the sidebar or titlebar (`App::nav_surface`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavSurface {
    Narrow,
    Inbox,
    Customize,
    Recent,
    ConsolidatedList,
    ConsolidatedSections,
    ConsolidatedTabs,
    TabGroups,
    Sections,
    NewNavSessions,
    NewNavTabs,
    PlainTabs,
}

fn extend_unique(order: &mut Vec<String>, items: impl IntoIterator<Item = String>) {
    for uid in items {
        if !order.contains(&uid) {
            order.push(uid);
        }
    }
}

impl App {
    fn has_stale_tab_titles(&self, here: &opencode_kit::servers::ServerKey) -> bool {
        let sessions = rune::Tracked::untracked(&self.sessions);
        !sessions.is_empty()
            && rune::Tracked::untracked(&self.tabs)
                .iter()
                .filter(|t| t.kind == TabKind::Session && t.server == *here)
                .any(|t| {
                    sessions.iter().rev().find(|s| s.id.as_str() == t.id.as_str()).is_some_and(|s| {
                        &*s.title != t.title.as_str() || s.directory.as_str() != t.directory.as_str()
                    })
                })
    }

    pub(crate) fn save_tabs(&mut self) {
        // Keep titles fresh for sessions outside the loaded list next launch without bumping
        // `Tracked::version(&self.tabs)` when nothing actually changed.
        let here = crate::servers::runtime::active(self);
        if self.has_stale_tab_titles(here) {
            let here = here.clone();
            let sessions = rune::Tracked::untracked(&self.sessions);
            for t in self.tabs.iter_mut().filter(|t| t.kind == TabKind::Session && t.server == here) {
                if let Some(s) = sessions.iter().rev().find(|s| s.id.as_str() == t.id.as_str()) {
                    let title: &str = &s.title;
                    let dir = s.directory.as_str();
                    if t.title.as_str() != title {
                        title.clone_into(&mut t.title);
                    }
                    if t.directory.as_str() != dir {
                        dir.clone_into(&mut t.directory);
                    }
                }
            }
        }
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
        let here = crate::servers::runtime::active(self);
        if self.has_stale_tab_titles(here) {
            self.save_tabs();
        }
    }

    /// Whether `tab` belongs to an active, visible (non-hidden, non-disabled) server
    /// (`tabs.visible`, `opencode#67520`).
    pub(crate) fn tab_visible(&self, tab: &Tab) -> bool {
        !(tab.server.is_sidecar() && crate::servers::local_server_disabled())
            && !crate::servers::registry::is_hidden(self, &tab.server)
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

    /// The root of a session's family.
    pub fn root_of<'a>(&'a self, id: &'a str) -> &'a str {
        self.ancestors(id).last().unwrap_or(id)
    }

    /// A tab's mark, from its family's marks (`session_status`): busy while anything in the
    /// family works (unless it's waiting on you), then nothing for the open tab, then attention
    /// before unread.
    pub fn tab_status(&self, id: &str) -> Option<TabStatus> {
        match self.tab(id) {
            Some(t) if !t.is_draft() => self.tab_status_of(t),
            _ => self.status_here(id),
        }
    }

    /// A sidebar session row's mark (`ProjectSessionRow`, `opencode#69978`): roots count their
    /// whole family, while subagents spin only for their own work.
    pub(crate) fn session_row_status(&self, session: &SessionInfo) -> Option<TabStatus> {
        if session.parent.is_none() {
            return self.tab_status(&session.id);
        }
        self.status_from_marks(&session.id, self.marks_scoped(&session.id, false))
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
        if marks.busy {
            return Some(TabStatus::Busy);
        }
        let here = crate::servers::runtime::active(self);
        if matches!(&*self.route, Route::Session { server, id: open } if server == here && open == id)
            && !crate::session_menu::unread::manual(self, here, id)
        {
            return None;
        }
        if marks.attention {
            return Some(TabStatus::Attention);
        }
        let info = self.session_untracked(id).filter(|_| marks.unread)?;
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

    /// Home's button and ⌘B: Home, or back to the tab that opened Home if it's still here.
    pub(crate) fn toggle_home(&mut self, tx: &mut Tx) -> bool {
        if self.project_navigation() {
            crate::view::home::browse::open(self, tx);
            return true;
        }
        if self.route == Route::Home && !self.settings_open() {
            if let Some(uid) = self.gestures.home_return_tab.take()
                && self.tabs.iter().any(|tab| tab.uid() == uid && self.tab_visible(tab))
            {
                self.select_tab(&uid, tx);
            }
            return false;
        }
        self.go_home(tx);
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
    pub fn set_draft_dir(&mut self, dir: String) {
        if self.can_reveal_outside() && !dir.is_empty() {
            let _ = self.pinned_local_root(&dir);
        }
        crate::view::draft_location::picked(self, &dir);
        self.forget_new_worktree();
        self.note_destination(&dir, "default");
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
    /// dedicated Drafts section (`Inbox`, `Organize::Recent`, `Consolidated` + `List`, and New
    /// navigation's `Sessions` mode).
    pub(crate) fn uses_drafts_section(&self) -> bool {
        if self.settings.new_navigation_enabled() {
            return self.settings.new_navigation.mode == crate::settings::new_navigation::NavMode::Sessions;
        }
        match self.tab_layout() {
            crate::layout_state::TabLayout::Inbox => true,
            crate::layout_state::TabLayout::Vertical => match self.settings.sidebar_organize.effective() {
                crate::settings::Organize::Recent => true,
                crate::settings::Organize::Consolidated => self.settings.navigation() == crate::settings::Navigation::List,
                _ => false,
            },
            _ => false,
        }
    }

    fn dispose_empty_draft_state(&mut self, id: String) {
        self.forget_draft_history(&id);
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

    fn untouched_draft(&self, id: &str) -> bool {
        let add = self.kernel.slots.untracked(&crate::add_menu::ADD_MENU);
        !self.draft_has_content(id) && self.composer.text.is_empty() && !self.draft_creates()
            && self.composer.pills().next().is_none() && self.composer_ext.attach.uploads.is_empty()
            && !crate::session::composer::secrets::has_open_draft(self) && crate::session::composer::secrets::capture(self).is_empty()
            && add.mode != session_view::composer::mode::Mode::Shell && !add.parked().any(|(key, _)| key == id)
            && self.kernel.slots.untracked(&crate::queue::QUEUE_OPS).edit_any(id).is_none()
    }

    /// Tab layouts drop a blank draft on departure. Session lists already prune on creation.
    pub(crate) fn discard_untouched_draft(&mut self) {
        let Route::Draft(id) = rune::Tracked::untracked(&self.route) else { return };
        if self.uses_drafts_section() { return; }
        let Some(i) = self.tabs.iter().position(|t| t.is_draft() && t.id == *id && t.server == *crate::servers::runtime::active(self)) else { return };
        if !self.untouched_draft(id) { return; }
        let id = self.tabs.remove(i).id.clone();
        // A cancelled cold open must not restore a tab that just went away.
        if let Some(o) = self.opening.as_mut() && o.from == Route::Draft(id.clone()) { o.from = Route::Home; }
        self.drop_shown_draft();
        self.dispose_empty_draft_state(id);
        self.save_tabs();
    }

    pub(crate) fn new_draft_tab(&mut self, tx: &mut Tx) {
        *self.opening = None;
        self.open_draft_tab();
        crate::view::sidebar::rows::start_at_top(self, tx);
    }

    /// Reuse a blank tab in the same folder. Session lists can retarget it and prune hidden drafts.
    pub(crate) fn open_draft_tab(&mut self) {
        self.clear_header_launch();
        let dir = (*self.default_dir).clone();
        let here = crate::servers::runtime::active(self).clone();
        let drafts_section = self.uses_drafts_section();
        let reusable = |id: &str| if drafts_section { !self.draft_has_content(id) } else { self.untouched_draft(id) };
        let current_empty = match &*self.route {
            Route::Draft(id) if reusable(id) => self.tabs.iter()
                .find(|t| t.is_draft() && t.id == *id && t.server == here && (drafts_section || t.directory == dir))
                .map(|t| t.id.clone()),
            _ => None,
        };
        if drafts_section { self.prune_empty_drafts(current_empty.as_deref()); }
        if let Some(id) = current_empty.as_deref()
            && let Some(tab) = self.tabs.iter_mut().find(|t| t.is_draft() && t.id == id)
            && tab.directory != dir
        {
            tab.directory.clone_from(&dir);
            self.forget_new_worktree();
        }
        if current_empty.is_none() {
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
        self.composer.focused = self.fixture_run.stage.is_none() && !session_view::style::touch_controls();
        self.save_tabs();
    }

    /// Shows tab `key` (`tab_at`): a session tab opens its session, a draft tab its new-session
    /// page.
    pub fn select_tab(&mut self, key: &str, tx: &mut Tx) {
        let perf_spans = crate::shell::perf::active_span_handle(self);
        crate::shell::perf::spans::record_opt(
            perf_spans.as_ref(),
            crate::shell::perf::spans::INPUT_ACTION,
            Some("tabs.select"),
            || self.select_tab_mode(key, crate::session::meta::open::OpenMode::Immediate, tx),
        );
    }

    pub(crate) fn select_tab_mode(&mut self, key: &str, mode: crate::session::meta::open::OpenMode, tx: &mut Tx) {
        #[cfg(feature = "frame-profile")]
        let _profile = crate::tab_profile::scope("select_tab");
        let Some(tab) = self.tab(key).cloned() else { return self.open_mode(key, mode, tx) };
        crate::tabs::strip_motion::cancel_user_close(self, &tab.uid());
        let changing = self.current_tab().as_deref() != Some(tab.uid().as_str());
        if changing && (tab.is_draft() || tab.server != *crate::servers::runtime::active(self)) { self.discard_untouched_draft(); }
        // The window works against the tab's server from here on (`servers::runtime`); switching
        // servers already parks the outgoing server's `MediaStore`, so `open_mode` / draft reclaim
        // below runs once on the incoming server instead of duplicating `on_tab_switched`.
        crate::servers::runtime::switch(self, &tab.server);
        if !tab.is_draft() {
            return self.open_mode(&tab.id, mode, tx);
        }
        self.close_settings();
        self.close_picker(false);
        *self.opening = None;
        *self.route = Route::Draft(tab.id.clone());
        self.pages.set_active(None);
        crate::session::meta::open::arm_draft_side_effects(self, &tab.id, mode, tx);
        let _ = self.show_draft();
        if changing {
            crate::shell::memory_reclaim::on_tab_switched(self, None);
        }
        if !crate::auto_focus_composer(tx) {
            if rune::Tracked::untracked(&self.composer).focused { self.composer.focused = false; }
        } else if self.fixture_run.stage.is_none() {
            if rune::Tracked::untracked(&self.search).focused { self.search.focused = false; }
            if self.kernel.slots.untracked(&crate::find::FIND).input.focused { self.kernel.slots.get_mut(&crate::find::FIND).input.focused = false; }
            let side = self.kernel.slots.untracked(&crate::panels::SIDE);
            if side.focus.is_focused() || side.active_pane_focus != crate::panels::SessionPane::Side { let side = self.kernel.slots.get_mut(&crate::panels::SIDE); side.focus.blur(); side.active_pane_focus = crate::panels::SessionPane::Side; }
            crate::plugin_host::blur_fields(self);
            if !rune::Tracked::untracked(&self.composer).focused { self.composer.focused = true; }
            if tx.focused() != Some("prompt") { tx.focus("prompt", tx.focus_visible()); }
        }
        tx.settle();
    }

    /// The draft the open page shows becomes session `id`'s tab, in its place (Desktop's
    /// `prepareSession`). The draft's id, or None when no draft is open.
    pub(crate) fn promote_draft(&mut self, id: &str, directory: &str, tx: &mut Tx) -> Option<String> {
        let Route::Draft(draft) = (*self.route).clone() else { return None };
        let idx = self.tabs.iter().position(|t| t.id == draft)?;
        if self.tab_layout() == crate::layout_state::TabLayout::Inbox {
            // Inbox keeps no session tabs; drop the draft slot once its session starts (`opencode#66496`).
            self.tabs.remove(idx);
        } else {
            self.tabs[idx] = Tab::session(id, "", directory);
        }
        crate::view::sidebar::rows::start_at_top(self, tx);
        self.promote_draft_blobs(&draft, id);
        self.forget_draft_history(&draft);
        self.save_tabs();
        Some(draft)
    }

    /// A start failed: session `id`'s tab turns back into draft `draft` in its place (the
    /// promotion's rollback), or comes back at the end while its page is still showing.
    pub(crate) fn demote_session(&mut self, id: &str, draft: &str, directory: &str) {
        let back = Tab::draft(draft, directory);
        match self.tabs.iter_mut().find(|t| t.id == id) {
            Some(tab) => *tab = back,
            None if self.route == Route::here(id.to_owned()) => self.tabs.push(back),
            None => return,
        }
        self.save_tabs();
    }

    fn record_closed_or_dispose_tab(&mut self, tab: Tab, index: usize, group: Option<ClosedGroup>, was_shown: bool) -> Option<(opencode_kit::servers::ServerKey, String)> {
        self.notify_tab_closed_groups(&tab);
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
                    self.go_home(tx);
                    // Desktop leaves nothing focused on Home after its last tab (`fn-key-tab.close`),
                    // where the closed page's focus would fall to New session.
                    tx.blur();
                }
            }
        }
        for (server, id) in closed_sessions {
            crate::shell::memory_reclaim::on_tab_closed(self, &server, &id, shown, tx);
            let still_open = self.tabs.iter().any(|t| !t.is_draft() && t.id == id)
                || matches!(&*self.route, Route::Session { id: rid, .. } if rid == &id);
            if !still_open {
                self.leave_session_queue_edit(&id);
                self.hibernate_browser_tabs_for_session(&id);
            }
        }
        tx.request_cold_trim();
        self.save_tabs();
    }

    /// Closes tab `key` (`tab_at`).
    pub fn close_tab(&mut self, key: &str, tx: &mut Tx) {
        let Some(i) = self.tab_at(key) else { return };
        crate::tabs::groups::remember_auto(self);
        let uid = self.tabs[i].uid();
        let shown = self.current_tab().as_deref() == Some(uid.as_str());
        if !shown && self.animate_sidebar_tabs() { tx.animated(); } else { tx.instant(); }
        let next = if shown { self.next_tab_after_closing(&uid) } else { None };
        let group = self.closed_tab_group(&self.tabs[i]);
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
        crate::tabs::groups::remember_auto(self);
        let (first_idx, current) = (indices[0], self.current_tab());
        let shown = current.as_deref().is_some_and(|c| indices.iter().any(|&i| self.tabs[i].uid() == c));
        let remaining_uids: Vec<String> = self.tabs.iter().filter(|t| !removed.contains(t.uid().as_str())).map(Tab::uid).collect();
        let next = (!remaining_uids.is_empty()).then(|| remaining_uids[first_idx.min(remaining_uids.len() - 1)].clone());

        if !shown && self.animate_sidebar_tabs() { tx.animated(); }
        let has_groups = self.settings.tab_groups() || self.settings.sidebar_sections();
        let mut groups = if has_groups { indices.iter().map(|&i| self.closed_tab_group(&self.tabs[i])).collect() } else { Vec::new() };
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
        let inbox = self.tab_layout() == crate::layout_state::TabLayout::Inbox;
        if !inbox && crate::tabs::strip_motion::cancel_closing_tab(self, tx) {
            return;
        }
        // The side panel's tab when it closed since the last titlebar tab (`reopensSideTab`,
        // `use-session-commands.tsx:129-136`), wherever focus is.
        let side = self.panel_session_id().and_then(|sid| self.kernel.slots.get(&crate::panels::SIDE).sessions.get(sid)).and_then(|s| s.closed.first()).map(|c| c.closed_ms);
        if side.is_some_and(|side| self.gestures.tab_closed_ms.is_none_or(|tab| side >= tab)) && self.reopen_closed_side_tab(None, tx) {
            return;
        }
        if !inbox { self.reopen_closed(None, false, tx); }
    }

    pub(crate) fn insert_closed_entry(&mut self, entry: ClosedTab, append: bool, activate: bool, switch_server: bool) -> (Tab, String) {
        let at = self.reopen_insert_index(&entry, append);
        let (tab, group) = (entry.tab, entry.group);
        let uid = tab.uid();
        if switch_server { crate::servers::runtime::switch(self, &tab.server); }
        self.tabs.insert(at, tab.clone());
        if !append { self.restore_closed_tab_group(&tab, group.as_ref(), activate); }
        (tab, uid)
    }

    /// Reopens closed tab `target` (or the newest), at its old index or, with `append`, at the
    /// end as "Recently closed" does (`reopenClosedTab`).
    pub(crate) fn reopen_closed(&mut self, target: Option<&str>, append: bool, tx: &mut Tx) {
        let visible: std::collections::BTreeSet<_> = crate::servers::registry::visible(self).into_iter().map(|e| e.key()).collect();
        let hidden = crate::projects::home::hidden();
        let Some(entry) = self.gestures.closed.take_skip(&self.tabs, target, |e| hidden.contains(&e.tab.server) && !visible.contains(&e.tab.server)) else { return };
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

    fn forget_draft_history(&mut self, draft: &str) {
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
    pub(crate) fn nav_surface(&self) -> NavSurface {
        use crate::layout_state::TabLayout;
        use crate::settings::{Navigation, Organize, new_navigation::NavMode};
        if self.narrow() { return NavSurface::Narrow; }
        if self.settings.new_navigation_enabled() {
            return match self.settings.new_navigation.mode {
                NavMode::Sessions => NavSurface::NewNavSessions,
                NavMode::Tabs => NavSurface::NewNavTabs,
            };
        }
        match self.tab_layout() {
            TabLayout::Inbox => NavSurface::Inbox,
            TabLayout::Vertical => match self.settings.sidebar_organize.effective() {
                Organize::Customize => NavSurface::Customize,
                Organize::Recent => NavSurface::Recent,
                Organize::Consolidated if self.settings.navigation() == Navigation::List => NavSurface::ConsolidatedList,
                Organize::Consolidated if crate::tabs::sections::on(self) => NavSurface::ConsolidatedSections,
                Organize::Consolidated => NavSurface::ConsolidatedTabs,
                Organize::List if crate::tabs::groups::on(self) => NavSurface::TabGroups,
                Organize::List | Organize::Projects if crate::tabs::sections::on(self) => NavSurface::Sections,
                Organize::List | Organize::Projects => NavSurface::PlainTabs,
            },
            TabLayout::Horizontal if self.settings.navigation_prototype() => NavSurface::ConsolidatedTabs,
            TabLayout::Horizontal => NavSurface::PlainTabs,
        }
    }

    /// The exact top-to-bottom (or left-to-right for top tabs) visible session/draft order shown by
    /// the active sidebar or titlebar layout, read from the same helpers each view renders.
    pub(crate) fn nav_order(&self) -> Vec<String> {
        let plain = || self.tabs.iter().filter(|t| self.tab_in_strip(t)).map(Tab::uid).collect::<Vec<_>>();
        let order = match self.nav_surface() {
            NavSurface::Inbox => {
                let ui = self.kernel.slots.get(&crate::restore::RESTORE).inbox;
                let drafts = crate::view::inbox::draft_ids(self);
                self.inbox_order().visible_uids(ui, &drafts)
            }
            NavSurface::Customize => crate::view::sidebar::customized::visible_uids(self),
            NavSurface::Recent => crate::view::sidebar::recent::recent_visible_uids(self),
            NavSurface::ConsolidatedList => crate::view::sidebar::recent::consolidated_list_visible_uids(self),
            NavSurface::ConsolidatedSections => {
                let mut order = crate::tabs::pins::visible_uids(self);
                if let Some(rest) = crate::tabs::sections::visible_uids(self) {
                    extend_unique(&mut order, rest);
                }
                order
            }
            NavSurface::ConsolidatedTabs => {
                let mut order = crate::tabs::pins::visible_uids(self);
                // Under Settings › Group tabs, the groups' shown tabs in the groups' order: a
                // collapsed group's hidden tabs take no key (`tab-strip.tsx:715-719`, `:916-917`).
                let rest = match crate::tabs::auto_groups::groups(self) {
                    Some(groups) => crate::tabs::auto_groups::visible_uids(&groups, &self.tabs),
                    None => self
                        .tabs
                        .iter()
                        .filter(|t| self.tab_in_strip(t) && !crate::tabs::pins::holds(self, t))
                        .map(Tab::uid)
                        .collect(),
                };
                extend_unique(&mut order, rest);
                order
            }
            NavSurface::TabGroups => crate::tabs::groups::visible_uids(self).unwrap_or_else(plain),
            NavSurface::Sections => crate::tabs::sections::visible_uids(self).unwrap_or_else(plain),
            NavSurface::NewNavSessions => crate::shell::navigation::list::visible_uids(self),
            NavSurface::NewNavTabs => crate::shell::navigation::tabs::visible_uids(self),
            NavSurface::Narrow | NavSurface::PlainTabs => plain(),
        };
        crate::tabs::strip_motion::without_closing(self, order)
    }

    /// The tab, pinned session, recent/customize row, or inbox row the open page belongs to.
    pub(crate) fn nav_current(&self) -> Option<String> {
        let surface = self.nav_surface();
        let Route::Session { id, server } = &*self.route else { return self.current_tab() };
        if self.settings_open() || matches!(surface, NavSurface::Narrow | NavSurface::TabGroups | NavSurface::Sections | NavSurface::PlainTabs) {
            return self.current_tab();
        }
        let target = match surface {
            NavSurface::Customize => {
                let show_sub = self.project_state.customize.show.subagents
                    && server == crate::servers::runtime::active(self)
                    && self.session(id).is_some_and(|i| i.parent.is_some() && !i.is_archived() && !crate::view::is_automation(&i.title));
                if show_sub { id.as_str() } else { self.root_of(id) }
            }
            NavSurface::NewNavSessions if self.settings.new_navigation.subagents && !self.session(id).is_some_and(|i| crate::view::is_automation(&i.title)) => id.as_str(),
            _ => self.root_of(id),
        };
        Some(tabs::session_uid(server, target))
    }
}
