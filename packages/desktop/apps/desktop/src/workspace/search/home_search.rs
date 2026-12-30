//! Desktop host adapter for `opencode-feature-workspace-tools::home_search`
//! (`features/workspace-tools`).
//!
//! On split `wasm32` builds, the search state machine, remote/project-session polling, and
//! `<App as HomeSearchHost>` vtable sit behind `#[rune::split("workspace_tools")]` in
//! `crate::new_worktree::split`. `HOME_SEARCH` and its synchronous readers remain eager.

pub use opencode_feature_workspace_tools::home_search::{HOME_SESSION_LIMIT, HomeHold};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_workspace_tools::home_search::HomePages;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_feature_workspace_tools::home_search::Status;
use opencode_feature_workspace_tools::home_search::{HomeSearch, HomeSearchHost};

#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;

use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::Key;
use rune::{KeyEvent, TextEdit, Tx};

use crate::new_worktree::split;
use crate::pickers::PickerHost as _;
use crate::{App, Source};

pub(crate) static HOME_SEARCH: opencode_kernel::Slot<HomeSearch> = opencode_kernel::Slot::new();

/// Current Home search scope key (`"<server>\0<directory>"`) and whether the focused server is
/// live and healthy. Kept eager so `shell/view/home.rs` does not reference `HomeSearchHost`.
pub(crate) fn home_search_scope(s: &App) -> (String, bool) {
    let selection = crate::projects::home::selection(s);
    let scope = format!(
        "{}\0{}",
        selection.server.as_ref().map_or("", |k| k.as_str()),
        selection.directory.as_deref().unwrap_or(""),
    );
    let key = crate::projects::home::server(s);
    let connected = matches!(*s.source, Source::Live { .. })
        && s.kernel.slots.get(&crate::projects::HOME_STATE).servers.iter().any(|v| v.key == key && v.healthy());
    (scope, connected)
}

fn session_in_project(s: &App, session: &SessionInfo, project: &Project) -> bool {
    let dir = opencode_kit::path::trim(session.directory.trim());
    let root = opencode_kit::path::trim(project.directory.trim());
    if (!dir.is_empty() && opencode_kit::path::same(dir, root)) || s.has_worktree_at(project, dir) {
        return true;
    }
    // Worktree inventories load on demand (`packages/app/src/home/sessions/records.ts:48-58`);
    // fall back to direct `session.project` match only for non-"global" git projects (never
    // `project_containing`, so nested repos cannot leak into a parent git project).
    project.id != "global" && !session.project.is_empty() && session.project == project.id
}

/// Approximate heap bytes retained by [`HOME_SEARCH`], deduplicating shared session interner
/// handles via `seen_bytes`.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes(
    app: &App,
    seen_bytes: &mut HashSet<usize>,
    session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
) -> usize {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (split::eager_module().home_search_estimated_bytes)(app, seen_bytes, session_bytes) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split::ready_module(app).map_or(0, |m| (m.home_search_estimated_bytes)(app, seen_bytes, session_bytes)) }
}

impl HomeSearchHost for App {
    crate::kernel::impl_app_slot_methods!(HOME_SEARCH => get: home_search, mut: home_search_mut -> HomeSearch);
    crate::kernel::impl_app_field_methods!(search => get: search_input, mut: search_input_mut -> TextEdit);
    crate::kernel::delegate_app_host_methods!(
        is_home, settings_open, live_server_cloned,
        session, push_session, project_for_session, prefetch_session,
    );
    crate::kernel::forward_app_methods! {
        fn home_selected(&self) -> Option<&Project>;
        fn search_session(&self, id: &str) -> Option<&SessionInfo>;
        fn session_search_building(&self) -> bool;
        fn open_find_at(&mut self, query: &str, message: &str, tx: &mut Tx);
    }

    fn search_inline(&self) -> bool {
        self.settings.home_search()
    }

    fn search_archived(&self) -> bool {
        self.settings.new_navigation.archived
    }

    fn home_server(&self) -> ServerKey {
        crate::projects::home::server(self)
    }

    fn home_search_scope(&self) -> (String, bool) {
        home_search_scope(self)
    }

    fn session_in_project(&self, session: &SessionInfo, project: &Project) -> bool {
        session_in_project(self, session, project)
    }

    fn project_directories(&self, project: &Project) -> Vec<String> {
        let mut dirs = vec![project.directory.clone()];
        dirs.extend(self.project_worktrees(&project.id, &project.directory));
        dirs
    }

