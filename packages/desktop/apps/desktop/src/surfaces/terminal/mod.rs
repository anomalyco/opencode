//! Desktop host adapter for `opencode-feature-terminal-surface` (`features/terminal-surface`).

pub use opencode_feature_terminal_surface::*;

pub(crate) mod split;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub mod story;

pub(crate) use self::split::{TERMINAL_SURFACE_SPLIT, flush_persisted};

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::client::Server;
use opencode_kit::persistent_pty::PersistentPtyInfo;
use rune::{Drag, KeyEvent, PointerPress, Tx, Waker};
use serde_json::Value;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use terminal::{RestoreState, TerminalConfig};
use terminal::TerminalTheme;

use crate::panels::{DockPlacement, SessionPane};
use crate::{App, Source};

fn to_session_pane(pane: PaneTarget) -> SessionPane {
    match pane {
        PaneTarget::Side => SessionPane::Side,
        PaneTarget::Split => SessionPane::Split,
        PaneTarget::Bottom => SessionPane::Bottom,
    }
}

fn from_session_pane(pane: SessionPane) -> PaneTarget {
    match pane {
        SessionPane::Side => PaneTarget::Side,
        SessionPane::Split => PaneTarget::Split,
        SessionPane::Bottom => PaneTarget::Bottom,
    }
}

fn write_terminal_storage_batch(
    namespace: &'static str,
    server: String,
    rows: Vec<(String, persist::BatchRow)>,
    prune_omitted: bool,
) {
    crate::storage::with_storage(move |s| {
        // Evicted workspaces (past the 20 kept) and skipped corrupt rows leave with the save that
        // dropped them without reading or cloning 2,000-row VT values (resident keys stay intact
        // across `trim_cold`), but only once stored workspaces have been taken in (`Saved::Taken`).
        // Match the exact owning server via `split_workspace_row_key` so a prefix like
        // `https://host` never prunes sibling ports such as `https://host:4096`.
        if prune_omitted {
            for key in s.state().keys(namespace).unwrap_or_default() {
                if persist::split_workspace_row_key(&key).is_some_and(|(owner, _)| owner == server.as_str())
                    && !rows.iter().any(|(k, _)| *k == key)
                {
                    s.state().delete(namespace, &key);
                }
            }
        }
        for (key, value) in rows {
            match value {
                persist::BatchRow::Keep => {}
                persist::BatchRow::Set(v) => {
                    let _ = s.state().set(namespace, &key, v);
                }
                persist::BatchRow::Delete => {
                    let _ = s.state().delete(namespace, &key);
                }
            }
        }
    });
}

pub(crate) static TERMINAL: Slot<TerminalPane> = Slot::new();

/// Drops cached terminal shell detection for `base` (or all servers when `None`).
pub(crate) fn invalidate_terminal_shell(s: &App, base: Option<&str>) {
    split::invalidate_server_shell(s, base);
}

/// Updates the terminal custom font if the `terminal_surface` chunk has loaded (otherwise applied on load).
pub(crate) fn set_custom_font(name: &str) {
    split::set_custom_font_hook(name);
}

/// Mirrors `settings`'s terminal font, size, and line height into `knobs` without dirtying
/// `Tracked` when values already match.
pub(crate) fn sync_knobs(
    knobs: &mut rune::Tracked<Box<rune_knobs::Knobs>>,
    settings: &crate::settings::Settings,
) {
    set_knob_if_changed(knobs, &TERM_FONT, settings.terminal_font as f32);
    sync_metric_knobs(knobs, settings);
}

/// Mirrors `settings`'s terminal font size and line height into `knobs` without dirtying
/// `Tracked` when values already match.
pub(crate) fn sync_metric_knobs(
    knobs: &mut rune::Tracked<Box<rune_knobs::Knobs>>,
    settings: &crate::settings::Settings,
) {
    set_knob_if_changed(knobs, &TERM_SIZE, f32::from(settings.terminal_font_size));
    set_knob_if_changed(knobs, &TERM_LINE_HEIGHT, f32::from(settings.terminal_line_height) / 100.0);
}

fn set_knob_if_changed(
    knobs: &mut rune::Tracked<Box<rune_knobs::Knobs>>,
    knob: &rune_knobs::Knob,
    value: f32,
) {
    if (rune::Tracked::untracked(knobs).get(knob) - value).abs() > f32::EPSILON {
        knobs.set(knob, value);
    }
}

