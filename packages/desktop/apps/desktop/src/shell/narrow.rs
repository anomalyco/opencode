//! Desktop host adapter for `opencode-feature-narrow` (`features/narrow`).
//!
//! `BREAKPOINT`, `CONVERSATION`, `is_narrow_viewport`, `Narrow` state (held on `App::layout.narrow`),
//! `NarrowFeature::register`, and `O(1)` `!s.narrow()` fast paths stay eager on `main.wasm`. On
//! split `wasm32` builds (`all(target_arch = "wasm32", rune_wasm_split)`), `opencode-feature-narrow`
//! views, handlers, and the `<App as NarrowHost>` vtable sit behind `#[rune::split("narrow")]` in
//! [`split`] so desktop-width browser tabs never download mobile narrow chrome.

// `deny` instead of `forbid`: `split` expands `#[rune::split]` with `#[allow(unsafe_code)]` under
// `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split;

use std::fmt::Write;

pub use opencode_feature_narrow::{
    BREAKPOINT, CONVERSATION, MoreEvent, Narrow, NarrowHost, TabsEvent, is_narrow_viewport,
    machine,
};
use opencode_feature_narrow::{Kind, NarrowChrome, NarrowTab, NarrowTabStatus, NarrowView};
use opencode_kernel::{Feature, KernelBuilder};
use opencode_kit::servers::ServerKey;
use opencode_plugin_spec::PanelMobileKind;
use rune::{Cx, El, KeyEvent, PointerPress, Tx};
use session_view::palette::Pal;

use crate::servers::runtime::{active, same_peer_key};
use crate::{App, Route};

fn draft_or_tab_status(s: &App, t: &crate::tabs::Tab) -> Option<NarrowTabStatus> {
    if t.is_draft() {
        if same_peer_key(&t.server, active(s)) {
            s.tab_status(&t.id)
        } else {
            s.checkout.snap(&t.server, &t.id)
        }
    } else {
        s.tab_status_of(t)
    }
}

fn make_narrow_tab(s: &App, t: &crate::tabs::Tab, current: Option<&str>) -> NarrowTab {
    let title = crate::view::tab_strip::face(s, t).title;
    let mark = draft_or_tab_status(s, t);
    let active = current == Some(t.uid_str());
    let has_draft = !t.is_draft() && crate::view::sidebar::pins::session_has_draft(s, &t.server, &t.id, active);
    let pinned = !t.is_draft() && crate::tabs::pins::holds(s, t);
    NarrowTab {
        uid: t.uid(),
        title,
        is_draft: t.is_draft(),
        has_draft,
        pinned,
        status: mark,
    }
}

/// Open strip tab indices paired with their pinned flag in exact narrow-drawer order:
/// visible pinned open tabs first (in `pins::visible_uids` order), then any remaining open pinned
/// tabs (such as those inside folded pin groups), then unpinned open tabs in strip order.
/// Excludes closed pinned sessions so keyboard navigation matches the visible drawer 1:1.
pub(crate) fn ordered_open_tabs(s: &App) -> Vec<(usize, bool)> {
    let open: Vec<usize> = (0..s.tabs.len())
        .filter(|&i| s.tab_in_strip(&s.tabs[i]))
        .collect();
    let mut out = Vec::with_capacity(open.len());
    let mut placed = vec![false; open.len()];
    for uid in crate::tabs::pins::visible_uids(s) {
        if let Some((pos, &idx)) = open
            .iter()
            .enumerate()
            .find(|&(pos, &idx)| !placed[pos] && s.tabs[idx].uid_eq(&uid))
        {
            placed[pos] = true;
            out.push((idx, true));
        }
    }
    for (pos, &idx) in open.iter().enumerate() {
        let t = &s.tabs[idx];
        if !placed[pos] && !t.is_draft() && crate::tabs::pins::holds(s, t) {
            placed[pos] = true;
            out.push((idx, true));
        }
    }
    for (pos, &idx) in open.iter().enumerate() {
        if !placed[pos] {
            out.push((idx, false));
        }
    }
    out
}

/// Top-to-bottom visible tab UIDs for `NavSurface::Narrow`, matching `ordered_open_tabs` 1:1.
pub(crate) fn nav_order(s: &App) -> Vec<String> {
    ordered_open_tabs(s)
        .into_iter()
        .map(|(idx, _)| s.tabs[idx].uid())
        .collect()
}