    fn merged_roots(&self) -> Vec<&SessionInfo> {
        App::merged_roots(self, &[])
    }

    fn merged_roots_with<'a>(&'a self, extra: &'a [SessionInfo]) -> Vec<&'a SessionInfo> {
        App::merged_roots(self, extra)
    }

    fn find_home_sessions(&self, project_id: Option<&str>, query: &str, limit: usize) -> Vec<(i32, i64, Box<str>)> {
        let scope = crate::switcher::search_index::Scope::Home {
            project: project_id.map(str::to_owned),
        };
        self.find_sessions(scope, query, limit)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn fulltext_home_rows(&self) -> &[crate::fulltext::Row] {
        self.fulltext_rows(crate::fulltext::Surface::Home)
    }

    fn before_focus_home_search(&mut self) {
        self.close_picker(false);
        self.project_state.home_menu_open = false;
    }

    fn open_session(&mut self, id: &str, tx: &mut Tx) {
        self.open(id, tx);
    }

    fn handle_fallback_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        self.switcher_key(ev, tx) || self.shortcut(ev, tx)
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn poll_home_search_unloaded(s: &mut App, tx: &mut Tx) -> bool {
    let off = *s.route != crate::Route::Home || s.settings_open();
    let release = match &s.kernel.slots.untracked(&HOME_SEARCH).hold {
        HomeHold::Free => false,
        HomeHold::Holding { .. } => off,
        HomeHold::Leaving { .. } => true,
    };
    let mut changed = false;
    if release {
        s.kernel.slots.get_mut(&HOME_SEARCH).hold = HomeHold::Free;
        tx.animated();
        changed |= !off;
    }
    if *s.route != crate::Route::Home {
        if s.home_list_len() > HOME_SESSION_LIMIT {
            s.kernel.slots.get_mut(&HOME_SEARCH).pages = HomePages::default();
        }
        if !s.search.text.is_empty() {
            s.search.clear();
            s.search.cancel_composition();
            s.search.focused = false;
        }
        split::stash::cancel_pending_home_search(s);
        split::stash::clear_project_scope_failure(s);
        return changed;
    }
    if s.settings_open() {
        return changed;
    }
    let query = s.search.text.trim().to_owned();
    if !query.is_empty() {
        split::stash::ensure_home_query_loaded(s, &query, tx);
        return changed;
    }
    split::stash::cancel_pending_home_search(s);
    let (scope, connected) = home_search_scope(s);
    let has_project = s.home_selected().is_some_and(|proj| !proj.directory.trim().is_empty());
    if !has_project {
        split::stash::clear_project_scope_failure(s);
    } else if connected && s.live_server_cloned().is_some() {
        split::stash::ensure_project_sessions_loaded(s, &scope, tx);
    }
    changed
}

impl App {
    pub fn focus_home_search(&mut self, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().focus_home_search)(self, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.focus_home_search)(self, tx);
        } else {
            self.close_picker(false);
            self.project_state.home_menu_open = false;
            self.search.focused = true;
            let len = self.search.text.len();
            self.search.set_selection(0, len);
            tx.instant();
            split::lazy::request_background_load(self, Some(tx));
        }
    }

