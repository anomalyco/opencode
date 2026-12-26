//! Desktop host adapter for `opencode-feature-files` (`features/files`).

pub use opencode_feature_files::*;

pub(crate) mod html_preview;
pub(crate) mod pdf;
pub(crate) mod pose;
pub(crate) mod reply;
pub(crate) mod split;

pub(crate) use self::pose::{
    code_pose_stamp, html_pose_doc_stamp, narrow_owns_pose, pane_pose_bottom_corners,
    pose_chrome_stamp,
};
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod link_tip_stories;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod markdown_stories;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stories;
mod workspace;

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_ui::popup::Menu;
use rune::{DragItem, El, KeyEvent, PopupAnchor, Tx};
use rune_kit::diff::FileStatus;
use serde_json::Value;
use session_view::palette::Pal;

use crate::panels::SessionPane;
use crate::{App, Route, Source};

pub(crate) static FILES: Slot<FilesPane> = Slot::new();

/// Resolves a session's directory (falling back to `draft_dir`) without coercing `App` to `&dyn FilesHost`.
pub(crate) fn app_link_directory(app: &App, sid: &str) -> String {
    app.session_untracked(sid)
        .map(|s| s.directory.as_str())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| app.draft_dir())
        .to_owned()
}

impl FilesHost for App {
    crate::kernel::impl_app_slot_methods!(FILES => get: files, untracked: files_untracked, mut: files_mut, touch: touch_files -> FilesPane);
    crate::kernel::delegate_app_host_methods!(
        session_directory, draft_directory, live_server_ref, server_label_active,
        format_wire_error_user, read_write_json, open_external, is_composer_focused,
        is_side_focused, close_side_tab,
    );
    crate::kernel::forward_app_methods! {
        fn can_open_in(&self) -> bool;
        fn can_reveal_outside(&self) -> bool;
        fn open_in_path(&self, rel: &str) -> Option<String>;
        fn side_open(&self) -> bool;
        fn active_file_tab(&self) -> Option<(String, Option<String>)>;
        fn ensure_session_review(&mut self, sid: &str);
    }
    crate::kernel::forward_self_to!(crate::open_in =>
        fn open_in_finder_label(&self) -> &'static str = finder_label;
        fn open_in_drag_item(&self, rel: &str) -> Option<DragItem> = drag_item;
        fn open_in_pick(&mut self, rel: &str, id: &str, reveal: bool, tx: &mut Tx) = pick;
        fn open_in_launch_current(&mut self, rel: &str, remember: bool, reveal: bool) = open_current;
    );
    crate::kernel::forward_self_to!(crate::plugin_host =>
        fn plugin_open_link(&mut self, href: &str, tx: &mut Tx) -> bool = open_link;
        fn plugin_file_viewer(&self, p: &Pal, sid: &str, directory: &str, path: &str) -> Option<El> = file_viewer;
    );
    crate::kernel::forward_self_to!(pdf =>
        fn sync_pdf_preview(&mut self, sid: &str, path: &str, bytes: std::sync::Arc<[u8]>) = sync_preview;
        fn close_pdf_preview(&mut self, sid: &str, path: &str) = close_preview;
        fn forget_pdf_session(&mut self, sid: &str) = forget_session;
    );
    crate::kernel::forward_self_to!(html_preview =>
        fn browser_file_viewer(&self, p: &Pal, sid: &str, path: &str) -> Option<El> = view;
    );
    crate::kernel::impl_app_spawn_reply_job!(FilesJob, execute_job, apply_reply);

    fn checked_out_active_session_id(&self) -> Option<&str> {
        match &*self.route {
            Route::Session { server, id }
                if !self.live()
                    || crate::servers::runtime::same_peer_key(
                        server,
                        crate::servers::runtime::active(self),
                    ) =>
            {
                Some(id.as_str())
            }
            _ => None,
        }
    }