/// Collapses `wasm32` aliases of the sidecar peer onto [`ServerKey::SIDECAR`] so `write_route_key`
/// stays identical across equivalent sidecar aliases without closing drawers.
fn canonical_route_server(key: &ServerKey) -> &str {
    #[cfg(target_arch = "wasm32")]
    if !key.is_sidecar() && same_peer_key(key, &ServerKey::sidecar()) {
        return ServerKey::SIDECAR;
    }
    key.as_str()
}

impl NarrowHost for App {
    fn narrow_state(&self) -> &Narrow {
        &self.layout.narrow
    }

    fn narrow_state_mut(&mut self) -> &mut Narrow {
        &mut self.layout.narrow
    }

    fn stage_active(&self) -> bool {
        self.fixture_run.stage.is_some()
    }

    fn layout_has_sidebar(&self) -> bool {
        self.tab_layout().has_sidebar()
    }

    fn settings_open(&self) -> bool {
        App::settings_open(self)
    }

    fn home_shown(&self) -> bool {
        App::home_shown(self)
    }

    fn active_server_key(&self) -> String {
        active(self).as_str().to_owned()
    }

    fn same_server_key(&self, a: &str, b: &str) -> bool {
        a == b || same_peer_key(&ServerKey::new(a), &ServerKey::new(b))
    }

    fn write_route_key(&self, out: &mut String) {
        let srv = canonical_route_server(self.checkout.active_untracked());
        match rune::Tracked::untracked(&self.route) {
            Route::Home => write!(out, "{}:{}:h", srv.len(), srv),
            Route::Automations => write!(out, "{}:{}:a", srv.len(), srv),
            Route::Draft(id) => write!(out, "{}:{}:d:{id}", srv.len(), srv),
            Route::Session { server, id } => {
                let rsrv = canonical_route_server(server);
                write!(out, "{}:{}:s:{}:{}:{id}", srv.len(), srv, rsrv.len(), rsrv)
            }
        }
        .ok();
    }

    fn chrome(&self) -> NarrowChrome {
        let c = crate::view::chrome();
        NarrowChrome { hairline: c.hairline, bottom: c.bottom }
    }

    fn current_tab_uid(&self) -> Option<String> {
        self.current_tab()
    }

    fn tab_count(&self) -> usize {
        self.tabs.iter().filter(|t| self.tab_in_strip(t)).count()
    }

    fn narrow_tab(&self, uid: &str) -> Option<NarrowTab> {
        let current = if self.settings_open() { None } else { self.current_tab_str() };
        self.tab(uid).map(|t| make_narrow_tab(self, t, current))
    }

