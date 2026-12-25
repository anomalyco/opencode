//! Desktop host adapter for `opencode-feature-panels` (`features/panels`).

mod dispatch;
mod fast_keys;
mod focus;
mod root_cache;
mod tabs_stamp;
pub(crate) use focus::{
    blur_side_focus, disarm_close_guard, hydrate_reopened_split_review, on_window_press,
    sync_main_focus,
};
pub(crate) use root_cache::{PANEL_ROOT_CACHE, trim_panel_root_cache};

pub use opencode_feature_panels::*;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, Slot};
use opencode_ui::keymap::{Bind, Chord};
use rune::{Drag, El, Ime, KeyEvent, Tx};
use session_view::palette::Pal;

use crate::{App, Route};

pub(crate) static SIDE: Slot<SideState> = Slot::new();



/// Untracked O(1) verification that `App::poll_plugins`'s cached `watched_stamp` still equals
/// `expected` (covering projects, review state, server links, sessions, permissions, theme, etc.)
/// without recomputing the full watched hash.
pub(crate) fn plugin_watched_stamp_matches(app: &App, expected: u64) -> bool {
    if crate::plugin_host::runtime::lifecycle::running_vm_count(app) == 0 {
        return expected == 0;
    }
    let Some(slot) = app.kernel.slots.try_untracked(&fast_keys::PLUGIN_WATCHED_STAMP) else {
        return false;
    };
    let Some(prev) = slot.0.get() else {
        return false;
    };
    prev.base == expected
        && fast_keys::capture_watched_fast_key(app, prev.signal_mask) == prev.fast_key
}

/// Non-resize structural version of `SIDE`: advances on every non-resize `get_mut(&SIDE)`
/// call and stays constant across pure width/height `step_resize_drag` frames.
#[inline]
pub(crate) fn structural_version(app: &App) -> (u64, u64) {
    let slots = &app.kernel.slots;
    (
        slots.cell_id(&SIDE),
        slots
            .version(&SIDE)
            .wrapping_sub(slots.untracked(&SIDE).resize_only_bumps()),
    )
}

#[derive(Clone, Copy)]
enum PollSurfaces {
    Off,
    Empty,
    Ready((u64, u64), u64),
}
thread_local! {
    static POLL_SURFACES: std::cell::Cell<PollSurfaces> = const { std::cell::Cell::new(PollSurfaces::Off) };
}

