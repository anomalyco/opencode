//! Focus Mode integration: kernel slot, commands, Escape layer, and rolling reel poll.

pub mod reel;
pub mod state;
mod stream;
mod tone;
mod variants;
mod view;

use std::ops::Deref;
use std::time::Duration;

use opencode_kernel::{CommandEntry, EscapeLayer, KernelBuilder, Slot};
use opencode_ui::focus::FocusExt;
use opencode_ui::glass::{self, GlassGuard, GlassScope, HudSurface};
use opencode_ui::palette::{Elevate as _, Pal};
use rune::{Cx, El, Spring, SpringPair, Tracked, Transition, Tx, el, icon, row};

use crate::{App, Route};

#[cfg(not(target_arch = "wasm32"))]
pub use reel::{ReelCue, ReelTone};
pub use state::{Event, FocusState, OverlayPhase, PanelLayout};

const BROWSER_BAR_H: f32 = 44.0;
const BROWSER_BAR_PEEK_LIP: f32 = 6.0;
const BROWSER_BAR_GRACE: f32 = 8.0;

pub static FOCUS_MODE: Slot<FocusState> = Slot::new();

pub(crate) const STREAM_SCROLL_KEY: &str = "focus-stream-scroll";

/// Registers Focus Mode state, commands, Escape dismissal, and the rolling reel poll.
pub(crate) fn register(builder: &mut KernelBuilder<App>) {
    builder.register_slot(&FOCUS_MODE);
    builder.add_command(
        CommandEntry::<App>::from_key(
            "panel.focus",
            opencode_i18n::key!("rune.focus.toggle"),
            crate::commands::order::FOCUS_TOGGLE,
            toggle,
        )
        .keybind("mod+shift+e")
        .section("session")
        .when(|s| !s.narrow() && !s.settings_open() && matches!(&*s.route, Route::Session { .. }) && s.side_open()),
    );
    builder.add_command(
        CommandEntry::<App>::from_key(
            "panel.focus.overlay",
            opencode_i18n::key!("rune.focus.toggleStream"),
            crate::commands::order::FOCUS_OVERLAY_TOGGLE,
            |s, tx| {
                dispatch(s, Event::ToggleExpanded, tx);
            },
        )
        .keybind("mod+shift+s")
        .section("session")
        .when(is_active),
    );
    builder.register_escape_layer(EscapeLayer::<App>::new(
        "escape.focus_mode",
        crate::overlays::escape_band::CHROME,
        |s| {
            s.kernel
                .slots
                .try_untracked(&FOCUS_MODE)
                .and_then(FocusState::active)
                .is_some_and(|a| a.phase == OverlayPhase::Expanded)
        },
        |s, _, tx| {
            dispatch(s, Event::Escape, tx);
        },
    ));
    builder
        .schedule(crate::tick::stage::INGEST_DISPATCH, "focus_mode.poll", poll)
        .after("panels.sync_composer");
}

fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    if !is_active_untracked(s) {
        return false;
    }
    let r = reel::poll(s, now, tx);
    let t = tone::poll(s, now, tx);
    r || t
}

/// Toggles Focus Mode (requires an open side panel on a session route).
pub(crate) fn toggle(s: &mut App, tx: &mut Tx) {
    if s.narrow() || s.settings_open() || !matches!(&*s.route, Route::Session { .. }) {
        return;
    }
    if !s.side_open() && !is_active_untracked(s) {
        return;
    }
    let sidebar_was_open = *s.sidebar_open && s.shows_sidebar();
    dispatch(s, Event::Toggle { sidebar_was_open }, tx);
}

/// Enters Focus Mode directly from a fixture scene without a transaction.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn enter_for_scene(s: &mut App, phase: OverlayPhase, cue: Option<ReelCue>) {
    if *s.sidebar_open {
        *s.sidebar_open = false;
    }
    let fx = state::step(
        s.kernel.slots.get_mut(&FOCUS_MODE),
        Event::Enter { restore_sidebar: false, phase },
    );
    apply_effects(s, fx, None);
    if let Some(cue) = cue {
        s.kernel.slots.get_mut(&FOCUS_MODE).reel.seed_for_scene(cue);
    }
}

/// Dispatches an event through the Focus Mode state machine and executes its effects.
pub(crate) fn dispatch(s: &mut App, ev: Event, tx: &mut Tx) -> bool {
    let fx = state::step(s.kernel.slots.get_mut(&FOCUS_MODE), ev);
    apply_effects(s, fx, Some(tx));
    fx.handled
}

