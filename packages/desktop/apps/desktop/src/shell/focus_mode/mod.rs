//! Focus Mode integration: kernel slot, commands, Escape layer, and rolling reel poll.

pub mod reel;
pub mod state;
mod stream;
mod switcher;
mod tone;
mod variants;
mod view;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

use opencode_kernel::{CommandEntry, EscapeLayer, KernelBuilder, Slot};
use opencode_ui::glass::{self, GlassGuard, GlassScope, HudSurface};
use opencode_ui::palette::{Pal, PalGuard};
use rune::{Cx, El, Tracked, Tx, el};
use session_view::TimelineHost as _;

use crate::keymap::Bind;
use crate::{App, Route};

#[cfg(not(target_arch = "wasm32"))]
pub use reel::{ReelCue, ReelTone};
pub use state::{Event, FocusState, OverlayPhase, PanelLayout};
#[cfg(feature = "knobs")]
pub(crate) use switcher::LAYOUT_SWITCHER_KNOBS;
pub use switcher::SwitcherStyle;
pub(crate) use switcher::{
    header_slot_width, on_window_blur, on_window_press, per_pane_switcher,
    side_toggle_slot_expanded, style_untracked, tray_aim_active, watch_tray_pointer,
    wrap_side_toggle,
};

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
        .when(|s| s.settings.full_panel() && !s.narrow() && !s.settings_open() && matches!(&*s.route, Route::Session { .. }) && s.side_open()),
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
        .section("session")
        .when(is_active),
    );
    let in_desktop_session = |s: &App| s.settings.full_panel() && !s.narrow() && !s.settings_open() && matches!(&*s.route, Route::Session { .. });
    builder.add_command(
        CommandEntry::<App>::from_key(
            "panel.chatOnly",
            opencode_i18n::key!("rune.panel.chatOnly"),
            crate::commands::order::PANEL_CHAT_ONLY,
            |s, tx| set_panel_layout(s, PanelLayout::Closed, tx),
        )
        .bind_id(Bind::PanelChatOnly.id())
        .section("session")
        .when(in_desktop_session),
    );
    builder.add_command(
        CommandEntry::<App>::from_key(
            "panel.split",
            opencode_i18n::key!("rune.panel.split"),
            crate::commands::order::PANEL_SPLIT,
            |s, tx| set_panel_layout(s, PanelLayout::Split, tx),
        )
        .bind_id(Bind::PanelSplit.id())
        .section("session")
        .when(in_desktop_session),
    );
    builder.add_command(
        CommandEntry::<App>::from_key(
            "panel.full",
            opencode_i18n::key!("rune.panel.full"),
            crate::commands::order::PANEL_FULL,
            |s, tx| set_panel_layout(s, PanelLayout::Expanded, tx),
        )
        .bind_id(Bind::PanelFull.id())
        .section("session")
        .when(in_desktop_session),
    );
    builder.register_escape_layer(EscapeLayer::<App>::new(
        "escape.layout_switcher",
        crate::overlays::escape_band::CHROME,
        |s| s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(|st| st.tray.is_open()),
        |s, _, tx| {
            dismiss_tray(s, tx);
        },
    ));
    builder.register_escape_layer(
        EscapeLayer::<App>::new(
            "escape.focus_mode",
            crate::overlays::escape_band::CHROME,
            |s| {
                is_active_untracked(s)
                    && !s.settings_open()
                    && s.kernel
                        .slots
                        .try_untracked(&FOCUS_MODE)
                        .and_then(FocusState::active)
                        .is_some_and(|a| a.phase == OverlayPhase::Expanded)
            },
            |s, _, tx| {
                dispatch(s, Event::Escape, tx);
            },
        )
        .after("escape.layout_switcher"),
    );
    builder
        .schedule(crate::tick::stage::INGEST_DISPATCH, "focus_mode.poll", poll)
        .after("panels.sync_composer");
    // After `tick.stream`, so a reply change animates in the commit that lands it, not the next.
    builder.schedule(crate::tick::stage::DERIVE_TIMELINE, "focus_mode.expanded_sync", |s, _, tx| {
        sync_expanded_transcript(s, Some(tx));
        false
    });
    #[cfg(not(target_arch = "wasm32"))]
    builder
        .schedule(crate::tick::stage::REACT_PANELS, "focus_mode.tone", tone::poll)
        .after("browse_bridge.poll");
}

fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let full_panel = Tracked::untracked(&s.settings).full_panel();
    opencode_ui::keymap::set_panel_layout_enabled(full_panel);
    let style_changed = switcher::poll_style(s, tx);
    let aim_closed = switcher::poll_tray_aim(s, now, tx);
    if !full_panel
        && s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(FocusState::is_active)
    {
        dispatch(s, Event::SideClosed, tx);
        return true;
    }
    if !is_active_untracked(s) {
        clear_expanded_sync(s);
        return aim_closed | style_changed;
    }
    aim_closed | style_changed | reel::poll(s, now, tx)
}

fn clear_expanded_sync(s: &App) {
    if let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE) {
        st.body_scroll.set(state::BodyScroll::Fits);
        if st.expanded_sync.get() != state::ExpandedSync::Idle {
            st.expanded_sync.set(state::ExpandedSync::Idle);
        }
    }
}

fn sync_expanded_transcript(s: &App, tx: Option<&mut Tx>) {
    let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE) else {
        return;
    };
    if !st.active().is_some_and(|a| a.phase == OverlayPhase::Expanded) {
        if st.expanded_sync.get() != state::ExpandedSync::Idle {
            st.expanded_sync.set(state::ExpandedSync::Idle);
        }
        return;
    }
    let Route::Session { id, .. } = Tracked::untracked(&s.route) else {
        return;
    };
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    let session_hash = h.finish();
    let version = s.own_transcript_version(id);
    let prev = st.expanded_sync.replace(state::ExpandedSync::Seen { session_hash, version });
    let Some(tx) = tx else {
        return;
    };
    let quiet = s.reduced_motion() || s.software_decorative_reduced();
    if matches!(
        prev,
        state::ExpandedSync::Seen { session_hash: ph, version: pv }
            if ph == session_hash && pv != version
    ) && !quiet
        && s.smooth_timeline()
    {
        tx.animated();
        tx.follow_edge();
    }
}

/// Whether `tone` currently has an armed probe wake (read strictly untracked).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn tone_wake_active(s: &App) -> bool {
    tone::wake_active(s)
}

/// Toggles Focus Mode (requires an open side panel on a session route).
pub(crate) fn toggle(s: &mut App, tx: &mut Tx) {
    if !Tracked::untracked(&s.settings).full_panel() || s.narrow() || s.settings_open() || !matches!(&*s.route, Route::Session { .. }) {
        return;
    }
    if !s.side_open() && !is_active_untracked(s) {
        return;
    }
    if !is_active_untracked(s) && let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE) { st.record_before_full(PanelLayout::Split); }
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
        st.switcher_rect.set(None);
    }
    if fx.clear_tray_aim {
        switcher::clear_aim(s, tx.as_deref_mut());
    }
    if fx.entered {
        tone::on_enter(s, tx.as_deref_mut());
        reel::on_enter(s, now, tx.as_deref_mut());
    } else if fx.exited {
        s.kernel.slots.get_mut(&FOCUS_MODE).page_tone = tone::PageTone::Unknown;
        tone::on_exit(s, tx.as_deref_mut());
        reel::on_exit(s, tx.as_deref_mut());
    }
    let expanded = s.kernel.slots.try_untracked(&FOCUS_MODE).and_then(FocusState::active).is_some_and(|a| a.phase == OverlayPhase::Expanded);
    reel::set_expanded(s, expanded, tx.as_deref_mut());
    if fx.exited || !expanded {
        clear_expanded_sync(s);
    } else if fx.scroll_stream_bottom {
        sync_expanded_transcript(s, None);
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
            tx.unclipped_flights();
        }
        if fx.animate_overlay && !(s.reduced_motion() || s.software_decorative_reduced()) {
            tx.animated();
            tx.follow_edge();
        }
        if fx.scroll_stream_bottom {
            tx.scroll_to_bottom(STREAM_SCROLL_KEY);
        }
    }
}

/// Dismisses the hover layout tray while open (suppressing it until the pointer leaves).
pub(crate) fn dismiss_tray(s: &mut App, tx: &mut Tx) {
    if s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(|st| st.tray.is_open()) {
        let ev = switcher::dismiss_event(s);
        dispatch(s, ev, tx);
    }
}

/// Clears Focus Mode when the side panel closes so the window never goes blank.
pub(crate) fn on_side_closed(s: &mut App, tx: &mut Tx) {
    if s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(FocusState::is_active) {
        dispatch(s, Event::SideClosed, tx);
    }
}