    fn session_live_dir_key(&self, sid: &str) -> Option<(String, String)> {
        let srv = self.live_server_ref()?;
        if let Some(info) = self.session_untracked(sid) {
            return (!info.directory.is_empty())
                .then(|| (srv.base.clone(), info.directory.as_str().to_owned()));
        }
        let active = self.checkout.active_untracked();
        let mut found: Option<(&opencode_kit::servers::ServerKey, Option<String>)> = None;
        for key in self.checkout.keys_untracked_ref().skip(1) {
            if crate::servers::runtime::same_peer_key(key, active) {
                continue;
            }
            let Some(dir) = self
                .checkout
                .with_parked_nav(key, |link, _, _, _, _| {
                    link.with_home_data(|_, sessions, _, _, _| {
                        sessions.iter().find(|s| s.id == sid).map(|s| s.directory.as_str().to_owned())
                    })
                })
                .flatten()
                .flatten()
            else {
                continue;
            };
            if let Some((prev, _)) = &found {
                if !crate::servers::runtime::same_peer_key(prev, key) {
                    return None;
                }
                continue;
            }
            found = Some((key, (!dir.is_empty()).then_some(dir)));
        }
        let (key, Some(dir)) = found? else { return None };
        #[cfg(not(target_arch = "wasm32"))]
        let base = crate::servers::runtime::live_server_for_key(self, key)?.base;
        #[cfg(target_arch = "wasm32")]
        let base = {
            if crate::servers::runtime::signed_out(key) {
                return None;
            }
            crate::servers::runtime::listed()
                .into_iter()
                .find(|l| l.key == *key && !l.signed_out)
                .map(|l| l.server.base)
                .or_else(|| key.is_sidecar().then(crate::servers::runtime::own_server).flatten().map(|s| s.base))?
        };
        Some((base, dir))
    }

    fn session_physical_directory(&self, sid: &str) -> Option<String> {
        let dir = self.session_directory(sid).filter(|d| !d.is_empty()).unwrap_or_else(|| self.draft_dir());
        if dir.is_empty() {
            return None;
        }
        if self.can_reveal_outside() {
            self.pinned_local_root(dir)
        } else {
            Some(dir.to_owned())
        }
    }

    fn session_project_root(&self, sid: &str) -> Option<&str> {
        let info = self.session(sid)?;
        Some(self.project_for_session(info).map_or(info.directory.as_str(), |p| p.directory.as_str()))
    }

    fn project_title(&self, project_id: &str) -> Option<String> {
        self.project(project_id)
            .map(|pr| opencode_kit::path::basename(&pr.directory).to_owned())
    }

    fn draft_physical_directory(&self) -> Option<String> {
        let dir = self.draft_dir();
        if dir.is_empty() {
            return None;
        }
        if self.can_reveal_outside() {
            self.pinned_local_root(dir)
        } else {
            Some(dir.to_owned())
        }
    }