impl PanelsHost for App {
    crate::kernel::impl_app_slot_methods!(SIDE => get: side, untracked: side_untracked, mut: side_mut -> SideState);
    crate::kernel::delegate_app_host_methods!(
        settings_open,
        narrow,
        stage_active,
        knobs,
        composer_focused,
        set_composer_focused,
    );
    crate::kernel::forward_app_methods! {
        fn sidebar_shown_w(&self) -> f32;
        fn place_narrow(&mut self, session_id: &str, key: &str, was: (Visibility, bool)) -> bool;
        fn browser_tab_external_url(&self, id: u64) -> Option<String>;
        fn open_browser_tab_externally(&mut self, id: u64, tx: &mut Tx);
        fn side_tab_on_active_server(&self, key: &str) -> bool;
    }
    crate::kernel::forward_self_to!(crate::keymap =>
        fn command_chord(&self, id: &str) -> Option<Chord> = command_chord;
        fn command_strokes(&self, id: &str) -> Vec<Chord> = command_strokes;
    );
    crate::kernel::forward_self_to!(dispatch =>
        fn panel_providers(&self) -> Vec<PanelRegistration> = providers;
        fn panel_list(&self, ctx: &PanelSessionCtx<'_>) -> Vec<PanelTabDesc> = list;
        fn panel_render(&self, p: &Pal, ctx: &PanelViewCtx<'_>) -> El = render;
        fn panel_is_wide(&self, plugin: &str) -> bool = wide;
        fn panel_launchers(&self, ctx: &PanelSessionCtx<'_>) -> Vec<PanelLauncherDesc> = launchers;
        fn panel_closed(&mut self, plugin: &str, session: &str, tab: &str, tx: &mut Tx) = closed;
        fn panel_closed_info(&self, plugin: &str, session: &str, tab: &PanelTabDesc) -> ClosedTabInfo = closed_info;
        fn panel_restore(&mut self, plugin: &str, session: &str, tab: &str, data: Option<&str>, tx: &mut Tx) -> bool = restore;
        fn panel_home_pane(&self, plugin: &str) -> Option<SessionPane> = home_pane;
    );
    crate::kernel::forward_self_to!(crate::plugin_host::panels =>
        fn open_panel_entry(&mut self, plugin: &str, id: &str, pane: SessionPane, tx: &mut Tx) = open_entry;
        fn hover_panel_entry(&mut self, plugin: &str, id: &str, tx: &mut Tx) = hover_entry;
        fn panel_tab_lead(&self, p: &Pal, plugin: &str, tab: &PanelTabDesc, selected: bool) -> Option<El> = tab_lead;
        fn panel_tab_lead_stamp(&self, p: &Pal, plugin: &str, tab: &PanelTabDesc, selected: bool) -> Option<u64> = tab_lead_stamp;
    );
    crate::kernel::forward_self_to!(crate::plugin_host::native =>
        fn handle_panel_ime(&mut self, ime: &Ime) -> bool = on_ime;
        fn handle_panel_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool = on_key;
    );

    fn panel_focused(&mut self, plugin: &str, session: &str, tab: &str, restored: bool) {
        focus::on_panel_focused(self, plugin, session, tab, restored);
    }

    fn session_directory(&self, sid: &str) -> Option<&str> {
        self.session_untracked(sid).map(|s| s.directory.as_str())
    }

    fn session_project_id_str(&self, sid: &str) -> Option<&str> {
        let info = self.session_untracked(sid)?;
        self.project_for_session(info)
            .map(|p| p.id.as_str())
            .filter(|id| !id.is_empty())
            .or_else(|| {
                (!info.project.is_empty() && info.project != "global")
                    .then_some(info.project.as_str())
            })
    }

    fn session_has_header(&self, sid: &str) -> bool {
        crate::session_state::view(self, sid) == crate::session_state::View::Session
    }

    fn sidebar_resizing(&self) -> bool {
        let dragging = matches!(
            rune::Tracked::untracked(&self.gestures.sidebar_drag),
            crate::view::sidebar::Resize::Dragging(_)
        );
        if dragging {
            let _ = &*self.gestures.sidebar_drag;
        }
        dragging
    }

    fn sidebar_flying(&self) -> bool {
        crate::view::sidebar::docked_flight(self)
    }

    fn needs_drag_bucket_commits(&self, pane: SessionPane) -> bool {
        crate::plugin_host::ui::panels::needs_drag_bucket_commits(self, pane)
    }

    fn shared_side_panel(&self) -> bool {
        self.settings.shared_side_panel
    }

    fn panel_chrome(&self) -> PanelChrome {
        let c = crate::view::chrome();
        let focused = crate::shell::focus_mode::is_active(self);
        let lead_inset = if focused && c.sidebar_header() {
            let open = *self.sidebar_open;
            let ts = c.toggle_space(open || !self.shows_sidebar());
            if ts > 0.0 { ts + 4.0 } else if !self.shows_sidebar() && c.lights_end > 0.0 { c.lights_end } else { 0.0 }
        } else {
            0.0
        };
        let mut h = DefaultHasher::new();
        (c.lights_end.to_bits(), c.row_h.to_bits(), c.row_pad.to_bits(), c.caption_w.to_bits(), c.hairline.to_bits(), std::mem::discriminant(&c.layout), c.narrow, c.bottom, lead_inset.to_bits(), focused).hash(&mut h);
        PanelChrome { top: c.top(), foot: c.foot(), lead_inset, stamp: h.finish() }
    }

    fn timeline_hidden(&self) -> bool {
        crate::shell::focus_mode::is_active(self)
    }

    fn on_side_toggle(&mut self, tx: &mut Tx) -> bool {
        crate::shell::focus_mode::cycle_panel_layout(self, tx);
        true
    }

    fn browser_bar_auto_hide(&self, pane: SessionPane, tab_id: &str) -> bool {
        pane == SessionPane::Side && crate::shell::focus_mode::browser_bar_auto_hide(self, tab_id)
    }

    fn browser_bar_shown(&self, pane: SessionPane) -> bool {
        pane != SessionPane::Side || crate::shell::focus_mode::browser_bar_shown(self)
    }

    fn on_browser_pane_pointer(&mut self, y: f32, tab_bar_h: f32, tx: &mut Tx) {
        crate::shell::focus_mode::on_browser_pane_pointer(self, y, tab_bar_h, tx);
    }

    fn on_browser_pane_leave(&mut self, tx: &mut Tx) {
        crate::shell::focus_mode::on_browser_pane_leave(self, tx);
    }

    fn panel_header_window_drag(&self) -> bool {
        crate::view::chrome().sidebar_header()
    }

    fn composer_focused_untracked(&self) -> bool {
        rune::Tracked::untracked(&self.composer).focused
    }

    fn narrow_panel_ime_active(&self) -> bool {
        if self.fixture_run.stage.is_some()
            || self
                .kernel
                .slots
                .try_untracked(&crate::settings::SETTINGS_SCREEN)
                .is_some_and(|screen| screen.is_open())
        {
            return false;
        }
        let narrow = &rune::Tracked::untracked(&self.layout).narrow;
        if !narrow.is_narrow() || narrow.tabs.is_open() || narrow.more.is_open() {
            return false;
        }
        let sid = match rune::Tracked::untracked(&self.route) {
            Route::Session { id, .. } => Some(id.as_str()),
            _ => None,
        };
        narrow.view.shown(sid) != crate::narrow::CONVERSATION
    }

    fn popup_holds_focus(&self) -> bool {
        self.popup.holds_focus()
    }

    fn plugin_field_focused(&self, plugin: &str) -> bool {
        crate::plugin_host::editors::plugin_focused(self, plugin)
    }

    fn blur_panel_fields(&mut self) {
        crate::plugin_host::blur_fields(self);
    }

    fn plugin_surfaces_version(&self) -> u64 {
        if let PollSurfaces::Ready(ver, sv) = POLL_SURFACES.get() {
            POLL_SURFACES.set(PollSurfaces::Empty);
            if ver
                == (
                    self.kernel.slots.cell_id(&SIDE),
                    self.kernel.slots.version(&SIDE),
                )
            {
                return sv ^ crate::surfaces::mcp_apps::panel_version(self).rotate_left(29);
            }
        }
        crate::plugin_host::surfaces_version(self)
            ^ crate::surfaces::mcp_apps::panel_version(self).rotate_left(29)
    }

    fn plugin_tooltip_version(&self) -> u64 {
        crate::plugin_host::ui::tooltip::slot_version_any(
            self,
            &["panel:", "slot:session.panel.", "file:", "label:"],
        )
    }

    fn panel_tabs_stamp(&self) -> u64 { tabs_stamp::panel_tabs_stamp(self) }
    fn panel_end_slots_version(&self) -> u64 { crate::plugin_host::panel_end_slots_version(self) }
    fn panel_end_slots(&self, p: &Pal, sid: &str, pane: SessionPane) -> Vec<El> {
        crate::plugin_host::panel_end_slots(self, p, sid, pane)
    }
    fn panel_new_slots(&self, p: &Pal, sid: &str, pane: SessionPane, w: f32) -> Vec<El> { crate::plugin_host::panel_new_slots(self, p, sid, pane, w) }
    fn panel_new_list_slots(&self, p: &Pal, sid: &str, pane: SessionPane, w: f32) -> Vec<El> { crate::plugin_host::panel_new_list_slots(self, p, sid, pane, w) }

    fn ensure_panel_plugin(&mut self, plugin: &str) {
        if plugin == crate::surfaces::mcp_apps::PLUGIN {
            return;
        }
        crate::plugin_host::ensure_plugin_running(self, plugin);
    }

    fn panel_tab_extra_w(&self, plugin: &str, tab: &PanelTabDesc) -> f32 {
        #[cfg(not(target_arch = "wasm32"))]
        if plugin == crate::surfaces::browser::PLUGIN
            && tab
                .id
                .parse::<u64>()
                .ok()
                .is_some_and(|id| self.browser_tab_asking(id) || self.browser_tab_unseen(id))
        {
            return 12.0;
        }
        let _ = (plugin, tab);
        0.0
    }

    fn wake_panel_launchers(&mut self) -> bool {
        crate::plugin_host::dormant::wake_launchers(self)
    }

    fn wake_pane_plugins(&mut self, session_id: &str, bottom: bool) {
        focus::note_side_reopening(self, bottom);
        crate::plugin_host::dormant::wake_for_pane(self, session_id, bottom);
    }

    fn handle_panel_command_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        crate::plugin_host::commands::panel_key(self, ev, tx)
    }

    fn on_side_tab_selected(&mut self, key: &str) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(tid) = key.strip_prefix("browser:").and_then(|s| s.parse::<u64>().ok()) {
            crate::surfaces::browser::rpc::on_user_selected_tab(self, tid);
        }
        if !key.starts_with("file:") {
            crate::files::split::cancel_file_opens(self, None);
            if let Some(m) = crate::files::split::ready_module(self) { let _ = (m.blur_files_filter)(self); }
        }
        if key != crate::review::REVIEW_KEY { crate::files::split::cancel_review_opens(self); }
        if !key.starts_with("terminal:") { crate::terminal::split::cancel_pending_opens(self, "Switched away from terminal"); }
    }

    fn on_side_tab_closing(&mut self, session_id: &str, key: &str, pane: crate::panels::SessionPane, tx: &mut Tx) {
        if let Some(tid) = key.strip_prefix("browser:").and_then(|s| s.parse::<u64>().ok()) {
            self.note_closing_browser_tab_viewport(pane, tid);
        }
        let root = self.panel_root(session_id).to_owned();
        let targets = [Some(session_id), (root != session_id).then_some(root.as_str())];
        if let Some(tid) = key.strip_prefix("terminal:") {
            crate::terminal::split::on_tab_closing(self, session_id, tid);
        } else if key == crate::files::data::OPEN_TAB_KEY {
            crate::files::split::cancel_file_opens(self, None);
        }
        if let Some(path) = key.strip_prefix("file:").and_then(crate::files::data::file_tab_path) {
            crate::files::split::cancel_file_opens(self, Some(&path));
            if let Some(m) = crate::files::split::ready_module(self) {
                for sid in targets.into_iter().flatten() { (m.close_file_tab)(self, sid, &path); }
            }
            crate::shell::memory_reclaim::on_heavy_view_closed(self, tx);
            return;
        }
        if key == crate::review::REVIEW_KEY {
            crate::files::split::cancel_review_opens(self);
            for sid in targets.into_iter().flatten() {
                crate::shell::memory_reclaim::on_review_closed(self, sid, tx);
            }
            return;
        }
        tx.request_cold_trim();
    }

    fn pose_chrome_stamp(&self) -> u64 {
        crate::surfaces::files::pose_chrome_stamp(self)
    }

    fn pane_pose_bottom_corners(
        &self,
        session_id: &str,
        tab_key: &str,
        pane_w: f32,
    ) -> Option<[f32; 2]> {
        crate::surfaces::files::pane_pose_bottom_corners(self, session_id, tab_key, pane_w)
    }

    fn on_side_visibility_changed(&mut self, tx: &mut Tx) {
        if !self.side_open() { crate::shell::focus_mode::on_side_closed(self, tx); crate::files::split::cancel_review_opens(self); crate::files::split::cancel_file_opens(self, None); }
        if !self.side_open() && !self.bottom_open() { crate::terminal::split::cancel_pending_opens(self, "Terminal panel hidden"); }
        self.sync_visible_browser_tabs();
        trim_panel_root_cache(self, false);
        crate::shell::memory_reclaim::on_panel_visibility_changed(self, tx);
        focus::hydrate_reopened_split_review(self);
    }
}

macro_rules! fwd_panels {
    () => {};
    ($vis:vis fn $name:ident(&self $(, $arg:ident: $ty:ty)* $(,)?) -> $ret:ty; $($rest:tt)*) => {
        $vis fn $name(&self $(, $arg: $ty)*) -> $ret { $name(self $(, $arg)*) }
        fwd_panels!($($rest)*);
    };
    ($vis:vis fn $name:ident(&mut self $(, $arg:ident: $ty:ty)* $(,)?) -> $ret:ty; $($rest:tt)*) => {
        $vis fn $name(&mut self $(, $arg: $ty)*) -> $ret { $name(self $(, $arg)*) }
        fwd_panels!($($rest)*);
    };
    ($vis:vis fn $name:ident(&mut self $(, $arg:ident: $ty:ty)* $(,)?); $($rest:tt)*) => {
        $vis fn $name(&mut self $(, $arg: $ty)*) { $name(self $(, $arg)*); }
        fwd_panels!($($rest)*);
    };
    ($vis:vis fn $name:ident(&self $(, $arg:ident: $ty:ty)* $(,)?) -> $ret:ty = $mod:ident; $($rest:tt)*) => {
        $vis fn $name(&self $(, $arg: $ty)*) -> $ret { $mod::$name(self $(, $arg)*) }
        fwd_panels!($($rest)*);
    };
    ($vis:vis fn $name:ident(&mut self $(, $arg:ident: $ty:ty)* $(,)?) = $mod:ident; $($rest:tt)*) => {
        $vis fn $name(&mut self $(, $arg: $ty)*) { $mod::$name(self $(, $arg)*); }
        fwd_panels!($($rest)*);
    };
}

impl App {
    fwd_panels! {
        pub fn all_panels(&self) -> Vec<PanelRegistration>;
        pub fn find_panel(&self, plugin: &str) -> Option<PanelRegistration>;
    }