impl TerminalSurfaceHost for App {
    crate::kernel::impl_app_slot_methods!(TERMINAL => get: terminal, untracked: terminal_untracked, mut: terminal_mut -> TerminalPane);
    crate::kernel::delegate_app_host_methods!(
        session_directory, draft_directory, is_story_stage, live_server_ref,
        is_composer_focused, narrow_width, knobs,
        is_side_focused, close_side_tab,
    );
    crate::kernel::forward_app_methods! {
        fn side_tab_visible(&self, key: &str) -> bool;
        fn hide_side_tab(&mut self, key: &str, tx: &mut Tx);
        fn close_side_tab_from_key(&mut self, key: &str, tx: &mut Tx);
        fn side_tab_gesture(&mut self, key: &str, title: &str, draggable: bool, shown: bool, drag: &Drag, tx: &mut Tx);
    }
    crate::kernel::impl_app_spawn_reply_job!(TerminalJob, execute_job, apply_reply);

    fn terminal_palette(
        &self,
        system_dark: bool,
        system_contrast: Option<rune::SystemContrast>,
        increased_contrast: bool,
    ) -> std::sync::Arc<opencode_ui::palette::Pal> {
        let settings = rune::Tracked::untracked(&self.settings);
        let settings_open = self
            .kernel
            .slots
            .try_untracked(&crate::settings::SETTINGS_SCREEN)
            .is_some_and(|screen| screen.is_open());
        let theme_id = if settings_open
            && let Some(preview) = self
                .kernel
                .slots
                .try_untracked(&crate::settings::SETTINGS_PAGES)
                .and_then(|pages| pages.theme_picker.preview_id())
        {
            preview
        } else {
            settings.theme.as_str()
        };
        match system_contrast {
            Some(c) => crate::themes::set_active(crate::themes::contrast(&c)),
            None => crate::themes::set_active(theme_id),
        }
        crate::themes::set_raised_contrast(increased_contrast);
        let dark = settings.is_dark(system_contrast.map(|c| c.window), system_dark);
        crate::palette::pal(dark)
    }

    fn poll_story_variant(&mut self) -> bool {
        #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
        if self.fixture_run.stage.is_some()
            && self.kernel.slots.get(&TERMINAL).story.needs_rebuild(*self.fixture_run.variant)
        {
            story::init_story(self);
            return true;
        }
        false
    }

    fn is_checked_out_server_routed(&self) -> bool {
        use crate::servers::runtime::{active, desired, same_peer_key};
        let current = active(self);
        match &*self.route {
            crate::Route::Session { server, .. } => same_peer_key(server, current),
            crate::Route::Draft(id) => match self.tabs.iter().find(|t| t.id == *id) {
                Some(tab) => same_peer_key(&tab.server, current),
                None => same_peer_key(&crate::projects::home::server(self), current),
            },
            crate::Route::Home | crate::Route::Automations => same_peer_key(&desired(self), current),
        }
    }

    fn allows_terminal_input(&self) -> bool {
        match &*self.source {
            Source::Live { allow_send, .. } => *allow_send,
            Source::Fixture => true,
        }
    }

    fn is_window_blurred(&self) -> bool {
        rune::Tracked::untracked(&self.plugins).window_blurred.get()
    }

    fn terminal_window_visible(&self) -> bool {
        self.kernel
            .slots
            .try_untracked(&crate::plugin_host::services::app_meta::WINDOW_VISIBILITY)
            .is_none_or(|v| v.is_visible())
    }