    /// This machine's home for the app's own server (the fixture's, in a fixture run); another
    /// server's as Desktop infers it from where that server runs (`createPathHelpers`' `home`,
    /// `sync.data.path.home`), as `App::tilde` reads it.
    fn home_directory(&self) -> std::borrow::Cow<'_, str> {
        let server = crate::servers::runtime::active(self);
        if crate::servers::runtime::is_local_sidecar(server) {
            return self.home.as_str().into();
        }
        crate::servers::health::home(server).unwrap_or_default().into()
    }

    fn markdown_pictures(&self) -> Option<Pictures> {
        // A tracked read: the store is touched as its pictures land and decode
        // (`composer_input.attach`), so a file that draws images builds again.
        let media = &self.composer_ext.attach.store;
        let store = media.markdown.clone();
        Some(Pictures {
            version: store.version(),
            read: std::rc::Rc::new(move |directory, src| store.image(directory, src)),
            viewing: media.viewing.as_ref().map(|v| v.id().to_owned()),
            flight: session_view::images::viewer::flight(self),
        })
    }

    fn open_markdown_image(
        &mut self,
        id: &str,
        name: &str,
        directory: Option<&str>,
        src: &str,
        image: rune::Image,
        tx: &mut Tx,
    ) {
        session_view::images::viewer::open_markdown_image(self, id, name, directory, src, image, None, tx);
    }

    fn math_client(&self) -> Option<&rune_kit::math::Client> {
        Some(self.kernel.slots.untracked(&crate::app::MATH))
    }

    fn open_diagram_id(&self) -> Option<u64> {
        self.timeline_fx.diagram.open_file_id()
    }

    fn open_diagram(
        &mut self,
        id: u64,
        source: std::rc::Rc<str>,
        style: std::rc::Rc<rune_kit::MarkdownStyle>,
        tx: &mut Tx,
    ) {
        crate::diagram::open_file(self, id, source, style, tx);
    }

    fn fixture_root(&self) -> Option<&Value> {
        matches!(*self.source, Source::Fixture)
            .then_some(&*self.fixture_run.fixture)
            .filter(|v| !v.is_null())
    }

    fn web_link_menu(&mut self, url: &str, press: rune::PointerPress, tx: &mut Tx) -> bool {
        reply::web_menu(self, url, crate::surfaces::browser::links::LinkSource::FileViewer, press, tx)
    }

    fn route_web_link(&mut self, sid: Option<&str>, url: &str, from_file: bool, tx: &mut Tx) {
        let source = if from_file {
            crate::surfaces::browser::links::LinkSource::FileViewer
        } else {
            crate::surfaces::browser::links::LinkSource::Chat
        };
        self.route_web_or_app_link(sid, url, source, crate::surfaces::browser::links::LinkOpen::Click, tx);
    }

    fn open_in_current(&self) -> Option<OpenInCurrent> {
        let (label, icon, busy) = crate::open_in::current_info(self)?;
        Some(OpenInCurrent { label, icon, busy })
    }

    fn open_in_menu_options(&self, with_current: bool) -> Vec<OpenInMenuOption> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            crate::open_in::menu_options(self, with_current)
                .into_iter()
                .map(|opt| OpenInMenuOption {
                    item_id: opt.item_id,
                    label: opt.label,
                    icon: opt.icon,
                    checked: opt.checked,
                })
                .collect()
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = with_current;
            Vec::new()
        }
    }

    fn open_in_reveal(&mut self, rel: &str) {
        self.open_in_app_as(crate::open_in::FINDER, rel, false, true);
    }

    fn open_in_reveal_abs(&mut self, abs_path: &str) {
        crate::open_in::reveal_abs(self, abs_path.to_owned());
    }

    fn visibility_stamp(&self) -> Option<u64> { reply::visibility_stamp(self) }

    fn is_route_side_effects_armed(&self) -> bool {
        crate::session::meta::open::is_route_side_effects_armed(self)
    }

    fn visible_file_tabs(&self) -> Vec<(String, String)> {
        let Some(view_sid) = self.active_session_id() else {
            return Vec::new();
        };
        let panel_sid = self.panel_root(view_sid);
        let side = self.kernel.slots.get(&crate::panels::SIDE);
        let Some(st) = side.sessions.get(panel_sid) else {
            return Vec::new();
        };
        let tabs = &st.tab_state.tabs;
        let is_concrete_file = |k: &str| k.strip_prefix("file:").and_then(data::file_tab_path);
        if !tabs.all.iter().any(|k| is_concrete_file(k).is_some()) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let push_key = |out: &mut Vec<(String, String)>, key: &str| {
            if let Some(path) = is_concrete_file(key)
                && !out.iter().any(|(_, p)| p == &path)
            {
                out.push((view_sid.to_owned(), path));
            }
        };
        if self.narrow() {
            if self.narrow_view().starts_with("file") {
                let browsing = self
                    .kernel
                    .slots
                    .get(&FILES)
                    .sessions
                    .get(view_sid)
                    .is_some_and(|w| w.narrow == crate::files::narrow::NarrowFiles::Browse);
                if !browsing {
                    let selected = tabs
                        .active
                        .as_deref()
                        .filter(|k| is_concrete_file(k).is_some() && tabs.all.iter().any(|t| t == k))
                        .or_else(|| tabs.all.iter().map(String::as_str).find(|k| is_concrete_file(k).is_some()));
                    if let Some(key) = selected {
                        push_key(&mut out, key);
                    }
                }
            }
            return out;
        }
        let pane_tab = |pane: SessionPane| {
            crate::panels::tabs::session_pane_tab(tabs, pane)
                .filter(|k| tabs.all.iter().any(|t| t == k))
                .or_else(|| {
                    (pane != SessionPane::Side).then(|| {
                        tabs.all
                            .iter()
                            .map(String::as_str)
                            .find(|k| crate::panels::tabs::session_tab_pane(tabs, k) == pane)
                    })?
                })
        };
        if self.side_open() || self.fixture_run.stage.is_some() {
            if let Some((sid, Some(path))) = self.active_file_tab() {
                out.push((sid, path));
            }
            for pane in [SessionPane::Side, SessionPane::Split] {
                if let Some(key) = pane_tab(pane) {
                    push_key(&mut out, key);
                }
            }
        }
        if self.bottom_open()
            && let Some(key) = pane_tab(SessionPane::Bottom)
        {
            push_key(&mut out, key);
        }
        out
    }

    fn files_tree_shown_session(&self) -> Option<String> {
        builtin_files_tree_shown_session(self).or_else(|| plugin_tree_shown_session(self))
    }

    fn files_tree_shown_for(&self, sid: &str) -> bool {
        !sid.is_empty()
            && (builtin_files_tree_shown_session(self).as_deref() == Some(sid)
                || visit_plugin_tree_sessions(self, Some(sid), |_| true))
    }

    fn files_tree_shown_sessions(&self, out: &mut Vec<String>) {
        if let Some(sid) = builtin_files_tree_shown_session(self) {
            out.push(sid);
        }
        visit_plugin_tree_sessions(self, None, |sid| {
            if !out.iter().any(|existing| existing == sid) {
                out.push(sid.to_owned());
            }
            false
        });
    }

    fn session_open_file_tabs(&self, sid: &str) -> (Vec<String>, Option<String>) {
        let side = self.kernel.slots.get(&crate::panels::SIDE);
        // A subagent's file tabs are its root's strip's.
        let sid = self.panel_root(sid);
        let opened = side
            .sessions
            .get(sid)
            .map(|st| {
                st.tab_state
                    .tabs
                    .all
                    .iter()
                    .filter_map(|k| k.strip_prefix("file:"))
                    .filter(|id| *id != data::OPEN_TAB_ID)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let active = side.sessions.get(sid).and_then(|st| {
            st.tab_state
                .tabs
                .active
                .as_deref()?
                .strip_prefix("file:")
                .map(str::to_owned)
        });
        (opened, active)
    }

    fn all_open_file_tabs(&self) -> Vec<(String, String)> {
        let shown = self.active_file_tab().and_then(|(sid, path)| Some((sid, path?)));
        let mut tabs: Vec<(String, String)> = shown.iter().cloned().collect();
        for (sid, st) in self.kernel.slots.get(&crate::panels::SIDE).sessions.iter() {
            for key in &st.tab_state.tabs.all {
                if let Some(path) = key.strip_prefix("file:").and_then(data::file_tab_path)
                    && shown.as_ref() != Some(&(sid.clone(), path.clone()))
                {
                    tabs.push((sid.clone(), path));
                }
            }
        }
        tabs
    }

    fn file_tab_opening(&mut self, sid: &str, origin: crate::files::ops::OpenOrigin) {
        if !self.is_checked_out_server_routed() || self.panel_session_id() != Some(self.panel_root(sid)) {
            return;
        }
        // The Open file launcher's tree is Open file's: a pick there opens the file with its tree
        // shut, as from anywhere else. Only the tree beside an open file keeps itself shown.
        let from_launcher = self.session_open_file_tabs(sid).1.as_deref() == Some(data::OPEN_TAB_ID);
        if origin == crate::files::ops::OpenOrigin::Elsewhere || from_launcher {
            self.workspace_panes.panel_sidebar.files_tree_shown = false;
        }
    }

    fn open_side_tab(
        &mut self,
        sid: &str,
        tab_key: &str,
        preview: bool,
        steal_focus: bool,
        remove_open_tab: bool,
        tx: &mut Tx,
    ) {
        let strip = self.panel_root(sid).to_owned();
        let is_foreground = self.is_checked_out_server_routed() && self.panel_session_id() == Some(strip.as_str());
        if is_foreground
            && tab_key != data::OPEN_TAB_KEY
            && self.workspace_panes.panel_sidebar.narrow_pane == crate::plugin_host::native::sidebar::NarrowPane::Sidebar
        {
            self.workspace_panes.panel_sidebar.close_narrow();
        }
        let saved_focus = (self.composer.focused, self.kernel.slots.get(&crate::panels::SIDE).focus.mode());
        if remove_open_tab && let Some(st) = self.kernel.slots.get_mut(&crate::panels::SIDE).sessions.get_mut(&strip) {
            st.tab_state.tabs.all.retain(|k| k != data::OPEN_TAB_KEY);
        }
        if is_foreground {
            self.show_pane_tab(tx, |s| s.open_side_tab_for_session(sid, tab_key, Some(SessionPane::Side), preview, false));
        } else {
            self.keeping_keyboard(|s| s.open_side_tab_for_session(sid, tab_key, Some(SessionPane::Side), preview, false));
        }
        if !steal_focus {
            self.composer.focused = saved_focus.0;
            self.kernel.slots.get_mut(&crate::panels::SIDE).focus.restore(saved_focus.1);
        }
    }

    fn set_file_filter(&mut self, query: &str, focus: bool) {
        crate::plugin_host::native::files::sync_picker_filter(self, query, focus);
    }

    fn side_quiet_clear(&mut self) {
        if self.kernel.slots.get(&crate::panels::SIDE).focus.is_quiet() {
            self.kernel.slots.get_mut(&crate::panels::SIDE).focus.wake();
        }
    }

    fn handle_panels_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        self.panels_key(ev, tx)
    }

    fn open_context_menu(
        &mut self,
        menu: Menu,
        anchor: PopupAnchor,
        tx: &mut Tx,
        on_pick: MenuPick,
    ) {
        crate::popup::open(self, menu, anchor, tx, move |s: &mut App, picked: Option<&str>, tx: &mut Tx| {
            on_pick(s, picked, tx);
        });
    }

    fn html_owns_pose(&self, sid: &str, path: &str) -> bool {
        pose::html_owns_pose(self, sid, path)
    }

    fn pdf_file_viewer(
        &self,
        p: &Pal,
        sid: &str,
        path: &str,
        bytes: Option<&std::sync::Arc<[u8]>>,
        size: usize,
    ) -> Option<El> {
        Some(pdf::view(self, p, sid, path, bytes, size))
    }

    fn opens_as_page(&self, path: &str) -> bool {
        !data::is_outside(path) && App::opens_as_page_for_session(self, self.active_session_id(), path)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn try_open_outside_html(&mut self, sid: &str, path: &str, tx: &mut Tx) -> bool {
        let Some((url, spec)) = self.outside_html_preview(sid, path) else { return false };
        self.show_pane_tab(tx, |s| {
            s.open_resolved_preview_tab(Some(sid), &url, spec, None, true, None);
        });
        true
    }

    fn can_toggle_window_full_screen(&self) -> bool {
        self.fixture_run.stage.is_none()
    }

    fn fullscreen_blocked_by_overlay(&self) -> bool {
        self.settings_open()
            || !self.kernel.overlays.is_empty()
            || self.kernel.slots.get(&crate::switcher::SWITCHER).is_open()
            || self.kernel.slots.get(&crate::project_switcher::PROJECT_SWITCHER).is_open()
            || rune::Tracked::untracked(&self.plugins).dialog_open()
    }

    fn can_preview_in_browser(&self, sid: &str) -> bool {
        App::can_preview_in_browser_for_session(self, Some(sid))
    }

    fn open_workspace_preview(&mut self, sid: &str, rel_path: &str, tx: &mut Tx) {
        self.show_pane_tab(tx, |s| {
            s.open_workspace_preview_tab(sid, rel_path, None, true);
        });
    }


    fn review_file_status(&self, sid: &str, path: &str) -> Option<FileStatus> {
        let live_base = self.live_server_ref().map(|s| s.base.as_str());
        self.kernel
            .slots
            .get(&crate::review::REVIEW)
            .session_for(sid, live_base)
            .and_then(|sr| match sr.tree.get(path) {
                Some(n) if !n.dir => n.data.as_ref().map(|m| m.status),
                // `FileTree::build_entries` keeps the directory node at `a` when `sr.meta` holds
                // both file `a` and descendant `a/b` (with `compact_folders(false)`), so fall back
                // to `sr.meta` only on directory hits while keeping normal files and misses O(1).
                Some(_) => sr.meta.iter().find(|m| m.path == path).map(|m| m.status),
                None => None,
            })
    }

    fn on_markdown_selection_change(&mut self, sid: &str, path: &str, scroll_key: &str, selection: MarkdownSelection<'_>, tx: &mut Tx) {
        let update = match selection {
            MarkdownSelection::Cleared => crate::quote::SelectionUpdate::Cleared,
            MarkdownSelection::Dragging => crate::quote::SelectionUpdate::Dragging,
            MarkdownSelection::Selected { text, truncated, backward, ident, marks } => {
                crate::quote::SelectionUpdate::Selected { text, truncated, backward, ident, marks }
            }
        };
        crate::quote::markdown_selection_changed(self, sid, path, scroll_key, update, tx);
    }

    fn can_quote_markdown_selection(&self, sid: &str, path: &str, selected: &str) -> bool {
        crate::quote::QuoteHost::quote_session(self) == Some(sid)
            && crate::quote::QuoteHost::markdown_quote_visible(self, sid, path)
            && crate::quote::can_quote(self, selected)
    }

    fn quote_markdown_selection(&mut self, sid: &str, path: &str, selected: &str, tx: &mut Tx) {
        if self.can_quote_markdown_selection(sid, path, selected) {
            crate::quote::quote_selected_from(self, selected, crate::quote::file_source(path), false, None, tx);
        }
    }
}

fn dep_files_tree_sid(dep: &crate::plugin_host::cx::Dep) -> Option<&str> {
    match dep {
        crate::plugin_host::cx::Dep::FilesTreeView(s) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    }
}

fn is_external_tree_plugin(p: &crate::plugin_host::Plugin) -> bool {
    !(p.half.is_builtin_or_override("file") || p.half.is_builtin_or_override("review"))
}

pub(crate) fn settings_open_untracked(app: &App) -> bool {
    app.kernel.slots.try_untracked(&crate::settings::SETTINGS_SCREEN).is_some_and(|st| st.is_open())
}

fn narrow_untracked(app: &App) -> bool {
    rune::Tracked::untracked(&app.layout).narrow.is_narrow()
        && rune::Tracked::untracked(&app.fixture_run.stage).is_none()
}

pub(crate) fn sidebar_slots_visible(app: &App) -> bool {
    let layout = rune::Tracked::untracked(&app.layout);
    !settings_open_untracked(app)
        && layout.motion.target().has_sidebar()
        && !(layout.narrow.is_narrow() && rune::Tracked::untracked(&app.fixture_run.stage).is_none())
        && (*rune::Tracked::untracked(&app.sidebar_open) || app.peek_state_untracked().shown())
}

/// Returns `Some(stamp)` when any running non-`file`/non-`review` plugin records
/// `Dep::FilesTreeView` in `half.reads`, or `None` otherwise (skips hashing when none does).
pub(crate) fn plugin_files_tree_stamp(app: &App) -> Option<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher: Option<DefaultHasher> = None;
    for (_, p) in rune::Tracked::untracked(&app.plugins).running().filter(|(_, p)| is_external_tree_plugin(p)) {
        let (Ok(reads), Ok(empty), Ok(failed)) = (p.half.reads.try_borrow(), p.half.empty.try_borrow(), p.half.failed.try_borrow()) else { continue };
        for (surface, deps) in reads.iter() {
            if !deps.iter().any(|d| dep_files_tree_sid(d).is_some()) { continue; }
            let h = hasher.get_or_insert_with(DefaultHasher::new);
            let win_open = surface.strip_prefix("window:").is_some_and(|id| crate::plugin_host::aux_windows::is_open_in(app, &p.half.id, id));
            (p.half.id.as_ref(), surface.as_str(), empty.contains(surface.as_str()), failed.contains(surface.as_str()), win_open).hash(h);
            for sid in deps.iter().filter_map(dep_files_tree_sid) { sid.hash(h); }
        }
    }
    hasher.as_ref().map(Hasher::finish)
}