fn apply_effects(s: &mut App, fx: state::Effects, mut tx: Option<&mut Tx>) {
    let now = *s.clock;
    if fx.clear_rects
        && let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE)
    {
        st.rects.clear();
    }
    if fx.entered {
        s.kernel.slots.get_mut(&FOCUS_MODE).tone_probe.reset(tx.as_deref_mut());
        reel::on_enter(s, now, tx.as_deref_mut());
    } else if fx.exited {
        let st = s.kernel.slots.get_mut(&FOCUS_MODE);
        st.page_tone = tone::PageTone::Unknown;
        st.tone_probe.reset(tx.as_deref_mut());
        reel::on_exit(s, tx.as_deref_mut());
    }
    if fx.blur_side {
        crate::panels::blur_side_focus(s);
    }
    if let Some(tx) = tx {
        if (fx.close_sidebar && *s.sidebar_open || fx.restore_sidebar && !*s.sidebar_open)
            && s.shows_sidebar()
        {
            s.toggle_sidebar(tx);
        }
        if fx.animate_panels {
            crate::panels::state::flight::note_moved(s);
            tx.animated();
        }
        if fx.scroll_stream_bottom {
            tx.scroll_to_bottom(STREAM_SCROLL_KEY);
        }
    }
}

/// Clears Focus Mode when the side panel closes so the window never goes blank.
pub(crate) fn on_side_closed(s: &mut App, tx: &mut Tx) {
    if is_active_untracked(s) {
        dispatch(s, Event::SideClosed, tx);
    }
}

/// Collapses the expanded reply card when the user clicks the embedded browser surface.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn on_browser_pressed(s: &mut App) {
    if !is_active_untracked(s) {
        return;
    }
    let fx = state::step(s.kernel.slots.get_mut(&FOCUS_MODE), Event::BrowserPressed);
    apply_effects(s, fx, None);
}

/// Notifies Focus Mode when the user submits a prompt from the floating composer.
pub(crate) fn on_prompt_sent(s: &mut App, tx: &mut Tx) {
    if is_active_untracked(s) {
        reel::on_prompt_sent(s, tx);
        dispatch(s, Event::PromptSent, tx);
    }
}

/// Tracked check for whether Focus Mode is currently active on the routed session.
pub(crate) fn is_active(s: &App) -> bool {
    if s.narrow() || s.window.is_settings() || s.settings_open() || !s.side_open() {
        return false;
    }
    if !matches!(&*s.route, Route::Session { .. }) {
        return false;
    }
    s.kernel.slots.try_get(&FOCUS_MODE).is_some_and(FocusState::is_active)
}

/// Untracked check (used in `session_timeline_visible`, scroll tracking, and polling).
pub(crate) fn is_active_untracked(s: &App) -> bool {
    if s.narrow() || s.window.is_settings() || !matches!(Tracked::untracked(&s.route), Route::Session { .. }) {
        return false;
    }
    s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(FocusState::is_active)
}

/// Shell-level check that also verifies no error/cover panel replaces the session route.
pub(crate) fn is_active_for_shell(s: &App, p: &Pal) -> bool {
    if !is_active(s) {
        return false;
    }
    let Route::Session { id, .. } = &*s.route else {
        return false;
    };
    crate::session_state::panel(s, p, id).is_none()
}

/// Current 3-state desktop panel layout for the routed session.
pub(crate) fn current_layout(s: &App) -> PanelLayout {
    if !s.side_open() {
        PanelLayout::Closed
    } else if is_active(s) {
        PanelLayout::Expanded
    } else {
        PanelLayout::Split
    }
}

/// Cycles `Closed -> Split -> Expanded -> Closed` from the unified right-panel toggle button.
pub(crate) fn cycle_panel_layout(s: &mut App, tx: &mut Tx) {
    let next = current_layout(s).next();
    set_panel_layout(s, next, tx);
}