/// Collapses the expanded reply card when the user clicks the embedded browser surface.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn on_browser_pressed(s: &mut App) {
    switcher::dismiss_for_browser(s);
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
    if !s.settings.full_panel() || s.narrow() || s.window.is_settings() || s.settings_open() || !s.side_open() {
        return false;
    }
    let Route::Session { id, .. } = &*s.route else {
        return false;
    };
    s.kernel.slots.try_get(&FOCUS_MODE).is_some_and(FocusState::is_active)
        && crate::session_state::view(s, id) == crate::session_state::View::Session
}

/// Untracked check (used in `session_timeline_visible`, scroll tracking, and polling).
pub(crate) fn is_active_untracked(s: &App) -> bool {
    if !Tracked::untracked(&s.settings).full_panel()
        || s.narrow()
        || s.window.is_settings()
        || !matches!(Tracked::untracked(&s.route), Route::Session { .. })
    {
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

/// Toggles `Closed <-> Split`, expands to `Expanded` on Alt-click, and returns from `Expanded` to the prior layout.
pub(crate) fn toggle_last_layout(s: &mut App, from_toggle: bool, tx: &mut Tx) -> bool {
    if !Tracked::untracked(&s.settings).full_panel() { return false; }
    let (cur, m) = (current_layout(s), tx.mods());
    let expand = from_toggle && m.alt && !m.cmd && !m.ctrl && !m.shift;
    let style = style_untracked(s);
    if from_toggle && style == SwitcherStyle::ClickPill {
        if expand {
            set_panel_layout_inner(s, PanelLayout::Expanded, from_toggle, tx);
            tx.animated();
            return true;
        }
        let open = s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(|st| st.tray.is_open_for(SwitcherStyle::ClickPill));
        dispatch(s, if open { Event::TrayClose } else { Event::TrayEnter(SwitcherStyle::ClickPill) }, tx);
        tx.animated();
        return true;
    }
    let before = s.kernel.slots.try_untracked(&FOCUS_MODE).map(|st| st.before_full.get()).unwrap_or_default();
    set_panel_layout_inner(s, before.toggle_target(cur, expand), from_toggle, tx);
    if from_toggle && style == SwitcherStyle::HoverPill {
        dispatch(s, Event::TraySuppress(SwitcherStyle::HoverPill), tx);
        tx.animated();
    }
    true
}

/// Transitions idempotently to `target` (`Closed`, `Split`, or `Expanded`) and dismisses the hover tray.
pub(crate) fn set_panel_layout(s: &mut App, target: PanelLayout, tx: &mut Tx) {
    set_panel_layout_inner(s, target, false, tx);
}

fn set_panel_layout_inner(s: &mut App, target: PanelLayout, from_toggle: bool, tx: &mut Tx) {
    let dismiss = switcher::dismiss_event(s);
    dispatch(s, dismiss, tx);
    if s.narrow() || s.settings_open() || !matches!(&*s.route, Route::Session { .. }) { return; }
    let cur = current_layout(s);
    if target == PanelLayout::Expanded && let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE) { st.record_before_full(cur); }
    match target {
        PanelLayout::Closed => {
            crate::panels::set_side_region_open(s, false, from_toggle, tx);
            if is_active_untracked(s) { dispatch(s, Event::Exit, tx); }
        }
        PanelLayout::Split => {
            if is_active_untracked(s) { dispatch(s, Event::Exit, tx); }
            crate::panels::set_side_region_open(s, true, true, tx);
        }
        PanelLayout::Expanded => {
            crate::panels::set_side_region_open(s, true, true, tx);
            if s.side_open() && !is_active_untracked(s) {
                let sidebar_was_open = *s.sidebar_open && s.shows_sidebar();
                dispatch(s, Event::Enter { restore_sidebar: sidebar_was_open, phase: OverlayPhase::Reel }, tx);
            }
        }
    }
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

fn build_hud_pal(scope: GlassScope, panel_dark: bool) -> Arc<Pal> {
    let base = crate::palette::pal(panel_dark);
    if scope.is_glass() { Arc::new(glass::palette(&base, scope)) } else { base }
}

/// Active Focus Mode glass palette + thread-local guard for retained composer regions (`dock.rs`).
#[must_use]
pub(crate) struct RetainedHudPalette {
    _pal: PalGuard,
    _glass: GlassGuard,
    _window: crate::view::WindowPalette,
    pal: Arc<Pal>,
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
    let (scope, panel_dark) = if is_active_untracked(s) && s.side_open() && !s.settings_open() {
        s.kernel
            .slots
            .try_untracked(&FOCUS_MODE)
            .map(|st| resolve_hud(s, st, window.dark, window.forced, cx.system_reduced_transparency()))
            .unwrap_or((GlassScope::default(), window.dark))
    } else {
        (GlassScope::default(), window.dark)
    };
    let pal = build_hud_pal(scope, panel_dark);
    let _glass = glass::enter(scope);
    let _pal = crate::palette::enter(&pal);
    RetainedHudPalette { _pal, _glass, _window: window, pal }
}

/// Active Focus Mode glass palette + thread-local guard for composer overlays (`@`, `/`, history).
#[must_use]
pub(crate) struct OverlayHudPalette {
    _pal: PalGuard,
    _glass: GlassGuard,
    pal: Arc<Pal>,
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
    enter_overlay_palette_inner(s, cx, false, false)
}

/// Like [`enter_overlay_palette`], using [`glass::GlassTier::Menu`]
/// for scannable picker and toolbar menus (model picker, agent/effort/speed pickers, `+` menu).
pub(crate) fn enter_menu_palette(s: &App, cx: &Cx<App>) -> OverlayHudPalette {
    enter_overlay_palette_inner(s, cx, true, false)
}

/// Like [`enter_menu_palette`] for menus over app chrome (the `side-toggle` tray in the panel
/// header), which follow the window theme instead of the page tone under the composer.
fn enter_chrome_menu_palette(s: &App, cx: &Cx<App>) -> OverlayHudPalette {
    enter_overlay_palette_inner(s, cx, true, true)
}

fn enter_overlay_palette_inner(s: &App, cx: &Cx<App>, dense: bool, over_chrome: bool) -> OverlayHudPalette {
    let win = crate::palette::pal(s.dark(cx));
    let (mut scope, mut panel_dark) = if is_active(s) {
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
    if over_chrome {
        scope.page_dark = win.dark;
        panel_dark = win.dark;
    }
    let pal = if scope.is_glass() || panel_dark != win.dark {
        build_hud_pal(scope, panel_dark)
    } else {
        win
    };
    let _glass = glass::enter(scope);
    let _pal = crate::palette::enter(&pal);
    OverlayHudPalette { _pal, _glass, pal }
}

/// Returns `true` when window point `at` falls inside the floating composer or overlay.
pub(crate) fn point_in_floating_ui(s: &App, at: [f32; 2]) -> bool {
    is_active_untracked(s)
        && !s.settings_open()
        && s.kernel
            .slots
            .try_untracked(&FOCUS_MODE)
            .is_some_and(|st| st.rects.contains(at))
}

/// Renders the floating composer and the single rolling reel pill (or expanded reply card),
/// keeping the composer mounted and gliding to the resting panel center during `Leaving`.
pub(crate) fn floating_layer(
    s: &App,
    p: &Pal,
    cx: &mut Cx<App>,
    main_x: f32,
    measured_w: f32,
    bottom_reserve: f32,
    leaving_w: Option<f32>,
) -> Vec<El> {
    let Route::Session { id, .. } = &*s.route else {
        return Vec::new();
    };
    let Some(st) = s.kernel.slots.try_get(&FOCUS_MODE) else {
        return Vec::new();
    };
    let rects = st.rects.clone();
    if let Some(hold_w) = leaving_w {
        if crate::session_state::panel(s, p, id).is_some() {
            return Vec::new();
        }
        return view::render_floating(
            s,
            p,
            &rects,
            view::LayerState::Leaving { hold_w },
            view::Bounds { main_x, total_w: 0.0, total_h: 0.0, bottom_reserve },
        );
    }
    let Some(active) = st.active() else {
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
    let (scope, panel_dark) = resolve_hud(s, st, p.dark, p.forced, cx.system_reduced_transparency());
    let hud_pal = build_hud_pal(scope, panel_dark);
    let _glass = glass::enter(scope);
    let _pal = crate::palette::enter(&hud_pal);
    let mut els = view::render_floating(
        s,
        &hud_pal,
        &rects,
        view::LayerState::Active { active, reel: &st.reel, session_id: id },
        view::Bounds { main_x, total_w, total_h, bottom_reserve },
    );
    let drop_size = ((total_w - main_x).max(0.0), (total_h - bottom_reserve).max(0.0));
    els.push(
        el().key("focus-drop-wrap")
            .pin(Some(main_x), Some(0.0), Some(0.0), Some(bottom_reserve))
            .inert()
            .child(crate::dropzone::overlay(s, &hud_pal, drop_size)),
    );
    els
}