fn builtin_files_tree_shown_session(s: &App) -> Option<String> {
    if s.narrow() {
        if !s.narrow_view().starts_with("file") { return None; }
        let sid = s.active_session_id()?;
        let ws = s.kernel.slots.get(&FILES).sessions.get(sid);
        let side = s.kernel.slots.get(&crate::panels::SIDE);
        let has_open_file = side.sessions.get(s.panel_root(sid)).is_some_and(|st| {
            st.tab_state.tabs.all.iter().filter_map(|k| k.strip_prefix("file:")).any(|id| id != data::OPEN_TAB_ID)
        });
        let browsing = ws.is_some_and(|w| w.narrow == crate::files::narrow::NarrowFiles::Browse) || !has_open_file;
        return browsing.then(|| sid.to_owned());
    }
    let (sid, path) = s.active_file_tab()?;
    if path.is_none() { return Some(sid); }
    let pane_w = crate::plugin_host::native::sidebar::current_panel_width(s);
    s.workspace_panes.panel_sidebar.is_opened(crate::plugin_host::native::sidebar::Tree::Files, pane_w).then_some(sid)
}

fn plugin_tree_shown_session(s: &App) -> Option<String> {
    let active_sid = s.active_session_id();
    let mut found: Option<String> = None;
    visit_plugin_tree_sessions(s, None, |sid| {
        if active_sid == Some(sid) { found = Some(sid.to_owned()); return true; }
        if found.is_none() { found = Some(sid.to_owned()); }
        false
    });
    found
}