    fn pin_icon(&self) -> Option<&'static rune::Icon> {
        Some(&crate::shell::navigation::row_actions::PIN)
    }

    fn narrow_tabs(&self) -> Vec<NarrowTab> {
        let current = if self.settings_open() {
            None
        } else {
            self.current_tab_str()
        };
        ordered_open_tabs(self)
            .into_iter()
            .map(|(idx, pinned)| {
                let mut tab = make_narrow_tab(self, &self.tabs[idx], current);
                tab.pinned = pinned;
                tab
            })
            .collect()
    }

    fn tab_avatar(&self, p: &Pal, uid: &str) -> El {
        let Some(t) = self.tab(uid) else { return rune::el() };
        let face = crate::view::tab_strip::face(self, t);
        crate::icons::badge(self, p, face.project, &crate::view::project_or_dir(face.project, face.dir))
    }

    fn narrow_tab_with_avatar(&self, p: &Pal, uid: &str) -> Option<(NarrowTab, Option<El>)> {
        let t = self.tab(uid)?;
        let face = crate::view::tab_strip::face(self, t);
        let mark = draft_or_tab_status(self, t);
        let avatar = (!t.is_draft()).then(|| {
            crate::icons::badge(self, p, face.project, &crate::view::project_or_dir(face.project, face.dir))
        });
        let active = !self.settings_open() && self.current_tab_str() == Some(t.uid_str());
        let has_draft = !t.is_draft() && crate::view::sidebar::pins::session_has_draft(self, &t.server, &t.id, active);
        let pinned = !t.is_draft() && crate::tabs::pins::holds(self, t);
        let tab = NarrowTab {
            uid: t.uid(),
            title: face.title,
            is_draft: t.is_draft(),
            has_draft,
            pinned,
            status: mark,
        };
        Some((tab, avatar))
    }

    fn narrow_views(&self) -> Vec<NarrowView> {
        crate::plugin_host::panels::narrow_views(self)
            .into_iter()
            .map(|(id, v)| {
                let icon = {
                    let plugin = id.split_once(':').map_or("", |(p, _)| p);
                    crate::plugin_host::icons::resolve(plugin, v.icon.as_deref().unwrap_or("window-analytics"))
                };
                NarrowView {
                    id,
                    title: v.title,
                    order: v.order,
                    kind: match v.kind {
                        PanelMobileKind::Tab => Kind::Tab,
                        PanelMobileKind::Drawer => Kind::Drawer,
                        _ => Kind::Menu,
                    },
                    icon,
                }
            })
            .collect()
    }

    fn location_bar_stamp(&self, session_id: &str) -> Option<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};

        // Establish reactive subscriptions for projects, async icons, worktree inventory, and
        // location popup state without dereferencing `self.sessions` (so `SessionInfo.cost` ticks
        // never invalidate the narrow location bar or enclosing view).
        let _projects = &*self.projects;
        let _icons = &*self.appearance_state.icons;
        let _worktree = self.kernel.slots.get(&crate::new_worktree::NEW_WORKTREE);
        let popup_open = self.popup.open_at(crate::view::location::TRIGGER);
        let mut h = DefaultHasher::new();
        active(self).hash(&mut h);
        (
            session_id,
            crate::session_cost::sessions_structural_version(self),
            (rune::Tracked::id(&self.projects), rune::Tracked::version(&self.projects)),
            (
                rune::Tracked::id(&self.appearance_state.icons),
                rune::Tracked::version(&self.appearance_state.icons),
            ),
            (
                self.kernel.slots.cell_id(&crate::new_worktree::NEW_WORKTREE),
                self.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE),
            ),
            opencode_kit::model::project_sandboxes_version(),
            popup_open,
            crate::view::chrome(),
            opencode_ui::scroller::device_scale().to_bits(),
            opencode_ui::style::touch_controls(),
            opencode_i18n::locale().id(),
        )
            .hash(&mut h);
        if let Some(info) = self.session_untracked(session_id) {
            let project = self.project_for_session(info);
            let name = (!opencode_kit::path::is_scratch(&info.directory)).then(|| crate::view::project_or_dir(project, &info.directory));
            let worktree = info
                .parent
                .is_none()
                .then(|| crate::view::location::worktree_name(self, project, &info.directory))
                .flatten();
            (
                true,
                info.directory.as_str(),
                info.parent.is_some(),
                info.project.as_str(),
                project.map(|pr| {
                    (
                        pr.id.as_str(),
                        pr.name.as_str(),
                        pr.directory.as_str(),
                        pr.icon.url.as_str(),
                        pr.icon.override_url.as_str(),
                        pr.icon.color.as_str(),
                    )
                }),
                name.as_deref(),
                worktree.as_deref(),
            )
                .hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        Some(h.finish())
    }

    fn location_trigger(&self, p: &Pal, session_id: &str) -> Option<El> {
        let info = self.session_untracked(session_id)?;
        let project = self.project_for_session(info);
        let name = (!opencode_kit::path::is_scratch(&info.directory)).then(|| crate::view::project_or_dir(project, &info.directory));
        let worktree = info
            .parent
            .is_none()
            .then(|| crate::view::location::worktree_name(self, project, &info.directory))
            .flatten();
        let collapse = if info.parent.is_some() { 2 } else { 0 };
        Some(crate::view::location::trigger(self, p, project, name.as_deref(), worktree.as_deref(), collapse, false))
    }

    fn render_narrow_panel(
        &self,
        p: &Pal,
        session_id: &str,
        view: &str,
        view_title: Option<&str>,
        size: (f32, f32),
    ) -> El {
        let Some(reg) = self.resolve_side_region() else { return rune::el() };
        let fallback;
        let plugin_tab = crate::panels::split_panel_key(view).and_then(|(plugin, tab)| {
            let title = view_title?;
            let provider = self.find_panel(plugin)?;
            Some((provider, crate::panels::PanelTabDesc::new(tab, title)))
        });
        let (provider, tab) = match plugin_tab {
            Some((provider, tab)) => {
                fallback = tab;
                (provider, &fallback)
            }
            None => {
                let stored = self.kernel.slots.get(&crate::panels::SIDE).sessions.get(self.panel_root(session_id)).map(|st| &st.tab_state.tabs);
                // `{view}:` prefix test without allocating the prefix or cloning the key.
                let active = stored.and_then(|t| t.active.as_deref()).filter(|k| k.strip_prefix(view).is_some_and(|rest| rest.starts_with(':')));
                match active
                    .and_then(|k| reg.entry(k))
                    .or_else(|| reg.entries.iter().find(|e| e.plugin == view && !e.tab.hidden))
                {
                    Some(e) => (e.provider, &e.tab),
                    None => {
                        let Some(provider) = self.find_panel(view) else { return rune::el() };
                        fallback = crate::panels::PanelTabDesc::new("", "");
                        (provider, &fallback)
                    }
                }
            }
        };
        let ctx = crate::panels::PanelViewCtx {
            plugin: provider.plugin,
            session_id: &reg.view_session,
            directory: &reg.directory,
            project_id: &reg.project_id,
            pane: crate::panels::SessionPane::Side,
            pane_size: size,
            env_scale: opencode_ui::scroller::device_scale(),
            tab,
            visible: true,
            focused: self.kernel.slots.get(&crate::panels::SIDE).focus.is_focused(),
            mobile: true,
        };
        provider.render(self, p, &ctx)
    }

    fn on_enter_narrow_view(&mut self, session_id: &str, view: &str, tx: &mut Tx) {
        if view != CONVERSATION && self.kernel.slots.untracked(&crate::find::FIND).input.focused {
            self.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
            tx.blur();
        }
        if let Some((plugin, _)) = crate::panels::split_panel_key(view) {
            let _running = crate::plugin_host::ensure_plugin_running(self, plugin);
        }
        if view == "terminal:main" && self.active_session_id() == Some(session_id) {
            self.first_terminal(tx);
        } else if view.starts_with("review") && self.active_session_id() == Some(session_id) {
            crate::plugin_host::native::diff::open_review(self, session_id);
        }
    }

    fn sync_narrow_review_wrap(&mut self) {
        if let Some(m) = crate::files::split::ready_module(self) {
            (m.sync_narrow_review_wrap)(self);
        }
    }

    fn open_settings(&mut self) {
        App::open_settings(self);
    }

    fn new_session(&mut self, tx: &mut Tx) {
        App::new_session(self, tx);
    }

    fn open_home(&mut self, tx: &mut Tx) {
        App::open_home(self, tx);
    }

    fn search_label(&self) -> &'static str {
        App::search_label(self)
    }

    fn open_session_search(&mut self, tx: &mut Tx) {
        App::open_session_search(self, tx);
    }

    fn select_tab(&mut self, uid: &str, tx: &mut Tx) {
        App::select_tab(self, uid, tx);
    }

    fn close_tab(&mut self, uid: &str, tx: &mut Tx) {
        App::close_tab(self, uid, tx);
    }

    fn open_tab_menu(&mut self, uid: &str, press: PointerPress, tx: &mut Tx) {
        let Some(target) = self.tab(uid).map(|t| crate::view::tab_strip::target(self, t)) else {
            return;
        };
        // The narrow tabs drawer has no inline rename field, so open the shared Rename dialog.
        crate::session_menu::open_dialog(self, target, press, tx);
    }

    fn has_more_views(&self) -> bool {
        crate::plugin_host::panels::has_more_mobile_views(self)
    }

    fn on_narrow_entered(&mut self) {
        if self.active_session_id().is_some() && !self.settings_open() {
            crate::plugin_host::panels::wake_narrow_tab_panels(self);
        }
    }

    fn on_narrow_more_open(&mut self) {
        crate::plugin_host::panels::wake_mobile_panels(self);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
fn is_narrow_untracked(s: &App) -> bool {
    rune::Tracked::untracked(&s.layout).narrow.is_narrow()
        && rune::Tracked::untracked(&s.fixture_run.stage).is_none()
}

fn narrow_view_impl(s: &App) -> &str { opencode_feature_narrow::narrow_view(s) }
fn select_narrow_view_impl(s: &mut App, session: &str, view: &str, tx: &mut Tx) { opencode_feature_narrow::select_narrow_view(s, session, view, tx); }
fn place_narrow_impl(s: &mut App, session: &str, key: &str) -> bool { opencode_feature_narrow::place_narrow(s, session, key) }
fn tabs_drawer_impl(s: &mut App, event: TabsEvent, tx: &mut Tx) { opencode_feature_narrow::tabs_drawer(s, event, tx); }
fn more_drawer_impl(s: &mut App, event: MoreEvent, tx: &mut Tx) { opencode_feature_narrow::more_drawer(s, event, tx); }
fn settle_impl(s: &mut App, tx: &mut Tx) -> bool { opencode_feature_narrow::settle(s, tx) }
fn follow_route_impl(s: &mut App, tx: &mut Tx) -> bool { opencode_feature_narrow::follow_route(s, tx) }
fn poll_impl(s: &mut App, now: f64, tx: &mut Tx) -> bool { opencode_feature_narrow::poll(s, now, tx) }
fn key_impl(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool { opencode_feature_narrow::key(s, ev, tx) }
fn sheet_layer_impl(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> { opencode_feature_narrow::sheet::layer(s, p, cx) }
fn tabs_trigger_impl(s: &App, p: &Pal) -> El { opencode_feature_narrow::tabs::trigger(s, p) }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn session_page_impl(s: &App, p: &Pal, id: &str, conversation: &mut dyn FnMut() -> Option<El>) -> El {
    opencode_feature_narrow::session::page(s, p, id, || conversation().unwrap_or_else(rune::el))
}

/// The window is below Desktop's 768 px breakpoint (and no Storybook stage covers it).
#[inline]
pub fn narrow(s: &App) -> bool {
    s.layout.narrow.is_narrow() && s.fixture_run.stage.is_none()
}

/// The side-tabs or inbox sidebar shows: its layout has one, and the window is wide.
#[inline]
pub fn shows_sidebar(s: &App) -> bool {
    s.tab_layout().has_sidebar() && !narrow(s)
}

/// The timeline's column in a narrow window: edge to edge, 1 px in from each side, less `px-4`.
#[inline]
pub fn content_width(s: &App) -> Option<f32> {
    narrow(s).then(|| (s.layout.narrow.width() - 2.0 - 32.0).max(0.0))
}

/// The view the routed session shows in a narrow window (`"session"` or a panel's plugin).
pub fn narrow_view(s: &App) -> &str {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { narrow_view_impl(s) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(s) {
            return (m.narrow_view)(s);
        }
        // Keep the tracked read on `s.layout` while unloaded; `view` stays `Conversation` until
        // the split chunk loads and steps the machine.
        let _view = &s.layout.narrow.view;
        CONVERSATION
    }
}

/// Hands the drawers the crossings the view measured. True when anything changed.
pub fn settle(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { settle_impl(s, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(s) {
            return (m.settle)(s, tx);
        }
        if is_narrow_untracked(s) {
            return split::drive(s, tx);
        }
        split::on_wide(s, tx);
        false
    }
}

/// Delivers a route change with the navigation that caused it.
pub fn follow_route(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { follow_route_impl(s, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(s) {
            return (m.follow_route)(s, tx);
        }
        split::follow_route(s, tx)
    }
}

/// Runs the narrow machines' clocks and catches routes set outside session navigation.
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { poll_impl(s, now, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(s) {
            return (m.poll)(s, now, tx);
        }
        if is_narrow_untracked(s) {
            return split::drive(s, tx);
        }
        split::on_wide(s, tx);
        false
    }
}

/// Escape closes an open narrow drawer.
pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { key_impl(s, ev, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(s) {
            return (m.key)(s, ev, tx);
        }
        split::key(s, ev)
    }
}

/// Narrow session page switcher and active view wrapper.
pub mod session {
    use rune::El;
    use session_view::palette::Pal;

    use crate::App;

    pub fn page(s: &App, p: &Pal, id: &str, conversation: impl FnOnce() -> El) -> El {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_narrow::session::page(s, p, id, conversation) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = super::split::ready_tracked(s) {
                let mut once = Some(conversation);
                let mut call = || {
                    let build = once.take()?;
                    Some(build())
                };
                return (m.session_page)(s, p, id, &mut call);
            }
            super::split::render_session_page(s, p, conversation)
        }
    }
}

/// Narrow titlebar tabs trigger.
pub mod tabs {
    use rune::El;
    use session_view::palette::Pal;

    use crate::App;

    pub fn trigger(s: &App, p: &Pal) -> El {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { super::tabs_trigger_impl(s, p) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = super::split::ready_tracked(s) {
                return (m.tabs_trigger)(s, p);
            }
            super::split::render_tabs_trigger(s, p)
        }
    }
}

/// Narrow draggable drawer overlay layer.
pub mod sheet {
    use rune::{Cx, El};
    use session_view::palette::Pal;

    use crate::App;

    pub fn layer(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { super::sheet_layer_impl(s, p, cx) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = super::split::ready_tracked(s) {
                return (m.sheet_layer)(s, p, cx);
            }
            super::split::render_sheet_layer(s)
        }
    }
}

impl App {
    pub fn narrow(&self) -> bool {
        narrow(self)
    }

    pub fn shows_sidebar(&self) -> bool {
        shows_sidebar(self)
    }

    pub fn narrow_view(&self) -> &str {
        narrow_view(self)
    }

    pub fn select_narrow_view(&mut self, session: &str, view: &str, tx: &mut Tx) {
        if view != CONVERSATION && self.kernel.slots.untracked(&crate::find::FIND).input.focused {
            self.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
            tx.blur();
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        select_narrow_view_impl(self, session, view, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.select_narrow_view)(self, session, view, tx);
        } else {
            split::enqueue_select_view(self, session, view, tx);
        }
    }

    pub fn place_narrow(&mut self, session: &str, key: &str, was: (crate::panels::state::Visibility, bool)) -> bool {
        if !narrow(self) {
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        let placed = place_narrow_impl(self, session, key);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let placed = if let Some(m) = split::ready_module(self) {
            (m.place_narrow)(self, session, key)
        } else {
            split::enqueue_place_narrow(self, session, key);
            true
        };
        if placed {
            if self.narrow_view() != CONVERSATION
                && self.kernel.slots.untracked(&crate::find::FIND).input.focused
            {
                self.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
            }
            let st = self.session_side_mut(session);
            (st.visibility, st.bottom_open) = was;
            return true;
        }
        false
    }

    pub fn tabs_drawer(&mut self, event: TabsEvent, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        tabs_drawer_impl(self, event, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.tabs_drawer)(self, event, tx);
        } else {
            split::enqueue_tabs(self, event, tx);
        }
    }

    pub fn more_drawer(&mut self, event: MoreEvent, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        more_drawer_impl(self, event, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.more_drawer)(self, event, tx);
        } else {
            split::enqueue_more(self, event, tx);
        }
    }
}

/// Kernel feature registration for narrow-window layout and drawers.
pub struct NarrowFeature;

impl Feature<App> for NarrowFeature {
    fn id(&self) -> &'static str {
        "feature.narrow"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            builder.add_setup("narrow.waker", split::setup_waker);
            builder.add_close("narrow.close", split::on_close);
        }
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("narrow.sheet")
                .with_is_open(|s| crate::narrow::narrow(s))
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    sheet::layer(s, p, cx)
                })
                // Visually at the bottom (SURFACE_POPOVER), kept in `key_band::POPUP` after
                // `overlay.popup` and ahead of `key_band::MODAL` to preserve existing key
                // precedence (flagged for review).
                // Yield Escape to modals (such as the Rename or Delete dialog) stacked above the drawer.
                .with_key_in(crate::overlays::key_band::POPUP, |s, ev, tx| {
                    !crate::popup::modal_open_below_popup(s) && key(s, ev, tx)
                })
                .after_key("overlay.popup"),
        );
        // Precaution: layout and narrow machines coordinate sidebar/tab layout transitions.
        builder
            .schedule(crate::tick::stage::REACT_SHELL, "narrow.poll", |s, now, tx| poll(s, now, tx))
            .after("layout_state.poll");
    }
}