    pub fn active_session_id(&self) -> Option<&str> {
        match &*self.route {
            Route::Session { id, .. } => Some(id.as_str()),
            _ => None,
        }
    }

    /// The session whose side panel strip the routed session shows: its root's when a tab holds
    /// that root, so a subagent's page shows its parent's tabs and a tab picked there is the
    /// parent's too (official `session-layout.ts` `panelKey`, opencode#65957).
    pub fn panel_session_id(&self) -> Option<&str> {
        self.active_session_id().map(|id| self.panel_root(id))
    }

    /// [`Self::panel_session_id`] for session `sid` of the server the window works against
    /// (official `host-apis.tsx` `panelSessionID`: the root of the tab that holds it). A session
    /// whose parents aren't loaded, or whose root has no tab, keeps its own.
    pub fn panel_root<'a>(&'a self, sid: &'a str) -> &'a str {
        root_cache::resolve(self, sid)
    }

    /// Whether session `sid`'s side panel is the one on the page (`AppEnv::panel_shows`).
    pub fn panel_shows(&self, sid: &str) -> bool {
        opencode_kernel::AppEnv::panel_shows(self, sid)
    }

    pub fn dock_placement(&self) -> DockPlacement {
        self.settings.terminal_placement
    }
    pub fn show_pane_tab<R>(&mut self, tx: &mut Tx, show: impl FnOnce(&mut Self) -> R) -> R {
        show_pane_tab(self, tx, show)
    }
    pub fn keeping_keyboard<R>(&mut self, open: impl FnOnce(&mut Self) -> R) -> R {
        keeping_keyboard(self, open)
    }

