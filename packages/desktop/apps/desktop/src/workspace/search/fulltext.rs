//! Desktop host adapter for `opencode-feature-workspace-tools::fulltext`
//! (`features/workspace-tools`).

pub use opencode_feature_workspace_tools::fulltext::*;

#[cfg(not(target_arch = "wasm32"))]
use std::borrow::Cow;
#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::model::Project;
#[cfg(any(not(target_arch = "wasm32"), feature = "perf-monitor"))]
use opencode_kit::model::SessionInfo;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::servers::ServerKey;
#[cfg(not(target_arch = "wasm32"))]
use opencode_storage::Storage;

use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::servers::runtime::same_peer_key;

pub(crate) static FULLTEXT: opencode_kernel::Slot<Surfaces> = opencode_kernel::Slot::new();

/// Approximate heap bytes retained by [`FULLTEXT`] across the palette and Home surfaces
/// (`Shown::Rows`), deduplicating shared `Arc<[Row]>` buffers and session interner handles via
/// `seen_bytes`.
#[cfg(all(not(target_arch = "wasm32"), feature = "perf-monitor"))]
pub(crate) fn estimated_bytes(
    app: &App,
    seen_bytes: &mut HashSet<usize>,
    session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
) -> usize {
    let Some(surfaces) = app.kernel.slots.try_untracked(&FULLTEXT) else {
        return 0;
    };
    let mut total = 0usize;
    for which in [Surface::Palette, Surface::Home] {
        if let Shown::Rows(rows) = surfaces.shown(which)
            && !rows.is_empty()
            && seen_bytes.insert(Arc::as_ptr(&rows).cast::<()>().addr())
        {
            total = total.saturating_add(rows.len().saturating_mul(size_of::<Row>()));
            for row in rows.iter() {
                total = total
                    .saturating_add(row.session.capacity())
                    .saturating_add(row.message.as_ref().map_or(0, String::capacity))
                    .saturating_add(row.snippet.text.capacity())
                    .saturating_add(
                        row.snippet
                            .marks
                            .capacity()
                            .saturating_mul(size_of::<std::ops::Range<usize>>()),
                    )
                    .saturating_add(
                        row.fallback.as_ref().map_or(0, |s| session_bytes(s, seen_bytes)),
                    );
            }
        }
    }
    total
}

#[cfg(all(target_arch = "wasm32", feature = "perf-monitor"))]
pub(crate) fn estimated_bytes(
    _app: &App,
    _seen_bytes: &mut HashSet<usize>,
    _session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
) -> usize {
    0
}

#[cfg(not(target_arch = "wasm32"))]
fn non_empty_dir_key(dir: &str) -> Option<String> {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return None;
    }
    let key = opencode_servers::home::same_directory_key(trimmed);
    (!key.is_empty()).then_some(key)
}

#[cfg(not(target_arch = "wasm32"))]
fn with_scoped_server<R>(app: &mut App, target: &ServerKey, f: impl FnOnce(&mut App) -> R) -> Option<R> {
    if same_peer_key(crate::servers::runtime::active(app), target) {
        return Some(f(app));
    }
    let key = app
        .checkout
        .keys_untracked_ref()
        .skip(1)
        .find(|k| same_peer_key(k, target))
        .cloned()?;
    crate::servers::runtime::with_server_no_snap(app, &key, f)
}

#[cfg(not(target_arch = "wasm32"))]
impl FulltextHost for App {
    fn fulltext(&self) -> &Surfaces {
        self.kernel.slots.get(&FULLTEXT)
    }

    fn fulltext_mut(&mut self) -> &mut Surfaces {
        self.kernel.slots.get_mut(&FULLTEXT)
    }

    fn surface_query(&self, which: Surface) -> &str {
        match which {
            Surface::Palette
                if self.kernel.slots.get(&crate::switcher::SWITCHER).is_open()
                    && !self.kernel.slots.get(&crate::switcher::SWITCHER).is_picking_project(self.settings.unified_search())
                    && !self.kernel.slots.get(&crate::switcher::SWITCHER).is_command_mode(self.settings.unified_search())
                    && match self.kernel.slots.get(&crate::switcher::SWITCHER).mode {
                        crate::switcher::SwitcherMode::Commands => false,
                        // The unified dialog's Projects tab lists projects alone.
                        crate::switcher::SwitcherMode::QuickOpen => !self.settings.unified_search(),
                        _ => true,
                    } =>
            {
                self.kernel.slots.get(&crate::switcher::SWITCHER).query()
            }
            Surface::Home if self.home_search_open() => self.search.text.as_str(),
            _ => "",
        }
    }

    fn active_server_key(&self) -> &str {
        crate::servers::runtime::active(self).as_str()
    }