    pub fn clear_home_search(&mut self, keep_focus: bool, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().clear_home_search)(self, keep_focus, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.clear_home_search)(self, keep_focus, tx);
        } else {
            self.search.clear();
            self.search.cancel_composition();
            self.search.focused = keep_focus;
            split::stash::cancel_pending_home_search(self);
            tx.instant();
        }
    }

    /// How many of a person's sessions Home lists for its current scope.
    pub(crate) fn home_list_len(&self) -> usize {
        self.kernel.slots.get(&HOME_SEARCH).pages.shown(&home_search_scope(self).0)
    }

    pub fn home_sessions<'a>(&'a self, selected: Option<&Project>) -> Vec<&'a SessionInfo> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().home_sessions)(self, selected) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::lazy::ready_tracked(self) {
            Some(m) => (m.home_sessions)(self, selected),
            None => self.home_roots(selected).filter(|s| !s.title.starts_with("flow:")).take(self.home_list_len()).collect(),
        }
    }

    pub fn home_search_results<'a>(&'a self, selected: Option<&Project>) -> Vec<&'a SessionInfo> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().home_search_results)(self, selected) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::lazy::ready_tracked(self) {
            Some(m) => (m.home_search_results)(self, selected),
            None => {
                let q = self.search.text.trim();
                if !q.is_empty() {
                    split::stash::maybe_schedule_home_query(self, q);
                }
                Vec::new()
            }
        }
    }

    pub(crate) fn home_roots<'a>(&'a self, selected: Option<&Project>) -> impl Iterator<Item = &'a SessionInfo> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().home_roots)(self, selected).into_iter() }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let rows = match split::lazy::ready_tracked(self) {
                Some(m) => (m.home_roots)(self, selected),
                None => self
                    .merged_roots(&[])
                    .into_iter()
                    .filter(|ses| !ses.is_archived() && selected.is_none_or(|proj| session_in_project(self, ses, proj)))
                    .collect(),
            };
            rows.into_iter()
        }
    }

    pub fn open_home_result(&mut self, id: &str, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().open_home_result)(self, id, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.open_home_result)(self, id, tx);
        } else {
            self.clear_home_search(false, tx);
            self.open(id, tx);
        }
    }

    pub fn home_search_open(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().home_search_open)(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::lazy::ready_tracked(self) {
            Some(m) => (m.home_search_open)(self),
            None => !self.settings.home_search() && self.search.focused && !self.search.text.trim().is_empty(),
        }
    }

    pub fn home_search_loading(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().home_search_loading)(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        match split::lazy::ready_tracked(self) {
            Some(m) => (m.home_search_loading)(self),
            None => !self.search.text.trim().is_empty() && split::stash::is_home_search_loading(self),
        }
    }

    pub fn home_search_active(&self, results: &[&SessionInfo]) -> Option<usize> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().home_search_active)(self, results) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        split::lazy::ready_tracked(self).and_then(|m| (m.home_search_active)(self, results))
    }

    pub fn home_search_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().home_search_key)(self, ev, tx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.home_search_key)(self, ev, tx)
        } else {
            if self.search.is_composing() {
                return false;
            }
            if ev.key == Key::Escape {
                self.clear_home_search(false, tx);
                return true;
            }
            let m = ev.mods;
            if ev.key == Key::Enter
                && !m.alt
                && !m.cmd
                && !m.ctrl
                && !m.shift
                && self.home_search_open()
            {
                return true;
            }
            self.switcher_key(ev, tx) || self.shortcut(ev, tx)
        }
    }

    pub fn poll_home_search(&mut self, tx: &mut Tx) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().poll_home_search)(self, tx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let split_changed = split::lazy::poll(self, tx);
            if let Some(m) = split::ready_module(self) {
                split_changed | (m.poll_home_search)(self, tx)
            } else {
                split_changed | poll_home_search_unloaded(self, tx)
            }
        }
    }

    /// Removes `ids` locally from Home's selected-project cache and exact-id lookup for `server`
    /// without starting a refetch (used during optimistic delete hide and archive).
    pub(crate) fn hide_home_project_sessions(&mut self, server: &ServerKey, ids: &[String]) -> bool {
        if ids.is_empty() {
            return false;
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            split::ready_module(self).is_some_and(|m| (m.hide_home_project_sessions)(self, server, ids))
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            let hs = self.kernel.slots.untracked(&HOME_SEARCH);
            let has_exact = hs.search.exact().is_some_and(|s| ids.iter().any(|id| id == &s.id))
                || hs.loaded.iter().any(|s| ids.iter().any(|id| id == &s.id))
                || matches!(&hs.search.status, Status::LookingUp { id, .. } if ids.iter().any(|g| g == id));
            if !hs.project_sessions.affects(server) && !hs.remote_search.affects(server) && !has_exact {
                return false;
            }
            let hs = self.kernel.slots.get_mut(&HOME_SEARCH);
            hs.project_sessions.remove(server, ids) | hs.remote_search.remove(server, ids) | hs.forget_exact(ids)
        }
    }

    /// Marks Home's selected-project session cache for `server` stale so the next Home poll
    /// refetches (`projectSessionsQuery` invalidation).
    pub(crate) fn invalidate_home_project_sessions(&mut self, server: &ServerKey) {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.invalidate_home_project_sessions)(self, server);
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        if self.kernel.slots.untracked(&HOME_SEARCH).project_sessions.affects(server) {
            self.kernel.slots.get_mut(&HOME_SEARCH).project_sessions.invalidate(server);
        }
    }

    /// Updates a renamed session's title inside Home's selected-project cache for `server`.
    pub(crate) fn rename_home_project_session(&mut self, server: &ServerKey, id: &str, title: &str) -> bool {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            split::ready_module(self).is_some_and(|m| (m.rename_home_project_session)(self, server, id, title))
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            let hs = self.kernel.slots.untracked(&HOME_SEARCH);
            if !hs.project_sessions.affects(server) && !hs.remote_search.affects(server) {
                return false;
            }
            let hs = self.kernel.slots.get_mut(&HOME_SEARCH);
            hs.project_sessions.rename(server, id, title) | hs.remote_search.rename(server, id, title)
        }
    }

    /// Keeps Home's selected-project session cache aligned with server SSE session lifecycle
    /// events (`session.deleted`, `session.archived`, `session.unarchived`, `session.created`,
    /// `session.renamed`, `session.moved`).
    pub(crate) fn sync_home_project_sessions_event(
        &mut self,
        server: &ServerKey,
        ty: &str,
        data: &serde_json::Value,
        deleted: &[String],
    ) -> bool {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if split::ready_module(self).is_none() {
            return false;
        }
        let sid = data["sessionID"].as_str().unwrap_or("");
        match ty {
            "session.deleted" => {
                let single = (!sid.is_empty()).then(|| [sid.to_owned()]);
                let ids: &[String] = if !deleted.is_empty() {
                    deleted
                } else if let Some(one) = single.as_ref() {
                    one
                } else {
                    &[]
                };
                let changed = self.hide_home_project_sessions(server, ids);
                self.invalidate_home_project_sessions(server);
                changed
            }
            "session.archived" => {
                let changed = if sid.is_empty() {
                    false
                } else {
                    self.hide_home_project_sessions(server, &[sid.to_owned()])
                };
                self.invalidate_home_project_sessions(server);
                changed
            }
            "session.unarchived" | "session.moved" => {
                self.invalidate_home_project_sessions(server);
                false
            }
            "session.created" if data["parentID"].is_null() => {
                self.invalidate_home_project_sessions(server);
                false
            }
            "session.renamed" if !sid.is_empty() => {
                if let Some(title) = data["title"].as_str() {
                    self.rename_home_project_session(server, sid, title)
                } else {
                    false
                }
            }
            _ => false,
        }
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod story {
    use rune::{El, Key, KeyEvent, Play, TextEdit, col};
    use session_view::palette::Pal;

    use crate::stories::{Story, Trigger, replay, stage};
    use crate::{App, Route};

    /// Storybook story: `Home/Session search`.
    fn home_story_view(s: &App, p: &Pal) -> El {
        col()
            .key("story-home")
            .w_full()
            .max_w(920.0)
            .h_full()
            .max_h(680.0)
            .radius(10.0)
            .fill(p.bg_base)
            .shadow(1.0, 2.0, p.shadow)
            .box_shadow(Pal::ring_out(p.ring))
            .clip_soft(0.0)
            .child(crate::view::home(s, p, [920.0, 0.0], [0.0, 0.0]))
    }

    const STORY_KEYS: &[Trigger] = &[
        replay(story_open),
        Trigger {
            key: 'n',
            label: "Next result",
            run: |s, tx| {
                let _ = s.home_search_key(&KeyEvent { key: Key::Down, mods: Default::default() }, tx);
            },
        },
        Trigger { key: 'c', label: "Clear or fill query", run: story_toggle },
    ];

    const STORY_VARIANTS: &[(&str, usize)] = &[("By title", 0), ("By project", 1), ("No results", 2)];

    fn story_open(s: &mut App, tx: &mut Play<App>) {
        *s.route = Route::Home;
        let q = match *s.fixture_run.variant {
            1 => "harbor",
            2 => "notpresent",
            _ => "reconnect",
        };
        *s.search = TextEdit::new(q);
        s.search.focused = true;
        s.composer.focused = false;
        tx.instant();
    }

    fn story_toggle(s: &mut App, tx: &mut Play<App>) {
        if s.search.text.is_empty() {
            *s.search = TextEdit::new("reconnect");
            s.search.focused = true;
            tx.instant();
        } else {
            s.clear_home_search(false, tx);
        }
    }

    rune_register::register!(crate::stories::STORY_LIST: Story = [
        Story { path: "Home/Session search", scene: |s| stage(s, home_story_view), knobs: &[], keys: STORY_KEYS, variants: STORY_VARIANTS },
    ]);
}