/// Transitions idempotently to `target` (`Closed`, `Split`, or `Expanded`) and dismisses the hover tray.
pub(crate) fn set_panel_layout(s: &mut App, target: PanelLayout, tx: &mut Tx) {
    dispatch(s, Event::TrayDismiss, tx);
    if s.narrow() || s.settings_open() || !matches!(&*s.route, Route::Session { .. }) {
        return;
    }
    match target {
        PanelLayout::Closed => {
            crate::panels::set_side_region_open(s, false, true, tx);
            if is_active_untracked(s) {
                dispatch(s, Event::Exit, tx);
            }
        }
        PanelLayout::Split => {
            if is_active_untracked(s) {
                dispatch(s, Event::Exit, tx);
            }
            crate::panels::set_side_region_open(s, true, true, tx);
        }
        PanelLayout::Expanded => {
            crate::panels::set_side_region_open(s, true, true, tx);
            if s.side_open() && !is_active_untracked(s) {
                let sidebar_was_open = *s.sidebar_open && s.shows_sidebar();
                dispatch(
                    s,
                    Event::Enter { restore_sidebar: sidebar_was_open, phase: OverlayPhase::Reel },
                    tx,
                );
            }
        }
    }
}

/// Whether the 44 pt browser address bar should auto-hide for `tab_id` (only in Focus Mode on
/// non-blank tabs while the browser engine is supported).
pub(crate) fn browser_bar_auto_hide(s: &App, tab_id: &str) -> bool {
    if !is_active(s) {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = tab_id;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let status = s.workspace_panes.browser.host.status();
        let unsupported = matches!(status, browser_pane::EngineStatus::Unsupported)
            || matches!(status, browser_pane::EngineStatus::Failed(ref f) if matches!(f.fault, browser_pane::Fault::NotPublished));
        if unsupported {
            return false;
        }
        let Ok(id) = tab_id.parse::<u64>() else {
            return false;
        };
        let Some(tab) = s.workspace_panes.browser.host.tab(id) else {
            return false;
        };
        let url = tab.url.trim();
        !url.is_empty() && !url.eq_ignore_ascii_case("about:blank")
    }
}

/// Whether the auto-hiding browser address bar is currently revealed (hovered, address/find field
/// focused, or a browser popover/popup menu is open).
pub(crate) fn browser_bar_shown(s: &App) -> bool {
    if crate::plugin_host::editors::plugin_focused(s, "browser") || s.popup.is_open() {
        return true;
    }
    let has_browser_overlay = matches!(
        &s.plugins.overlay,
        crate::plugin_host::Overlay::Popover { plugin, .. }
            | crate::plugin_host::Overlay::PillMenu { plugin, .. }
            if &**plugin == "browser"
    );
    if has_browser_overlay {
        return true;
    }
    s.kernel.slots.try_get(&FOCUS_MODE).is_some_and(|st| st.browser_bar.is_hovered())
}

/// Tracks pane-local pointer `y` to reveal/hide the browser address bar with zero wasted commits.
pub(crate) fn on_browser_pane_pointer(s: &mut App, y: f32, tab_bar_h: f32, tx: &mut Tx) {
    let currently_hovered = s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(|st| st.browser_bar.is_hovered());
    let threshold = if currently_hovered {
        tab_bar_h + BROWSER_BAR_H + BROWSER_BAR_GRACE
    } else {
        tab_bar_h + BROWSER_BAR_PEEK_LIP
    };
    let next = y <= threshold;
    if next == currently_hovered {
        tx.live_only();
        return;
    }
    dispatch(s, Event::BrowserBarHover(next), tx);
    tx.animated();
}

/// Clears browser-bar pointer hover when the cursor leaves the side pane frame.
pub(crate) fn on_browser_pane_leave(s: &mut App, tx: &mut Tx) {
    let currently_hovered = s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(|st| st.browser_bar.is_hovered());
    if !currently_hovered {
        tx.live_only();
        return;
    }
    dispatch(s, Event::BrowserBarHover(false), tx);
    tx.animated();
}