    fn surface_server_key(&self, which: Surface) -> Cow<'_, str> {
        match which {
            Surface::Palette => Cow::Borrowed(FulltextHost::active_server_key(self)),
            Surface::Home => Cow::Owned(crate::projects::home::server(self).as_str().to_owned()),
        }
    }

    fn palette_archived(&self) -> bool {
        self.kernel.slots.get(&crate::switcher::SWITCHER).mode == crate::switcher::SwitcherMode::Archived
    }

    fn surface_archived(&self, which: Surface) -> ArchivedMode {
        match which {
            Surface::Palette if FulltextHost::palette_archived(self) => ArchivedMode::ArchivedOnly,
            Surface::Palette
                if self.settings.unified_search()
                    && self.kernel.slots.get(&crate::switcher::SWITCHER).mode == crate::switcher::SwitcherMode::Sessions =>
            {
                ArchivedMode::IncludeArchived
            }
            Surface::Home if self.settings.new_navigation.archived => {
                ArchivedMode::IncludeArchived
            }
            Surface::Palette | Surface::Home => ArchivedMode::ActiveOnly,
        }
    }

    fn active_session_id_for(&self, server: &str) -> Option<&str> {
        let target = ServerKey::new(server);
        match &*self.route {
            crate::Route::Session { server: route_server, id } if same_peer_key(route_server, &target) => {
                Some(id.as_str())
            }
            _ => None,
        }
    }

    fn home_selected_id(&self) -> Option<String> {
        App::home_selected_id(self)
    }

    fn home_selected_for(&mut self, server: &str) -> Option<(String, Option<String>)> {
        let target = ServerKey::new(server);
        let sel = crate::projects::home::selection(self);
        if !sel.server.as_ref().is_some_and(|s| same_peer_key(s, &target))
            || sel.directory.as_deref().is_none_or(|d| d.trim().is_empty())
        {
            return None;
        }
        with_scoped_server(self, &target, |s| {
            App::home_selected(s).map(|p| (p.id.clone(), non_empty_dir_key(&p.directory)))
        })
        .flatten()
    }

    fn project_dir_key<'a>(&self, dir: &'a str) -> Cow<'a, str> {
        non_empty_dir_key(dir).map_or(Cow::Borrowed(""), Cow::Owned)
    }

    fn with_server_scope(&mut self, server: &str, op: &mut dyn FnMut(&dyn FulltextHost)) -> bool {
        let target = ServerKey::new(server);
        with_scoped_server(self, &target, |s| op(s)).is_some()
    }

    fn root_of<'a>(&'a self, id: &'a str) -> &'a str {
        App::root_of(self, id)
    }

    fn session(&self, id: &str) -> Option<&SessionInfo> {
        App::session(self, id)
    }

    fn search_session(&self, id: &str) -> Option<&SessionInfo> {
        App::search_session(self, id)
    }

    fn project_for_session(&self, session: &SessionInfo) -> Option<&Project> {
        App::project_for_session(self, session)
    }

    fn tab_title_and_dir(&self, session_id: &str) -> Option<(&str, &str)> {
        FulltextHost::tab_title_and_dir_for(self, FulltextHost::active_server_key(self), session_id)
    }

    fn tab_title_and_dir_for(&self, server: &str, session_id: &str) -> Option<(&str, &str)> {
        let target = ServerKey::new(server);
        self.tabs
            .iter()
            .find(|t| {
                !t.is_draft()
                    && t.id == session_id
                    && !t.title.is_empty()
                    && same_peer_key(&t.server, &target)
            })
            .map(|t| (t.title.as_str(), t.directory.as_str()))
    }

    fn archived_session(&self, id: &str) -> Option<&SessionInfo> {
        let active = crate::servers::runtime::active(self);
        self.sidebar_inbox
            .state_untracked()
            .archives
            .iter()
            .find(|(k, _)| same_peer_key(k, active))?
            .1
            .list
            .iter()
            .find(|s| s.id == id && s.parent.is_none())
    }

    fn allow_fallback_session(&self, server: &str, session_id: &str, archived: bool) -> bool {
        let target = ServerKey::new(server);
        let states = rune::Tracked::untracked(&self.services.session_states);
        if states.get(server, session_id) == Some(crate::session_state::Resolution::NotFound)
            || states.parent(server, session_id).is_some()
            || crate::undo::is_pending_delete(self, &target, session_id)
            || crate::session_menu::is_deleting(self, &target, session_id)
        {
            return false;
        }
        if same_peer_key(self.checkout.active_untracked(), &target) {
            if self.session_untracked(session_id).is_some_and(|s| s.parent.is_some()) {
                return false;
            }
            if !archived
                && !self.launch.lists_saved(server)
                && matches!(self.launch.phase(server), Some(crate::launch::Phase::Connected))
                && rune::Tracked::untracked(&self.recent_page).is_complete()
            {
                return false;
            }
        }
        true
    }

    fn with_storage(&self, op: Box<dyn FnOnce(&Storage) + Send>) {
        crate::storage::with_storage(op);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl App {
    pub(crate) fn indexing_history(&self, which: Surface) -> bool {
        opencode_feature_workspace_tools::fulltext::indexing_history(self, which)
    }

    pub(crate) fn poll_fulltext(&mut self) -> bool {
        opencode_feature_workspace_tools::fulltext::poll_fulltext(self)
    }

    pub(crate) fn fulltext_rows(&self, which: Surface) -> &[Row] {
        opencode_feature_workspace_tools::fulltext::fulltext_rows(self, which)
    }

    pub(crate) fn fulltext_row(&self, which: Surface, id: &str) -> Option<(Arc<[Row]>, usize)> {
        opencode_feature_workspace_tools::fulltext::fulltext_row(self, which, id)
    }
}

#[cfg(target_arch = "wasm32")]
impl FulltextHost for App {}

#[cfg(target_arch = "wasm32")]
impl App {
    pub(crate) fn indexing_history(&self, _which: Surface) -> bool {
        false
    }

    pub(crate) fn poll_fulltext(&mut self) -> bool {
        false
    }

    pub(crate) fn fulltext_rows(&self, _which: Surface) -> &[Row] {
        &[]
    }
}