fn visit_plugin_tree_sessions(s: &App, filter: Option<&str>, mut visit: impl FnMut(&str) -> bool) -> bool {
    let plugins = rune::Tracked::untracked(&s.plugins);
    let (settings_open, sidebar_visible, narrow) = (settings_open_untracked(s), sidebar_slots_visible(s), narrow_untracked(s));
    let more_view = narrow.then(|| rune::Tracked::untracked(&s.layout).narrow.more.drawn_view()).flatten();
    let route = rune::Tracked::untracked(&s.route);
    let (on_home, on_draft, popup_open) = (matches!(route, Route::Home), matches!(route, Route::Draft(_)), rune::Tracked::untracked(&s.popup).is_open());
    let active_sid = s.active_session_id();
    let shown_sid = active_sid.and_then(|id| s.displayed_session(id));
    let panel_sid = active_sid.map(|id| s.panel_root(id));
    let shown_panel_sid = shown_sid.filter(|&id| Some(id) != active_sid).map(|id| s.panel_root(id));
    let is_active_sid = |sid: &str| active_sid == Some(sid) || shown_sid == Some(sid) || panel_sid == Some(sid) || shown_panel_sid == Some(sid);
    let active_page = settings_open.then(|| s.kernel.slots.try_untracked(&crate::settings::SETTINGS_PAGES).map(|st| &st.page)).flatten();
    for (_, p) in plugins.running().filter(|(_, p)| is_external_tree_plugin(p)) {
        let (Ok(reads), Ok(empty), Ok(failed), Ok(contribs)) = (
            p.half.reads.try_borrow(), p.half.empty.try_borrow(), p.half.failed.try_borrow(), p.half.contribs.try_borrow(),
        ) else { continue };
        for (surface, deps) in reads.iter() {
            if empty.contains(surface.as_str()) || failed.contains(surface.as_str())
                || !deps.iter().filter_map(dep_files_tree_sid).any(|sid| filter.is_none_or(|f| f == sid))
            { continue; }
            let session_active = || crate::plugin_host::native::files::surface_key_session(surface, &contribs).is_none_or(is_active_sid);
            let visible = if let Some(win_id) = surface.strip_prefix("window:") {
                crate::plugin_host::aux_windows::is_open_in(s, &p.half.id, win_id)
            } else if let Some(dlg_id) = surface.strip_prefix("dialog:") {
                plugins.dialog.as_ref().is_some_and(|d| d.plugin == p.half.id && d.id == dlg_id)
            } else if let Some(pop_id) = surface.strip_prefix("popover:").or_else(|| surface.strip_prefix("flyout:")) {
                plugins.overlay.popover_open(&p.half.id, pop_id)
            } else if let Some(pill_id) = surface.strip_prefix("pill:") {
                plugins.overlay.pill_open(&p.half.id, pill_id)
            } else if let Some(rest) = surface.strip_prefix("panel:") {
                let (core, is_mobile) = rest.strip_suffix(":mobile").map_or((rest, false), |c| (c, true));
                let mut parts = core.splitn(3, ':');
                let (spec_id, _, instance) = (parts.next().unwrap_or(""), parts.next(), parts.next().unwrap_or(""));
                let tab_key = crate::panels::panel_key(&p.half.id, if instance.is_empty() || is_mobile { spec_id } else { instance });
                !settings_open && session_active() && if is_mobile {
                    narrow && (s.narrow_view() == tab_key || more_view == Some(tab_key.as_str()))
                } else {
                    !narrow && s.side_tab_visible(&tab_key)
                }
            } else if surface.starts_with("slot:window.") {
                true
            } else if surface.starts_with("slot:sidebar.") {
                sidebar_visible
            } else if surface.starts_with("slot:composer.") {
                !settings_open && (active_sid.is_some() || on_draft)
            } else if surface.starts_with("slot:home.main:") {
                !settings_open && on_home
            } else if surface.starts_with("slot:new-session.composer.after:") {
                !settings_open && on_draft
            } else if surface.starts_with("slot:session.message.menu:") {
                popup_open && session_active()
            } else if surface.starts_with("slot:session.") || surface.starts_with("label:") || surface.starts_with("file:") || surface.starts_with("code:") {
                !settings_open && session_active()
            } else if let Some(page_id) = surface.strip_prefix("page:").or_else(|| surface.strip_prefix("page-actions:")) {
                active_page.is_some_and(|page| contribs.settings_pages.iter().any(|c| c.spec.id == page_id && match &c.spec.page {
                    Some(host) => host.as_str() == page.id(),
                    None => matches!(page, crate::settings::pages::Page::Plugin(k) if k == c.key),
                }))
            } else {
                false
            };
            if !visible { continue; }
            if let Some(want) = filter {
                if visit(want) { return true; }
            } else if deps.iter().filter_map(dep_files_tree_sid).any(&mut visit) {
                return true;
            }
        }
    }
    false
}