    fn narrow_terminal_active(&self) -> bool {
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
            crate::Route::Session { server, id }
                if crate::servers::runtime::same_peer_key(
                    server,
                    crate::servers::runtime::active(self),
                ) =>
            {
                Some(id.as_str())
            }
            _ => None,
        };
        narrow.view.shown(sid).starts_with("terminal:")
    }

    fn terminal_dark_default(&self) -> bool {
        self.settings.scheme == crate::settings::Scheme::Dark
    }

    fn terminal_theme(&self, dark: bool) -> TerminalTheme {
        theme_from_pal(&crate::palette::pal(dark))
    }

    fn terminal_option_meta(&self) -> bool {
        self.settings.terminal_option_meta
    }

    fn terminal_leader_key(&self) -> Option<rune::Chord> {
        self.settings.terminal_leader_key()
    }

    fn intercept_terminal_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> TerminalKeyIntercept {
        if self.popup.is_open() {
            return TerminalKeyIntercept::SkipTerminal;
        }
        crate::key_sequence::terminal_key(self, ev, tx)
    }

    fn terminal_marks(&self) -> &[String] {
        &self.settings.terminal_marks
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn shell_integration_dir(&self) -> Option<PathBuf> {
        crate::dirs::data().map(|d| d.join("shell-integration"))
    }

    fn fetch_terminal_fonts_if_wasm(&self) {
        #[cfg(target_arch = "wasm32")]
        for url in crate::TERMINAL_FONTS {
            rune::web::font_url_now(url);
        }
    }

    fn read_json(&self, ns: &str, key: &str) -> Option<Value> {
        crate::storage::json(ns, key)
    }

    fn load_storage_namespace(&self, ns: &str) {
        if crate::storage::is_loading_state(ns) {
            return;
        }
        let ns = ns.to_owned();
        crate::storage::with_storage(move |s| {
            s.state().load(&[ns.as_str()], Some(Box::new(crate::storage::wake_all)));
        });
    }

    fn storage_items(&self, ns: &str) -> Option<Vec<(String, std::sync::Arc<str>)>> {
        if let Some(rows) = crate::storage::items(ns) {
            return Some(rows);
        }
        if crate::storage::has_evicted_state(ns) {
            self.load_storage_namespace(ns);
        }
        None
    }

    fn storage_namespace_pending(&self, ns: &str) -> bool {
        crate::storage::has_evicted_state(ns) || crate::storage::is_loading_state(ns)
    }

    fn terminal_storage_writer(&self) -> Option<persist::StorageBatchWriter> {
        Some(write_terminal_storage_batch)
    }

    fn terminal_storage_reader(&self) -> Option<persist::StorageRowReader> {
        Some(|ns, key| match crate::storage::json_cold(ns, key) {
            crate::storage::ColdJson::Present(v) => persist::StorageRowRead::Present(v),
            crate::storage::ColdJson::Absent => persist::StorageRowRead::Absent,
            crate::storage::ColdJson::Unavailable => persist::StorageRowRead::Unavailable,
        })
    }

    fn open_link(&mut self, sid: &str, href: &str, tx: &mut Tx) {
        App::open_link(self, sid, None, href, tx);
    }

    fn open_web_link(&mut self, sid: &str, href: &str, shift: bool, tx: &mut Tx) {
        self.route_web_or_app_link(
            Some(sid),
            href,
            crate::surfaces::browser::links::LinkSource::Terminal,
            crate::surfaces::browser::links::LinkOpen::Shift(shift),
            tx,
        );
    }

    fn open_context_menu(
        &mut self,
        spec: ContextMenuSpec,
        press: PointerPress,
        tx: &mut Tx,
        on_pick: ContextMenuPick,
    ) {
        let mut menu = crate::popup::Menu::new(spec.label);
        for entry in spec.entries {
            menu = match entry {
                ContextMenuEntry::Item { id, label, enabled } => {
                    menu.item(crate::popup::Item::new(id, label).enabled(enabled))
                }
                ContextMenuEntry::Separator => menu.separator(),
            };
        }
        crate::popup::open(self, menu, press, tx, move |app: &mut App, picked: Option<&str>, tx: &mut Tx| {
            on_pick(app, picked, tx);
        });
    }

    fn read_clipboard_for_paste(&mut self, ws_key: String, tab_id: String, tx: &mut Tx) {
        input::read_clipboard_into_terminal::<App>(ws_key, tab_id, tx);
    }

    fn can_quote_terminal_selection(&self, selected: &str) -> bool {
        crate::quote::can_quote(self, selected)
    }

    fn quote_terminal_selection(&mut self, selected: &str, comment: Option<opencode_feature_terminal_surface::grid::QuotePlace>, tx: &mut Tx) {
        // The terminal names itself as the quote's source (`packages/gui-plugins/src/terminal/
        // panel.tsx`): its card reads Terminal under the terminal's icon, and the model reads
        // `From the terminal:` over the quoted lines.
        let source = opencode_kit::quote::source(opencode_i18n::t!("plugin.terminal.quote.label"), "terminal", "the terminal");
        // Its comment editor opens beside the rows it came from, inside the terminal's pane
        // (`panel.tsx:52-62`: `composer.focus(commentID, { anchor })`).
        let anchor = comment.as_ref().filter(|place| !place.boxes.is_empty()).map(|place| crate::quote::comment::Anchor {
            bounds: crate::quote::comment::Bounds::Element(place.bounds.to_owned()),
            path: place.origin.to_owned(),
            rects: place.boxes.clone(),
            short: place.single,
            backward: false,
        });
        crate::quote::quote_selected_from(self, selected, source, comment.is_some(), anchor, tx);
    }

    fn speech_terminal_key(&mut self, ws_key: &str, tab_id: &str) {
        crate::speech::terminal_key(self, ws_key, tab_id);
    }

    fn plugin_takes_chord(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        if crate::plugin_host::commands::takes_chord(self, ev, tx) {
            return true;
        }
        let m = ev.mods;
        if !(m.cmd || m.ctrl || m.alt || m.logo || matches!(ev.key, rune::Key::Function(_))) {
            return false;
        }
        if let Some((id, _)) =
            crate::keymap::overrides::commands().into_iter().find(|(_, kb)| kb.matches_tx(ev, tx))
        {
            return self.kernel.commands.get(&id).is_some_and(|e| e.is_enabled(self));
        }
        self.kernel
            .commands
            .find_default_key(self, ev, tx, |id| crate::keymap::overrides::command(id).is_some())
            .is_some()
    }

    fn focused_pane_shown_tab(&self) -> Option<String> {
        let pane = self.kernel.slots.get(&crate::panels::SIDE).active_pane_focus;
        let visible = if pane == SessionPane::Bottom { self.bottom_open() } else { self.side_open() };
        visible.then(|| self.pane_shown_tab(pane)).flatten()
    }

    fn session_has_terminal_tabs(&self, sid: &str) -> bool {
        self.kernel
            .slots
            .get(&crate::panels::SIDE)
            .sessions
            .get(self.panel_root(sid))
            .is_some_and(|st| st.tab_state.tabs.all.iter().any(|k| k.starts_with("terminal:")))
    }

    fn terminal_pane_estimate(&self, session_id: Option<&str>) -> (f32, f32) {
        let side = self.kernel.slots.get(&crate::panels::SIDE);
        let laid_w = side.laid_w.get();
        let in_bottom = session_id
            .filter(|sid| !sid.is_empty())
            .map(|sid| self.panel_root(sid))
            .or_else(|| self.panel_session_id())
            .and_then(|sid| side.sessions.get(sid))
            .and_then(|st| {
                st.tab_state
                    .tabs
                    .all
                    .iter()
                    .rev()
                    .find(|k| k.starts_with("terminal:"))
                    .map(|k| {
                        crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, k.as_str())
                            == SessionPane::Bottom
                    })
            })
            .unwrap_or_else(|| self.dock_placement() == DockPlacement::Bottom);
        if in_bottom {
            ((laid_w - self.sidebar_shown_w() - 16.0).max(0.0), self.bottom_height())
        } else {
            (self.side_width(laid_w), 744.0 / self.effective_zoom())
        }
    }

    fn focus_side_pane(&mut self, tab: Option<(&str, &str)>) {
        if !self.is_checked_out_server_routed() {
            return;
        }
        self.composer.focused = false;
        self.kernel.slots.get_mut(&crate::panels::SIDE).focus.focus();
        if let Some((sid, key)) = tab {
            let pane = crate::panels::tabs::session_tab_pane(&self.session_side_mut(sid).tab_state.tabs, key);
            self.kernel.slots.get_mut(&crate::panels::SIDE).active_pane_focus = pane;
        }
    }

    fn keeping_keyboard(&mut self, f: &mut dyn FnMut(&mut dyn TerminalSurfaceHost)) {
        App::keeping_keyboard(self, |s| f(s));
    }

    fn show_side_tab(&mut self, sid: &str, key: &str, target: Option<PaneTarget>) {
        if !self.is_checked_out_server_routed() {
            return;
        }
        App::show_side_tab(self, sid, key, target.map(to_session_pane));
    }

    fn show_pane_tab(&mut self, sid: &str, key: &str, target: Option<PaneTarget>, tx: &mut Tx) {
        if !self.is_checked_out_server_routed() {
            return;
        }
        let pane = target.map(to_session_pane);
        App::show_pane_tab(self, tx, |s| s.show_side_tab(sid, key, pane));
    }

}