/// Wraps the unpinned 28×28 `side-toggle` in a fixed-size pinned container so hovering reveals a
/// trailing-aligned 3-icon layout picker (`Chat only`, `Split view`, `Full panel`) beneath it.
pub(crate) fn wrap_side_toggle(s: &App, p: &Pal, toggle: El, top: f32, right: f32) -> El {
    let sw = opencode_ui::style::settled_software();
    let tray_open = s.kernel.slots.try_get(&FOCUS_MODE).is_some_and(|st| st.tray.is_open());
    let active = current_layout(s);
    let tray = tray_open.then(|| {
        let item = |key: &'static str, layout: PanelLayout, glyph: &'static rune::Icon, tip: &'static str, mirror: bool| {
            let lit = active == layout;
            let glyph_el = icon(glyph, 16.0).color(if lit { p.icon } else { p.icon_muted });
            let glyph_el = if mirror { glyph_el.mirror_in_rtl() } else { glyph_el };
            el().key(key)
                .role("button")
                .label_static(tip)
                .help(tip)
                .help_side(rune::Side::Bottom)
                .size(26.0, 26.0)
                .radius(6.0)
                .center()
                .focus_inset(p)
                .fill(if lit { p.row_active } else { p.bg_base.alpha(0.0) })
                .hover(p.hover)
                .press(p.pressed)
                .child(glyph_el)
                .on_press(move |app: &mut App, tx: &mut Tx| {
                    set_panel_layout(app, layout, tx);
                })
        };
        let pill = row()
            .key("side-toggle-tray")
            .px(3.0)
            .py(3.0)
            .gap(2.0)
            .radius(9.0)
            .fill(opencode_ui::style::composer_fill(p))
            .box_shadow(Pal::ring_out(p.bg_base))
            .elevate(p.floating)
            .no_window_drag()
            .on_press(|_: &mut App| {})
            .transition(if sw {
                Transition::none()
            } else {
                Transition::offset(0.0, -4.0)
                    .combined(Transition::opacity())
                    .springs(SpringPair::new(Spring::new(0.20, 0.0), Spring::new(0.14, 0.0)))
            })
            .child(item("panel-layout-closed", PanelLayout::Closed, &crate::panels::view::LAYOUT_RIGHT, opencode_i18n::t!("rune.panel.chatOnly"), true))
            .child(item("panel-layout-split", PanelLayout::Split, &crate::panels::view::LAYOUT_RIGHT_FULL, opencode_i18n::t!("rune.panel.split"), true))
            .child(item("panel-layout-full", PanelLayout::Expanded, &crate::panels::view::LAYOUT_FULL, opencode_i18n::t!("rune.panel.full"), false));
        el().key("side-toggle-tray-bridge")
            .pin(None, Some(28.0), Some(0.0), None)
            .pt(6.0)
            .on_hover_change(|_: &mut App, _, tx| tx.live_only())
            .child(pill)
    });
    let toggle = if tray_open {
        toggle.fill(p.hover).hover(rune::Color::TRANSPARENT)
    } else {
        toggle
    };
    el().key("side-toggle-wrap")
        .size(28.0, 28.0)
        .pin(None, Some(top), Some(right), None)
        .motion(if sw { Spring::NONE } else { crate::panels::view::SIDE_SPRING })
        .hover_delays(Duration::from_millis(60), Duration::from_millis(90))
        .on_hover_change(|app: &mut App, inside: bool, tx: &mut Tx| {
            let ev = if inside { Event::TrayEnter } else { Event::TrayLeave };
            if !dispatch(app, ev, tx) {
                tx.live_only();
            }
        })
        .child(toggle)
        .children(tray)
}

fn resolve_hud(s: &App, st: &FocusState, app_dark: bool, forced: bool, reduced_transparency: bool) -> (GlassScope, bool) {
    // Non-browser panels (empty state, New Tab, blank page, review, files, terminal) always paint
    // with `p.bg_base`, so only a live non-blank browser page overrides `app_dark`.
    let panel_dark = if tone::has_live_browser_page(s) {
        st.page_tone.resolve_dark(app_dark)
    } else {
        app_dark
    };
    if forced {
        return (GlassScope::default(), panel_dark);
    }
    (
        GlassScope {
            surface: HudSurface::Frosted,
            page_dark: panel_dark,
            fallback_solid: reduced_transparency || opencode_ui::style::settled_software(),
            dense: false,
        },
        panel_dark,
    )
}

fn build_hud_pal(scope: GlassScope, panel_dark: bool, fallback_win: &Pal) -> Pal {
    if scope.is_glass() {
        let base = crate::palette::pal(panel_dark);
        glass::palette(&base, scope)
    } else if panel_dark != fallback_win.dark {
        *crate::palette::pal(panel_dark)
    } else {
        *fallback_win
    }
}

/// Active Focus Mode glass palette + thread-local guard for retained composer regions (`dock.rs`).
#[must_use]
pub(crate) struct RetainedHudPalette {
    _window: crate::view::WindowPalette,
    _glass: GlassGuard,
    pal: Pal,
}

impl Deref for RetainedHudPalette {
    type Target = Pal;
    #[inline]
    fn deref(&self) -> &Pal {
        &self.pal
    }
}

