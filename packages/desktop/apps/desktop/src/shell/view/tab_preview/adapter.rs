//! Desktop host adapter implementing [`TabPreviewHost`], kernel slot ownership, `Feature<App>`
//! registration, and concrete `App` entry-point wrappers for `opencode-feature-tab-preview`
//! (`features/tab-preview`).

#![forbid(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_feature_tab_preview::floating;
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_tab_preview::floating::PopupBridge;
use opencode_feature_tab_preview::floating::TabPreviewPopup;
use opencode_feature_tab_preview::host::{TabCard, TabPreviewHost};
use opencode_feature_tab_preview::preview::Preview;
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_tab_preview::preview::TAB_PREVIEW_SURFACE;
use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
#[cfg(not(target_arch = "wasm32"))]
use rune::{Direction, WindowHandle};
use rune::{Tracked, Tx};

use crate::App;

static TAB_PREVIEW_POPUP: Slot<TabPreviewPopup> = Slot::new();

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// `(Tracked::id(&app.gestures.tab_preview), wake_epoch)` after `stage_none` last ran cleanly
    /// without bumping `wake_epoch` (`0` is always clean before any popup opens or races release).
    static CLEAN_POPUP_EPOCH: std::cell::Cell<Option<(u64, u64)>> = const { std::cell::Cell::new(None) };
}