impl App {
    pub(crate) fn live_terminals(&self) -> Option<(Server, bool)> { split::live_terminals(self) }
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(crate) fn terminal_dark(&self) -> bool { terminal_dark(self) }
    pub fn terminal_waker(&self) -> Waker { split::terminal_waker(self) }
    pub fn terminal_workspace_key_for_session(&self, session_id: &str) -> String { split::workspace_key_for_session(self, session_id) }
    pub fn active_terminal_workspace_key(&self) -> Option<String> {
        self.active_session_id().map(|sid| split::workspace_key_for_session(self, sid))
    }
    pub fn open_terminal_for_session(&mut self, sid: &str, new_tab: bool) -> Option<String> { split::open_for_session(self, sid, new_tab) }
    pub fn focus_terminal_surface(&mut self) { split::focus_surface(self); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub fn terminal_tab_mut(&mut self, ws_key: &str, tab_id: &str) -> Option<&mut TerminalTab> { terminal_tab_mut(self, ws_key, tab_id) }
    pub fn select_terminal_tab(&mut self, ws_key: &str, tab_id: &str) { split::select_tab(self, ws_key, tab_id); }
    pub fn select_adjacent_terminal_tab(&mut self, ws_key: &str, offset: i32, tx: &mut Tx) -> bool { split::select_adjacent_tab(self, ws_key, offset, tx) }
    pub fn close_terminal_tab(&mut self, ws_key: &str, tab_id: &str, tx: &mut Tx) { split::close_tab(self, ws_key, tab_id, tx); }
    pub(crate) fn start_terminal(&self, sid: &str, title: Option<String>, cwd: Option<String>, command: Option<String>, args: Vec<String>) -> Result<PersistentPtyInfo, String> {
        split::start_terminal(self, sid, title, cwd, command, args)
    }
    pub(crate) fn adopt_terminal(&mut self, sid: &str, info: PersistentPtyInfo) { split::adopt(self, sid, info); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    #[allow(clippy::too_many_arguments)]
    pub fn insert_stream_terminal(&mut self, ws_key: &str, id: &str, title: &str, title_number: usize, config: TerminalConfig, restore: Option<RestoreState>, initial_bytes: &[u8]) -> Option<String> {
        insert_stream_terminal(self, ws_key, id, title, title_number, config, restore, initial_bytes)
    }
    pub fn poll_terminal(&mut self, tx: &mut Tx) -> bool { split::poll_panel_only(self, tx) }
    pub(crate) fn terminal_focus(&self) -> Option<(String, String)> { split::terminal_focus(self) }
    pub(crate) fn toggle_terminal(&mut self, tx: &mut Tx) { split::toggle(self, tx); }
    pub fn apply_pty_event(&mut self, ty: &str, data: &Value) -> bool { split::apply_pty_event(self, ty, data) }
    pub fn load_persisted_terminals(&mut self, server_base: &str) { split::load_persisted(self, server_base); }
    pub fn queue_terminal_save(&mut self) { split::queue_save(self); }
    pub fn ensure_terminal_workspace_hydrated(&mut self, ws_key: &str) -> bool { split::ensure_hydrated(self, ws_key) }
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(crate) fn paste_into_terminal(&mut self, ws: &str, tab: &str, text: String, tx: &mut Tx) { paste_into_terminal(self, ws, tab, text, tx); }
    pub fn ensure_workspace_ready(&mut self, ws_key: &str) { split::ensure_workspace_ready(self, ws_key); }
    pub fn new_terminal_in(&mut self, ws_key: &str) -> Option<String> { split::new_in(self, ws_key) }
    pub(crate) fn create_terminal_tab(&mut self, pane: Option<SessionPane>, tx: &mut Tx) { split::create_tab(self, pane, tx); }
    pub(crate) fn first_terminal(&mut self, tx: &mut Tx) { split::first_terminal(self, tx); }
}

/// Kernel feature registration for the Ghostty-VT terminal surface.
pub struct TerminalSurfaceFeature;

impl Feature<App> for TerminalSurfaceFeature {
    fn id(&self) -> &'static str {
        "feature.terminal-surface"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&TERMINAL_SURFACE_SPLIT);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        builder.register_slot(&TERMINAL);
        builder.add_setup("terminal.split_waker", |s, w| {
            rune::split::set_stale_build_waker(w.clone());
            s.kernel.slots.get_or_default_mut_untracked(&TERMINAL_SURFACE_SPLIT).set_waker(w);
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            split::init_eager(s);
        });
        builder.register_overlay(
            OverlayRegistration::<App>::new(paste::PASTE_OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    split::render_overlay(s, cx, split::TerminalOverlay::Paste)
                })
                .above(crate::session_menu::RENAME_OVERLAY_ID)
                .with_dismiss(|s, tx| split::dismiss_overlay(s, tx, split::TerminalOverlay::Paste)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(opencode_feature_terminal_surface::osc8::OSC8_OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    split::render_overlay(s, cx, split::TerminalOverlay::Osc8)
                })
                .above(paste::PASTE_OVERLAY_ID)
                .with_dismiss(|s, tx| split::dismiss_overlay(s, tx, split::TerminalOverlay::Osc8)),
        );
        // Known: `terminal.poll` reads `panels::SIDE` (`side_tab_visible`, `terminal_focus`)
        // for mount and `?1004` focus reports after `files.poll` (`finish_file_link`) opens side tabs.
        builder
            .schedule(crate::tick::stage::REACT_PANELS, "terminal.poll", |s, _, tx| {
                split::poll_system(s, tx)
            })
            .after("files.poll");
    }
}