/// Kernel feature registration for the Files panel engine.
pub struct FilesFeature;

impl Feature<App> for FilesFeature {
    fn id(&self) -> &'static str {
        "feature.files"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&split::WORKSPACE_CODE_SPLIT);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        builder.register_slot(&FILES);
        builder.register_slot(&pdf::PDF_PREVIEWS);
        builder.register_slot(&html_preview::HTML_PREVIEWS);
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.files.video")
                .with_render(crate::overlays::layer::MEDIA_LIGHTBOX, |s, cx| {
                    split::ready_module(s).map_or_else(Vec::new, |m| {
                        (m.render_video_overlay)(s, &crate::palette::pal(s.dark(cx)), cx)
                    })
                })
                .above("overlay.tool_details")
                .with_key(|s, ev, tx| split::ready_module(s).is_some_and(|m| (m.key_video_overlay)(s, ev, tx))),
        );
        builder.add_setup("files.split_waker", |s, w| {
            rune::split::set_stale_build_waker(w.clone());
            s.kernel.slots.get_or_default_mut_untracked(&split::WORKSPACE_CODE_SPLIT).set_waker(w.clone());
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            split::init_eager(s, w);
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            let _ = w;
        });
        // Precaution: reads `active_session_id()`, which `jobs.poll` closures may mutate.
        builder
            .schedule(crate::tick::stage::INGEST_PAGES, "files.reply_links", |s, _, tx| {
                split::ready_module(s).is_some_and(|m| (m.poll_reply_links)(s, tx))
            })
            .after("jobs.poll");
        builder
            .schedule(crate::tick::stage::REACT_PANELS, "files.split", |s, _, tx| {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
                let changed = split::poll(s, tx);
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
                changed
            })
            .after("panels.poll");
        // Known/precaution: `files.poll` (`finish_file_link`) can open a side tab mutating
        // `panels::SIDE`, while `review.poll` reads `side_open()` (`should_refresh_on_poll`).
        builder
            .schedule(crate::tick::stage::REACT_PANELS, "files.poll", |s, _, tx| {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                crate::surfaces::code_view::install_workspace_code_unicode_when_loaded();
                crate::plugin_host::native::files::poll(s, tx)
            })
            .after("review.poll");
    }
}