    /// A New tab page is drawn in place of the side region's active tab: the tab is still the
    /// strip's active one, but nothing of it shows, so its own keys have nothing to act on.
    pub fn new_tab_covers_active(&self) -> bool {
        self.resolve_side_region().is_some_and(|reg| {
            self.shown_new_tab(&reg.session_id, reg.active_pane, reg.active.as_deref())
                .is_some()
        })
    }

    pub fn live_new_tabs<'a>(
        &'a self,
        session_id: &str,
        pane: SessionPane,
        pane_active: Option<&str>,
    ) -> Vec<&'a NewTabEntry> {
        live_new_tabs(self, session_id, pane, pane_active)
    }

    fwd_panels! {
        pub fn toggle_side_region(&mut self, tx: &mut Tx);
        pub fn select_side_tab(&mut self, key: &str, tx: &mut Tx);
        pub fn reopen_closed_side_tab(&mut self, key: Option<&str>, tx: &mut Tx) -> bool;
        pub fn side_open(&self) -> bool;
        pub fn side_stored_open(&self) -> bool;
        pub fn side_mounted(&self) -> bool;
        pub fn bottom_open(&self) -> bool;
        pub fn bottom_stored_open(&self) -> bool;
        pub fn session_side(&self, session_id: &str) -> Option<&SessionSideState>;
        pub fn session_side_mut(&mut self, session_id: &str) -> &mut SessionSideState;
        pub fn resolve_side_region(&self) -> Option<Rc<ResolvedRegion>>;
        pub fn shown_new_tab(&self, session_id: &str, pane: SessionPane, pane_active: Option<&str>) -> Option<&NewTabEntry>;
        pub fn open_side_new_tab(&mut self, pane: SessionPane) -> String;
        pub fn dismiss_side_new_tab(&mut self, new_id: &str);
        pub fn toggle_bottom_region(&mut self, tx: &mut Tx);
        pub fn open_side_tab_for_session(&mut self, session_id: &str, key: &str, target_pane: Option<SessionPane>, preview: bool, first: bool);
        pub fn tab_state(&self, session: &str, key: &str) -> u64;
        pub fn pane_shown_tab(&self, pane: SessionPane) -> Option<String>;
        pub fn side_tab_visible(&self, key: &str) -> bool;
        pub fn hide_side_tab(&mut self, key: &str, tx: &mut Tx);
        pub fn show_side_tab(&mut self, session_id: &str, key: &str, target: Option<SessionPane>);
        pub fn open_side_tab(&mut self, key: &str, target_pane: Option<SessionPane>, preview: bool, first: bool, tx: &mut Tx);
        pub fn move_side_tab(&mut self, key: &str, pane: SessionPane, before: Option<&str>, tx: &mut Tx);
        pub fn promote_preview_tab(&mut self, key: &str);
        pub fn close_side_tab(&mut self, key: &str, tx: &mut Tx);
        pub fn close_side_tab_from_key(&mut self, key: &str, tx: &mut Tx);
        pub fn try_close_side_tab(&mut self, tx: &mut Tx) -> bool;
        pub fn select_adjacent_side_tab(&mut self, offset: i32, tx: &mut Tx) -> bool;
        pub fn closing_side_entry(&self, reg: &ResolvedRegion, pane: SessionPane) -> Option<&ResolvedEntry>;
    }

    pub fn poll_panels(&mut self, tx: &mut Tx) -> bool {
        let side_quiet = |s: &App| {
            let side = s.kernel.slots.untracked(&SIDE);
            side.closing.session().is_none()
                && (matches!(side.empty_span, EmptySpan::Outside)
                    || s.panel_session_id().is_some_and(|sid| side.empty_span.within(sid)))
        };
        let defer_route_settle = crate::session::meta::open::is_route_side_effects_armed(self);
        let clean = self.kernel.slots.untracked(&fast_keys::PANELS_POLL_CLEAN);
        let mut pre_static_key: Option<u64> = None;
        let mut pre_fk: Option<fast_keys::PanelsPollFastKey> = None;
        if self.active_session_id().is_none() {
            trim_panel_root_cache(self, rune::Tracked::untracked(&self.tabs).is_empty());
        } else if side_quiet(self) {
            if let Some((previous, generation)) = clean.current.get()
                && self.kernel.slots.untracked(&SIDE).resolved_gen() == generation
            {
                let fk = fast_keys::capture_panels_poll_fast_key(self);
                if fk == previous {
                    return false;
                }
                pre_fk = Some(fk);
            }
            if clean.has_visits()
                && matches!(
                    self.kernel.slots.untracked(&SIDE).empty_span,
                    EmptySpan::Outside
                )
            {
                let sk = fast_keys::static_strip_key(self);
                if clean.revisit(sk) {
                    return false;
                }
                pre_static_key = Some(sk);
            }
        }
        let half_fp = |app: &App| {
            let plugins = rune::Tracked::untracked(&app.plugins);
            let mut acc = plugins.list.len() as u64;
            let mix = |a: u64, v: u64| a.rotate_left(13) ^ v.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            for p in &plugins.list {
                let state_bits = u64::from(p.life.listed()) | (u64::from(p.running()) << 1);
                acc = mix(acc, state_bits);
                acc = mix(acc, p.half.adopted_vm.get().unwrap_or(0));
                acc = mix(acc, p.half.epoch.get());
                if let Some(s) = p.script() {
                    acc = mix(acc, s.vm_id().unwrap_or(0));
                    if !p.half.owns_redraw {
                        acc = mix(acc, s.version());
                    }
                }
            }
            acc
        };
        let pre_static_guard = pre_static_key.map(|_| {
            (
                rune::tracked::current_mutation_epoch(),
                crate::plugin_host::contrib::epoch(),
                crate::servers::runtime::version(),
            )
        });
        let pre_fk_guard = pre_fk.map(|_| {
            (
                rune::tracked::current_mutation_epoch(),
                crate::plugin_host::epoch(),
                crate::plugin_host::contrib::epoch(),
                crate::plugin_host::services::store::generation(),
                crate::plugin_host::console::version(),
                self.kernel.slots.untracked(&SIDE).resolved_gen(),
                crate::updater::revision_untracked(self),
                opencode_i18n::I18N.locale_untracked(),
                half_fp(self),
            )
        });
        struct Guard(PollSurfaces);
        impl Drop for Guard {
            fn drop(&mut self) {
                POLL_SURFACES.set(self.0);
            }
        }
        let _guard = Guard(POLL_SURFACES.replace(PollSurfaces::Empty));
        let changed = crate::plugin_host::with_surface_version_cache(|| {
            opencode_feature_panels::keys::poll_panels_deferred(self, tx, defer_route_settle)
        });
        let next = if !changed && !defer_route_settle && side_quiet(self) {
            match self.panel_session_id() {
                None => None,
                Some(sid) => {
                    let side = self.kernel.slots.untracked(&SIDE);
                    let tabs = side.sessions.get(sid).map(|s| &s.tab_state);
                    let has_all_tabs = tabs.is_some_and(|s| !s.tabs.all.is_empty());
                    let empty = tabs.is_none_or(|s| {
                        let t = &s.tabs;
                        t.all.is_empty()
                            && t.active.is_none()
                            && t.selected.is_empty()
                            && t.panes.is_empty()
                            && s.preview.is_none()
                    });
                    let closed_empty = empty && !side_stored_open(self);
                    let open_empty_settled = empty
                        && side_stored_open(self)
                        && (side.empty_span.within(sid)
                            || peek_resolved_side_region(side)
                                .is_some_and(|r| r.session_id == sid && !r.strip.is_empty()));
                    let cached_stamp = self
                        .kernel
                        .slots
                        .untracked(&fast_keys::PANEL_TABS_STAMP)
                        .0
                        .get();
                    if !closed_empty
                        && !open_empty_settled
                        && (!has_all_tabs || cached_stamp.is_none())
                    {
                        None
                    } else {
                        let fk_unchanged = |fk: fast_keys::PanelsPollFastKey| {
                            pre_fk_guard.is_some_and(|(tr, pe, ce, sg, cv, rg, ur, loc, hf)| {
                                rune::tracked::current_mutation_epoch() == tr
                                    && crate::plugin_host::epoch() == pe
                                    && crate::plugin_host::contrib::epoch() == ce
                                    && crate::plugin_host::services::store::generation() == sg
                                    && crate::plugin_host::console::version() == cv
                                    && self.kernel.slots.untracked(&SIDE).resolved_gen() == rg
                                    && crate::updater::revision_untracked(self) == ur
                                    && opencode_i18n::I18N.locale_untracked() == loc
                                    && half_fp(self) == hf
                                    && crate::plugin_host::native::browser::dep_fast_stamp(self)
                                        == fk.browser_dep
                            })
                        };
                        let after_fk = match pre_fk {
                            Some(fk) if fk_unchanged(fk) => fk,
                            _ => fast_keys::capture_panels_poll_fast_key(self),
                        };
                        let checked = cached_stamp.filter(|c| c.fast_key == after_fk && has_all_tabs);
                        let can_cache = closed_empty || open_empty_settled || checked.is_some();
                        if closed_empty || checked.is_some_and(|c| c.static_strip) {
                            let static_unchanged = pre_static_guard.is_some_and(|(tr, ce, sv)| {
                                rune::tracked::current_mutation_epoch() == tr
                                    && crate::plugin_host::contrib::epoch() == ce
                                    && crate::servers::runtime::version() == sv
                            });
                            let sk = match pre_static_key {
                                Some(sk) if static_unchanged => sk,
                                _ => fast_keys::static_strip_key(self),
                            };
                            self.kernel
                                .slots
                                .untracked(&fast_keys::PANELS_POLL_CLEAN)
                                .remember(sk);
                        }
                        can_cache.then_some((
                            after_fk,
                            self.kernel.slots.untracked(&SIDE).resolved_gen(),
                        ))
                    }
                }
            }
        } else {
            None
        };
        if let Some(slot) = self
            .kernel
            .slots
            .try_untracked(&fast_keys::PANELS_POLL_CLEAN)
        {
            slot.current.set(next);
        }
        changed
    }

    pub(crate) fn poll_plugins(&mut self, tx: &mut Tx) -> bool {
        crate::plugin_host::runtime::event_wakes::drain_goal_settlements(self);
        let has_running_vm =
            crate::plugin_host::runtime::lifecycle::running_vm_count(self) > 0;
        let transcript = fast_keys::tracked_stamp(&self.transcripts);
        let (watched_stamp, transcript_stamp, watched_changed, transcript_changed) =
            if has_running_vm {
                let seen = &self
                    .kernel
                    .slots
                    .untracked(&fast_keys::PLUGIN_WATCHED_STAMP)
                    .0;
                let prev = seen.get();
                if let Some(prev) = prev
                    && fast_keys::capture_watched_fast_key(self, prev.signal_mask) == prev.fast_key
                {
                    let transcript_changed = prev.transcript != transcript;
                    if transcript_changed {
                        seen.set(Some(fast_keys::CachedWatchedStamp { transcript, ..prev }));
                    }
                    (prev.base, transcript, false, transcript_changed)
                } else {
                    let (base, signal_mask) = fast_keys::plugin_watched_stamp(self);
                    let fast_key = fast_keys::capture_watched_fast_key(self, signal_mask);
                    seen.set(Some(fast_keys::CachedWatchedStamp {
                        fast_key,
                        signal_mask,
                        base,
                        transcript,
                    }));
                    let (w_ch, t_ch) = prev.map_or((true, true), |p| {
                        (p.base != base, p.transcript != transcript)
                    });
                    (base, transcript, w_ch, t_ch)
                }
            } else {
                let seen = &self
                    .kernel
                    .slots
                    .untracked(&fast_keys::PLUGIN_WATCHED_STAMP)
                    .0;
                if seen.get().is_some() {
                    seen.set(None);
                }
                (0, transcript, false, false)
            };
        crate::plugin_host::poll(
            self,
            watched_changed,
            transcript_changed,
            watched_stamp,
            transcript_stamp,
            tx,
        )
    }

    fwd_panels! {
        pub fn panels_escape_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool;
        pub fn panels_ime(&mut self, ime: &Ime) -> bool;
        pub fn panels_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool;
        pub(crate) fn bottom_has_candidate(&self) -> bool = dock;
        pub fn choose_side_new_tab(&mut self, pane: SessionPane, id: &str, tx: &mut Tx) = drag;
        pub fn side_new_tab_gesture(&mut self, pane: SessionPane, id: &str, shown: bool, d: &Drag, tx: &mut Tx) = drag;
        pub fn side_tab_gesture(&mut self, key: &str, title: &str, draggable: bool, shown: bool, d: &Drag, tx: &mut Tx) = drag;
        pub fn session_row_available(&self, zoomed_w: f32) -> f32 = width;
        pub fn side_wide(&self) -> bool = width;
        pub fn chat_width(&self, zoomed_w: f32) -> f32 = width;
        pub fn side_width(&self, zoomed_w: f32) -> f32 = width;
        pub fn chat_width_max(&self, zoomed_w: f32) -> f32 = width;
        pub fn split_ratio(&self) -> f32 = width;
        pub fn bottom_height(&self) -> f32 = width;
    }
}