/// Resolves the window palette for retained composer splices, swapping in the active Focus Mode
/// glass palette so `editor-pad` text/caret and `submit` match dark glass even in a light window.
pub(crate) fn sync_retained_palette(s: &App, cx: &mut Cx<App>) -> RetainedHudPalette {
    let window = crate::view::WindowPalette::sync_retained(s, cx);
    let (scope, panel_dark) = if is_active_untracked(s) && s.side_open() {
        s.kernel
            .slots
            .try_untracked(&FOCUS_MODE)
            .map(|st| resolve_hud(s, st, window.dark, window.forced, cx.system_reduced_transparency()))
            .unwrap_or((GlassScope::default(), window.dark))
    } else {
        (GlassScope::default(), window.dark)
    };
    let pal = build_hud_pal(scope, panel_dark, &window);
    RetainedHudPalette { _window: window, _glass: glass::enter(scope), pal }
}

/// Active Focus Mode glass palette + thread-local guard for composer overlays (`@`, `/`, history).
#[must_use]
pub(crate) struct OverlayHudPalette {
    _glass: GlassGuard,
    pal: Pal,
}

impl Deref for OverlayHudPalette {
    type Target = Pal;
    #[inline]
    fn deref(&self) -> &Pal {
        &self.pal
    }
}

/// Enters the active Focus Mode glass scope for composer-anchored popovers (`@`, `/`, directory,
/// history) so they share the same dark-glass tint, blur, and vibrant ink as the floating composer.
pub(crate) fn enter_overlay_palette(s: &App, cx: &Cx<App>) -> OverlayHudPalette {
    enter_overlay_palette_inner(s, cx, false)
}

/// Like [`enter_overlay_palette`], using the denser near-opaque [`glass::GlassTier::Menu`] tier
/// for scannable picker and toolbar menus (model picker, agent/effort/speed pickers, `+` menu).
pub(crate) fn enter_menu_palette(s: &App, cx: &Cx<App>) -> OverlayHudPalette {
    enter_overlay_palette_inner(s, cx, true)
}

fn enter_overlay_palette_inner(s: &App, cx: &Cx<App>, dense: bool) -> OverlayHudPalette {
    let win = crate::palette::pal(s.dark(cx));
    let (mut scope, panel_dark) = if is_active(s) {
        s.kernel
            .slots
            .try_get(&FOCUS_MODE)
            .map(|st| resolve_hud(s, st, win.dark, win.forced, cx.system_reduced_transparency()))
            .unwrap_or((GlassScope::default(), win.dark))
    } else {
        (GlassScope::default(), win.dark)
    };
    if dense && scope.is_glass() {
        scope.dense = true;
    }
    let pal = build_hud_pal(scope, panel_dark, &win);
    OverlayHudPalette { _glass: glass::enter(scope), pal }
}

/// Returns `true` when window point `at` falls inside the floating composer or overlay.
pub(crate) fn point_in_floating_ui(s: &App, at: [f32; 2]) -> bool {
    s.kernel
        .slots
        .try_untracked(&FOCUS_MODE)
        .filter(|st| st.is_active())
        .is_some_and(|st| st.rects.contains(at))
}

/// Renders the floating composer and the single rolling reel pill (or expanded reply card).
pub(crate) fn floating_layer(
    s: &App,
    p: &Pal,
    cx: &mut Cx<App>,
    main_x: f32,
    measured_w: f32,
    bottom_reserve: f32,
) -> Vec<El> {
    let Route::Session { id, .. } = &*s.route else {
        return Vec::new();
    };
    let Some((active, rects)) = s.kernel.slots.try_get(&FOCUS_MODE).and_then(|st| {
        Some((st.active()?, st.rects.clone()))
    }) else {
        return Vec::new();
    };
    let total_w = if measured_w > 0.0 {
        measured_w
    } else {
        cx.layout_with("zoom", |r| r[2]).unwrap_or(1280.0)
    };
    let total_h = cx
        .layout_with("window-main", |r| r[3])
        .or_else(|| cx.layout_with("zoom", |r| r[3]))
        .unwrap_or(820.0);
    let snap = (active.phase == OverlayPhase::Expanded).then(|| stream::capture(s, id));
    let st = s.kernel.slots.get(&FOCUS_MODE);
    let (scope, panel_dark) = resolve_hud(s, st, p.dark, p.forced, cx.system_reduced_transparency());
    let _glass = glass::enter(scope);
    let hud_pal = build_hud_pal(scope, panel_dark, p);
    view::render_floating(s, &hud_pal, active, &rects, &st.reel, snap.as_ref(), view::Bounds {
        main_x,
        total_w,
        total_h,
        bottom_reserve,
    })
}
