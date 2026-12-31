//! Focus Mode integration: kernel slot, commands, Escape layer, and rolling reel poll.

pub mod reel;
pub mod state;
mod stream;
mod tone;
mod variants;
mod view;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;
use std::time::Duration;

use opencode_kernel::{CommandEntry, EscapeLayer, KernelBuilder, Slot};
use opencode_ui::focus::FocusExt;
use opencode_ui::glass::{self, GlassGuard, GlassScope, GlassTier, HudSurface};
use opencode_ui::palette::{Elevate as _, Pal, PalGuard};
use rune::{Cx, El, Spring, SpringPair, Tracked, Transition, Tx, el, icon, row};
use session_view::TimelineHost as _;

use crate::keymap::Bind;
use crate::{App, Route};

#[cfg(not(target_arch = "wasm32"))]
pub use reel::{ReelCue, ReelTone};
pub use state::{Event, FocusState, OverlayPhase, PanelLayout};

pub static FOCUS_MODE: Slot<FocusState> = Slot::new();

pub(crate) const STREAM_SCROLL_KEY: &str = "focus-stream-scroll";
const TRAY_AIM_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x6f63_5f74_7261_7960);
const TRAY_AIM_SECS: f64 = 0.35;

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
    ));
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
    let aim_closed = poll_tray_aim(s, now, tx);
    if !full_panel
        && s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(FocusState::is_active)
    {
        dispatch(s, Event::SideClosed, tx);
        return true;
    }
    if !is_active_untracked(s) {
        clear_expanded_sync(s);
        return aim_closed;
    }
    aim_closed | reel::poll(s, now, tx)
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

fn step_tray_aim(s: &App, ev: state::AimEvent) -> state::AimEffect {
    let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE) else {
        return state::AimEffect::None;
    };
    let mut aim = st.tray_aim.get();
    let fx = aim.step(ev, TRAY_AIM_SECS);
    st.tray_aim.set(aim);
    fx
}

fn apply_aim_effect(s: &mut App, fx: state::AimEffect, tx: &mut Tx) -> bool {
    match fx {
        state::AimEffect::None => false,
        state::AimEffect::WakeAt(due) => {
            tx.wake_at_key(TRAY_AIM_WAKE_KEY, due);
            false
        }
        state::AimEffect::CancelWake => {
            tx.cancel_wake(TRAY_AIM_WAKE_KEY);
            false
        }
        state::AimEffect::CloseTray { cancel_wake } => {
            if cancel_wake {
                tx.cancel_wake(TRAY_AIM_WAKE_KEY);
            }
            if s.kernel
                .slots
                .try_untracked(&FOCUS_MODE)
                .is_some_and(|st| st.tray != state::ToggleTray::Closed)
            {
                dispatch(s, Event::TrayLeave, tx)
            } else {
                false
            }
        }
    }
}

fn poll_tray_aim(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let fx = step_tray_aim(s, state::AimEvent::Tick { now });
    apply_aim_effect(s, fx, tx)
}

/// Whether `side-toggle-tray` is currently held open inside its safe-triangle aim window (read
/// strictly untracked so tick-cadence fast exit never skips the one-shot close wake).
pub(crate) fn tray_aim_active(s: &App) -> bool {
    s.kernel
        .slots
        .try_untracked(&FOCUS_MODE)
        .is_some_and(|st| st.tray_aim.get().is_aiming())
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
    }
    if fx.clear_tray_aim
        && let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE)
        && st.tray_aim.replace(state::TrayAim::default()).is_aiming()
        && let Some(tx) = tx.as_deref_mut()
    {
        tx.cancel_wake(TRAY_AIM_WAKE_KEY);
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
    if s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(|st| st.tray.is_open()) { dispatch(s, Event::TrayDismiss, tx); }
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
    let before = s.kernel.slots.try_untracked(&FOCUS_MODE).map(|st| st.before_full.get()).unwrap_or_default();
    set_panel_layout_inner(s, before.toggle_target(cur, expand), from_toggle, tx);
    true
}

/// Transitions idempotently to `target` (`Closed`, `Split`, or `Expanded`) and dismisses the hover tray.
pub(crate) fn set_panel_layout(s: &mut App, target: PanelLayout, tx: &mut Tx) {
    set_panel_layout_inner(s, target, false, tx);
}