fn is_overlay_open(s: &App) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if crate::todos::split::ready_module(s).is_none() {
        return true;
    }
    if s.previewed_tab().is_some() {
        return true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let epoch = floating::wake_epoch(s);
        epoch != 0 && CLEAN_POPUP_EPOCH.get() != Some((Tracked::id(&s.gestures.tab_preview), epoch))
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn render_overlay(s: &App, cx: &mut rune::Cx<App>) -> Vec<rune::El> {
    let before = floating::wake_epoch(s);
    let p = crate::palette::pal(s.dark(cx));
    let out: Vec<rune::El> = super::view(s, &p, cx).into_iter().collect();
    if s.previewed_tab().is_none() {
        let after = floating::wake_epoch(s);
        if after == before && after != 0 {
            CLEAN_POPUP_EPOCH.set(Some((Tracked::id(&s.gestures.tab_preview), after)));
        }
    }
    out
}

#[cfg(target_arch = "wasm32")]
fn render_overlay(s: &App, cx: &mut rune::Cx<App>) -> Vec<rune::El> {
    let p = crate::palette::pal(s.dark(cx));
    super::view(s, &p, cx).into_iter().collect()
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn install(app: &mut App, bridge: PopupBridge) {
    app.kernel
        .slots
        .get_or_default(&TAB_PREVIEW_POPUP)
        .set_bridge(bridge);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn on_frame_drawn(app: &App) {
    floating::on_frame_drawn(app);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn on_window_focus(app: &mut App, focused: bool, tx: &mut Tx) {
    floating::on_window_focus(app, focused, tx);
}

#[cfg(feature = "perf-monitor")]
#[inline]
pub(crate) fn estimated_bytes(app: &App) -> usize {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        floating::estimated_bytes(app)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        // `opencode_feature_tab_preview::floating` is a zero-sized no-op stub on `wasm32`.
        let _app = app;
        0
    }
}

pub(crate) fn on_visibility(app: &mut App, shown: bool, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    floating::on_visibility(app, shown, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !shown {
        app.clear_preview(tx);
    }
}

pub(crate) fn trim_idle(app: &App) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    floating::trim_idle(app);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let _app = app;
    }
}

#[inline]
pub(crate) fn wake_epoch(app: &App) -> u64 {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        floating::wake_epoch(app)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let _app = app;
        0
    }
}

/// Whether a menu or rename target is tab `id` (`Tab::uid`), resolved directly against `app.tabs`
/// without allocating `TabSummary` entries or pulling `<App as SessionMenuHost>` into
/// `session_overlays`.
fn target_names(app: &App, target: &crate::session_menu::Target, id: &str) -> bool {
    app.tabs
        .iter()
        .find(|t| t.is(&target.server, &target.id))
        .is_some_and(|t| t.uid_eq(id))
}

impl TabPreviewHost for App {
    fn preview(&self) -> &Preview {
        &self.gestures.tab_preview
    }

    fn preview_untracked(&self) -> &Preview {
        Tracked::untracked(&self.gestures.tab_preview)
    }

    fn allows_preview_untracked(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            true
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            Tracked::untracked(&self.window).focused
                || crate::headless()
                || crate::launch::drive::requested()
                || self.fixture_run.stage.is_some()
        }
    }

    fn preview_mut(&mut self) -> &mut Preview {
        &mut self.gestures.tab_preview
    }

    fn clear_hover_prefetch(&self, tx: &mut Tx) {
        App::clear_hover_prefetch(self, tx);
    }

    fn is_draft_tab(&self, id: &str) -> bool {
        self.tab(id).is_some_and(crate::tabs::Tab::is_draft)
    }

    fn preview_blocked(&self, id: &str) -> bool {
        self.gestures.tab_drag.phase() != rune_kit::shell::TabDragPhase::Idle
            || crate::tabs::sections::state(self).drag.is_gesture()
            || crate::tabs::sections::state(self)
                .naming
                .editing()
                .is_some()
            || !crate::tabs::sections::state(self).selection.is_empty()
            || crate::view::sidebar::selection::count(self) > 1
            || self
                .kernel
                .slots
                .get(&crate::session_menu::MENUS)
                .renaming()
                .is_some_and(|t| target_names(self, &t, id))
            || self
                .kernel
                .slots
                .get(&crate::session_menu::MENUS)
                .on
                .as_ref()
                .is_some_and(|t| target_names(self, t, id))
    }

    fn tab_menu_open_untracked(&self, id: &str) -> bool {
        self.kernel
            .slots
            .untracked(&crate::session_menu::MENUS)
            .on
            .as_ref()
            .is_some_and(|t| target_names(self, t, id))
    }

    fn is_narrow(&self) -> bool {
        App::narrow(self)
    }

    fn layout_has_sidebar(&self) -> bool {
        self.tab_layout().has_sidebar()
    }

    fn tab_card(&self, id: &str) -> Option<TabCard> {
        let tab = self.tab(id)?;
        // Its session, on its own server (`props.session`): none, no card.
        let face = crate::view::tab_strip::face(self, tab);
        let title = face.session_title?;
        let dir = if face.dir.is_empty() {
            tab.directory.as_str()
        } else {
            face.dir
        };
        let project = crate::view::project_or_dir(face.project, dir);
        let path = self.tilde(&tab.server, dir);
        // The server, only while several are listed in the registry and it isn't the app's own (`servers.tag`, `tab-nav.tsx:202-207`).
        let server = crate::servers::registry::tag_of(self, &tab.server);
        Some(TabCard {
            project,
            title: title.to_owned(),
            path,
            server,
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn try_popup_untracked(&self) -> Option<&TabPreviewPopup> {
        self.kernel.slots.try_untracked(&TAB_PREVIEW_POPUP)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wants_native_popup(&self) -> bool {
        !crate::headless()
            && self.fixture_run.stage.is_none()
            && Tracked::untracked(&self.diag.knobs).get(&TAB_PREVIEW_SURFACE) < 0.5
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn window_handle(&self) -> Option<WindowHandle> {
        let id = &Tracked::untracked(&self.window).id;
        if id.is_empty() {
            None
        } else {
            crate::windows::handle(id)
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn effective_zoom_for(&self, system_text_scale: f32) -> f32 {
        App::effective_zoom_for(self, system_text_scale)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn ui_direction(&self) -> Direction {
        crate::view::ui_direction()
    }
}

impl App {
    /// Records wheel activity over a scrollable tab strip so speculative warm previews defer
    /// until scroll settles without mutating `Tracked<Preview>` unless an open card closes.
    pub(crate) fn preview_scroll_wheel(&mut self, tx: &mut Tx) {
        crate::todos::split::tab_preview_scroll_wheel(self, tx);
    }

    /// Notes physical pointer movement on a `TabStrip` so deliberate hover after scroll settles
    /// is never mistaken for a still-pointer scroll pass.
    pub(crate) fn preview_pointer_moved(&self, at: [f32; 2], tx: &mut Tx) {
        crate::todos::split::tab_preview_pointer_moved(self, at, tx);
    }

    /// Dismisses any pending or open tab hover card on pointer press without re-asking until the
    /// pointer leaves and re-enters a tab.
    pub(crate) fn preview_pointer_pressed(&mut self, tx: &mut Tx) {
        crate::todos::split::tab_preview_pointer_pressed(self, tx);
    }

    /// The pointer came onto (`inside`) or left a `TabStrip` tab `id` (anchored at `t-{id}`).
    pub(crate) fn preview_hover(&mut self, id: &str, inside: bool, tx: &mut Tx) {
        crate::todos::split::tab_preview_hover(self, id, inside, tx);
    }

    /// The pointer came onto (`inside`) or left tab `id`, whose row element is keyed `anchor`.
    pub(crate) fn preview_hover_at(&mut self, id: &str, anchor: &str, inside: bool, tx: &mut Tx) {
        crate::todos::split::tab_preview_hover_at(self, id, anchor, inside, tx);
    }

    /// Dismisses any pending or open tab hover card (e.g. on window blur).
    pub(crate) fn clear_preview(&mut self, tx: &mut Tx) {
        crate::todos::split::tab_preview_clear(self, tx);
    }

    /// The tab uid whose hover card is currently open (kept built in virtualized strips).
    pub(crate) fn previewed_tab(&self) -> Option<&str> {
        crate::todos::split::tab_previewed_tab(self)
    }
}

pub(crate) struct TabPreviewFeature;

impl Feature<App> for TabPreviewFeature {
    fn id(&self) -> &'static str {
        "shell.tab_preview"
    }

    fn register(&self, b: &mut KernelBuilder<App>) {
        b.register_slot(&TAB_PREVIEW_POPUP);
        b.add_setup("tab_preview.waker", |s, w| {
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            floating::setup_waker(s, w);
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            crate::todos::split::setup_waker(s, w);
        });
        b.add_visibility("tab_preview.visibility", on_visibility);
        b.add_rest("tab_preview.rest", |s, _| trim_idle(s));
        b.add_close("tab_preview.closing", |s| {
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            floating::on_close(s);
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            crate::todos::split::on_close(s);
        });
        b.register_overlay(
            OverlayRegistration::<App>::new("overlay.tab_preview")
                .with_is_open(is_overlay_open)
                .with_render(crate::overlays::layer::CHROME_POPUP, render_overlay),
        );
        // Known: reads `narrow()` and `tab_layout()` settled by `layout_state.poll` -> `narrow.poll`.
        b.schedule(
            crate::tick::stage::REACT_SHELL,
            "tab_preview.poll",
            super::poll,
        )
        .after("narrow.poll");
    }
}