/// Kernel feature registration for the session side, split, and bottom panels engine.
pub struct PanelsFeature;

impl Feature<App> for PanelsFeature {
    fn id(&self) -> &'static str {
        "feature.panels"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder
            .register_slot(&SIDE)
            .register_slot(&PANEL_ROOT_CACHE)
            .register_slot(&fast_keys::PANEL_TABS_STAMP)
            .register_slot(&fast_keys::PANELS_POLL_CLEAN)
            .register_slot(&fast_keys::PLUGIN_WATCHED_STAMP)
            .register_slot(&crate::session_cost::COST_BUMPS);
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.panel_menus")
                .with_is_open(|s| !matches!(s.kernel.slots.get(&SIDE).menu, SideMenu::Closed))
                .with_render(crate::overlays::layer::FLOATING_CHROME, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    view::context_menus(s, p)
                })
                .above("overlay.line_comment_toolbar"),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.panel_drag")
                .with_is_open(|s| matches!(s.kernel.slots.get(&SIDE).pane_drag.state, drag::PaneDragState::Dragging { .. }))
                .with_render(crate::overlays::layer::FLOATING_CHROME, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    drag::layer(s, p).into_iter().collect()
                })
                .above("overlay.panel_menus"),
        );
        // After Copy project ID and before the message keys, as Desktop registers it (`use-session-commands.tsx:610`).
        builder.add_command(
            CommandEntry::<App>::from_key(
                "side",
                opencode_i18n::key!("rune.panel.toggle"),
                crate::commands::order::SIDE,
                |s, tx| s.toggle_side_region(tx),
            )
            .bind_id(Bind::SideToggle.id())
            .when(|s| s.in_root_session() && !s.narrow()),
        );
        focus::register(builder);
        builder.schedule(
            crate::tick::stage::REACT_PANELS,
            "panels.poll",
            |s, _, tx| s.poll_panels(tx),
        );
    }
}