fn set_panel_layout_inner(s: &mut App, target: PanelLayout, from_toggle: bool, tx: &mut Tx) {
    dispatch(s, Event::TrayDismiss, tx);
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

/// Wraps the unpinned 28×28 `side-toggle` in a fixed-size pinned container so hovering reveals a
/// trailing-aligned 3-icon layout picker (`Chat only`, `Split view`, `Full panel`) beneath it.
pub(crate) fn wrap_side_toggle(s: &App, p: &Pal, cx: &Cx<App>, toggle: El, top: f32, right: f32, resizing: bool) -> El {
    let sw = opencode_ui::style::settled_software();
    let snap = sw || resizing;
    let apply_motion = |node: El| if snap { node.motion(Spring::NONE).instant_changes() } else { node.motion(crate::panels::view::SIDE_SPRING) };
    let full_panel = s.settings.full_panel();
    opencode_ui::keymap::set_panel_layout_enabled(full_panel);
    if !full_panel {
        return apply_motion(toggle.pin(None, Some(top), Some(right), None));
    }
    let quiet = sw || s.reduced_motion();
    let tray_open = s.kernel.slots.try_get(&FOCUS_MODE).is_some_and(|st| st.tray.is_open());
    let active = current_layout(s);
    let tray = tray_open.then(|| {
        let hud = is_active(s).then(|| enter_chrome_menu_palette(s, cx));
        let tp: &Pal = hud.as_deref().unwrap_or(p);
        let item = |key: &'static str, layout: PanelLayout, glyph: &'static rune::Icon, tip: &'static str, bind: Bind, mirror: bool| {
            let lit = active == layout;
            let glyph_el = icon(glyph, 16.0).color(if lit { tp.icon } else { tp.icon_muted });
            let glyph_el = if mirror { glyph_el.mirror_in_rtl() } else { glyph_el };
            el().key(key)
                .role("button")
                .label_static(tip)
                .help(tip)
                .help_keys(bind.keycaps())
                .help_side(rune::Side::Bottom)
                .size(26.0, 26.0)
                .radius(6.0)
                .center()
                .focus_inset(tp)
                .fill(if lit { tp.row_active } else { tp.bg_base.alpha(0.0) })
                .hover(tp.hover)
                .press(tp.pressed)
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
            .radius(9.0);
        let pill = if glass::is_active() {
            glass::apply(pill, GlassTier::Menu)
        } else {
            pill.fill(opencode_ui::style::composer_fill(tp))
                .box_shadow(Pal::ring_out(tp.bg_base))
                .elevate(tp.floating)
        }
        .no_window_drag()
        .on_press(|_: &mut App| {})
        .on_layout_tx(|app: &mut App, rect, tx| {
            let _ = step_tray_aim(app, state::AimEvent::TrayLayout(rect));
            tx.live_only();
        })
        .child(item("panel-layout-closed", PanelLayout::Closed, &crate::panels::view::LAYOUT_RIGHT, opencode_i18n::t!("rune.panel.chatOnly"), Bind::PanelChatOnly, true))
        .child(item("panel-layout-split", PanelLayout::Split, &crate::panels::view::LAYOUT_RIGHT_FULL, opencode_i18n::t!("rune.panel.split"), Bind::PanelSplit, true))
        .child(item("panel-layout-full", PanelLayout::Expanded, &crate::panels::view::LAYOUT_FULL, opencode_i18n::t!("rune.panel.full"), Bind::PanelFull, false));
        el().key("side-toggle-tray-bridge")
            .pin(None, Some(28.0), Some(0.0), None)
            .pt(6.0)
            .transition(if quiet {
                Transition::none()
            } else {
                Transition::offset(0.0, -4.0)
                    .combined(Transition::opacity())
                    .springs(SpringPair::new(Spring::new(0.20, 0.0), Spring::new(0.14, 0.0)))
            })
            .on_hover_change(|app: &mut App, inside: bool, tx: &mut Tx| {
                if inside {
                    let _ = step_tray_aim(app, state::AimEvent::TrayEnter);
                }
                tx.live_only();
            })
            .on_pointer_move_local(|app: &mut App, ev: rune::PointerEvent, tx: &mut Tx| {
                let _ = step_tray_aim(app, state::AimEvent::TrayMove([ev.window_x, ev.window_y]));
                tx.live_only();
            })
            .child(pill)
    });
    let toggle = if tray_open {
        toggle
            .fill(p.hover)
            .on_layout_tx(|app: &mut App, rect, tx| {
                let _ = step_tray_aim(app, state::AimEvent::TriggerLayout(rect));
                tx.live_only();
            })
            .on_pointer_move_local(|app: &mut App, ev: rune::PointerEvent, tx: &mut Tx| {
                let _ = step_tray_aim(app, state::AimEvent::TriggerMove([ev.window_x, ev.window_y]));
                tx.live_only();
            })
    } else {
        toggle
    };
    apply_motion(el().key("side-toggle-wrap").size(28.0, 28.0).pin(None, Some(top), Some(right), None).no_window_drag())
        .hover_delays(Duration::from_millis(if tray_open { 0 } else { 60 }), Duration::from_millis(60))
        .on_hover_change(|app: &mut App, inside: bool, tx: &mut Tx| {
            let changed = if inside {
                let fx = step_tray_aim(app, state::AimEvent::WrapEnter);
                let entered = app
                    .kernel
                    .slots
                    .try_untracked(&FOCUS_MODE)
                    .is_some_and(|st| st.tray == state::ToggleTray::Closed);
                apply_aim_effect(app, fx, tx) | (entered && dispatch(app, Event::TrayEnter, tx))
            } else {
                let tray_open = app
                    .kernel
                    .slots
                    .try_untracked(&FOCUS_MODE)
                    .is_some_and(|st| st.tray.is_open());
                let fx = step_tray_aim(app, state::AimEvent::WrapLeave { tray_open, now: tx.clock() });
                apply_aim_effect(app, fx, tx)
            };
            if !changed {
                tx.live_only();
            }
        })
        .child(toggle)
        .children(tray)
}

/// Observes pointer motion across `window` only while `side-toggle-tray` is open so diagonal moves
/// through the safe triangle keep the tray open without intercepting clicks on controls underneath.
pub(crate) fn watch_tray_pointer(s: &App, host: El) -> El {
    if !s.settings.full_panel() || !s.kernel.slots.try_get(&FOCUS_MODE).is_some_and(|st| st.tray.is_open()) {
        return host;
    }
    host.on_pointer_move_local(|app: &mut App, ev: rune::PointerEvent, tx: &mut Tx| {
        let fx = step_tray_aim(
            app,
            state::AimEvent::RootMove { pt: [ev.window_x, ev.window_y], now: tx.clock() },
        );
        if !apply_aim_effect(app, fx, tx) {
            tx.live_only();
        }
    })
    .on_hover_change(|app: &mut App, inside: bool, tx: &mut Tx| {
        if inside {
            tx.live_only();
            return;
        }
        let fx = step_tray_aim(app, state::AimEvent::RootLeave);
        if !apply_aim_effect(app, fx, tx) {
            tx.live_only();
        }
    })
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
