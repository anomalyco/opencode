//! Layout switcher chrome for `side-toggle`: the live style knob (`00` pop-down, `01` inline
//! hover pill, `03` per-pane actions, `04` click-to-unfold inline pill), the `TrayAim`
//! safe-triangle state machine, and outside-press / blur / browser dismissals.

use std::time::Duration;

use opencode_ui::focus::FocusExt;
use opencode_ui::glass::{self, GlassTier};
use opencode_ui::keymap::Bind;
use opencode_ui::palette::{Elevate as _, Pal};
use rune::{Cx, El, Icon, Spring, SpringPair, Transition, Tx, WakeKey, el, icon, row};
#[cfg(feature = "knobs")]
use rune::Tracked;
use rune_theme_opencode::icons as ic;
#[cfg(feature = "knobs")]
use rune_knobs::{Group, Knob};
use session_view::TimelineHost as _;

use super::state::{AimEffect, AimEvent, Event, PanelLayout, ToggleTray, TrayAim};
use super::FOCUS_MODE;
use crate::App;

/// Live layout-switcher concept choice. Stored in `rune.dev` so it survives restarts.
#[cfg(feature = "knobs")]
pub(crate) const LAYOUT_SWITCHER: Knob = Knob::choice(
    "Layout switcher",
    &["00 Pop-down", "01 Hover pill", "03 Per-pane", "04 Click pill"],
    0,
)
.label("Style")
.about("Layout switcher style over the right-panel toggle")
.hints(&[
    "Hover pop-down tray below the toggle (baseline)",
    "Hover inline pill that unfolds leftward at the same height",
    "Always-visible per-pane split/expand and close actions",
    "Click the toggle to unfold the inline pill, then pick a layout",
]);

/// `rune-knobs` group for the layout switcher concept choice.
#[cfg(feature = "knobs")]
pub(crate) const LAYOUT_SWITCHER_KNOBS: Group =
    Group::new("Layout switcher", "window", &[LAYOUT_SWITCHER]).under("Experimental");

const TRAY_AIM_WAKE_KEY: WakeKey = WakeKey::new(0x6f63_5f74_7261_7960);
const TRAY_AIM_SECS: f64 = 0.35;
const INLINE_HOVER_OPEN_MS: u64 = 260;
const INLINE_HOVER_CLOSE_MS: u64 = 160;
const INLINE_PILL_W: f32 = 86.0;
const INLINE_PILL_H: f32 = 28.0;
const INLINE_SPRING: Spring = Spring::new(0.16, 0.0);

/// Active layout-switcher concept, driven by the `Layout switcher` knob.
#[cfg_attr(not(feature = "knobs"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SwitcherStyle {
    #[default]
    PopDown,
    HoverPill,
    PerPane,
    ClickPill,
}

impl SwitcherStyle {
    #[cfg(feature = "knobs")]
    fn from_knob(v: f32) -> Self {
        match v.round() as i32 {
            1 => Self::HoverPill,
            2 => Self::PerPane,
            3 => Self::ClickPill,
            _ => Self::PopDown,
        }
    }
}

/// Active layout-switcher concept from the live knob (tracked render read).
#[cfg(feature = "knobs")]
pub(crate) fn style(s: &App) -> SwitcherStyle { SwitcherStyle::from_knob(s.diag.knobs.get(&LAYOUT_SWITCHER)) }

/// Active layout-switcher concept from the live knob (tracked render read).
#[cfg(not(feature = "knobs"))]
pub(crate) fn style(_s: &App) -> SwitcherStyle { SwitcherStyle::PopDown }

/// Active layout-switcher concept for event handlers and host hooks (untracked).
#[cfg(feature = "knobs")]
pub(crate) fn style_untracked(s: &App) -> SwitcherStyle {
    SwitcherStyle::from_knob(Tracked::untracked(&s.diag.knobs).get(&LAYOUT_SWITCHER))
}

/// Active layout-switcher concept for event handlers and host hooks (untracked).
#[cfg(not(feature = "knobs"))]
pub(crate) fn style_untracked(_s: &App) -> SwitcherStyle { SwitcherStyle::PopDown }

/// Whether Concept `03` owns the trailing switcher slot (two overlaid action buttons).
pub(crate) fn per_pane_switcher(s: &App) -> bool {
    s.settings.full_panel() && s.side_open() && style(s) == SwitcherStyle::PerPane
}

/// Whether the trailing `side-toggle-slot` reports an expanded popup. Concept `04` unfolds the
/// inline pill on click, so the slot follows its open state; every other style stays expanded.
pub(crate) fn side_toggle_slot_expanded(s: &App) -> bool {
    if !s.settings.full_panel() || style(s) != SwitcherStyle::ClickPill { return true; }
    s.kernel.slots.try_get(&FOCUS_MODE).is_some_and(|st| st.tray.is_open_for(SwitcherStyle::ClickPill))
}

/// Width the session header reserves for the floating switcher (`ml(-8)` leaves 28 or 58 net).
pub(crate) fn header_slot_width(s: &App) -> f32 {
    if per_pane_switcher(s) { 66.0 } else { 36.0 }
}

/// Event that dismisses the open switcher for the active style (`04` closes, others suppress).
pub(super) fn dismiss_event(s: &App) -> Event {
    if style_untracked(s) == SwitcherStyle::ClickPill { Event::TrayClose } else { Event::TrayDismiss }
}

/// Closes any open or suppressed tray whose recorded style differs from the live knob and
/// cancels the aim wake. Never called during render.
pub(super) fn poll_style(s: &mut App, tx: &mut Tx) -> bool {
    let active_style = style_untracked(s);
    let stale = s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(|st| {
        st.tray.style().is_some_and(|cur| cur != active_style)
    });
    if !stale { return false; }
    let changed = super::dispatch(s, Event::TrayClose, tx);
    clear_aim(s, Some(tx));
    changed
}

/// Resets the safe-triangle aim state, clears the recorded pill rect, and cancels any wake.
pub(super) fn clear_aim(s: &App, tx: Option<&mut Tx>) {
    let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE) else { return; };
    st.switcher_rect.set(None);
    if st.tray_aim.replace(TrayAim::default()).is_aiming() && let Some(tx) = tx {
        tx.cancel_wake(TRAY_AIM_WAKE_KEY);
    }
}

/// Dismisses the click-to-unfold pill when an embedded browser surface takes a press.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn dismiss_for_browser(s: &mut App) {
    if style_untracked(s) != SwitcherStyle::ClickPill { return; }
    let open = s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(|st| st.tray.is_open_for(SwitcherStyle::ClickPill));
    if !open { return; }
    let fx = super::state::step(s.kernel.slots.get_mut(&FOCUS_MODE), Event::TrayClose);
    super::apply_effects(s, fx, None);
}

/// Closes the click-to-unfold pill when a press lands outside its recorded rect (passive).
pub(crate) fn on_window_press(s: &mut App, at: [f32; 2], tx: &mut Tx) -> bool {
    if style_untracked(s) != SwitcherStyle::ClickPill { return false; }
    let outside = {
        let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE) else { return false; };
        if !st.tray.is_open_for(SwitcherStyle::ClickPill) { return false; }
        st.switcher_rect.get().is_some_and(|r| {
            !(r[2] > 0.0 && r[3] > 0.0 && at[0] >= r[0] && at[0] <= r[0] + r[2] && at[1] >= r[1] && at[1] <= r[1] + r[3])
        })
    };
    outside && super::dispatch(s, Event::TrayClose, tx)
}

/// Closes the inline switcher when the window loses focus.
pub(crate) fn on_window_blur(s: &mut App, tx: &mut Tx) -> bool {
    let style = style_untracked(s);
    if !matches!(style, SwitcherStyle::HoverPill | SwitcherStyle::ClickPill) { return false; }
    let visible = s.kernel.slots.try_untracked(&FOCUS_MODE).is_some_and(|st| st.tray.style() == Some(style));
    visible && super::dispatch(s, Event::TrayClose, tx)
}

// ---------------------------------------------------------------------------------------------
// Safe-triangle aim state machine (`00` pop-down)

fn step_tray_aim(s: &App, ev: AimEvent) -> AimEffect {
    let Some(st) = s.kernel.slots.try_untracked(&FOCUS_MODE) else {
        return AimEffect::None;
    };
    let mut aim = st.tray_aim.get();
    let fx = aim.step(ev, TRAY_AIM_SECS);
    st.tray_aim.set(aim);
    fx
}

fn apply_aim_effect(s: &mut App, fx: AimEffect, tx: &mut Tx) -> bool {
    match fx {
        AimEffect::None => false,
        AimEffect::WakeAt(due) => {
            tx.wake_at_key(TRAY_AIM_WAKE_KEY, due);
            false
        }
        AimEffect::CancelWake => {
            tx.cancel_wake(TRAY_AIM_WAKE_KEY);
            false
        }
        AimEffect::CloseTray { cancel_wake } => {
            if cancel_wake {
                tx.cancel_wake(TRAY_AIM_WAKE_KEY);
            }
            if s.kernel
                .slots
                .try_untracked(&FOCUS_MODE)
                .is_some_and(|st| st.tray != ToggleTray::Closed)
            {
                super::dispatch(s, Event::TrayLeave, tx)
            } else {
                false
            }
        }
    }
}

pub(super) fn poll_tray_aim(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let fx = step_tray_aim(s, AimEvent::Tick { now });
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

// ---------------------------------------------------------------------------------------------
// Rendering

/// Wraps the unpinned 28×28 `side-toggle` in a pinned container that renders the active layout
/// switcher concept (`00` pop-down, `01` inline hover pill, `03` per-pane, `04` click pill).
pub(crate) fn wrap_side_toggle(s: &App, p: &Pal, cx: &Cx<App>, toggle: El, top: f32, right: f32, resizing: bool) -> El {
    let sw = opencode_ui::style::settled_software();
    let snap = sw || resizing;
    let apply_motion = |node: El| if snap { node.motion(Spring::NONE).instant_changes() } else { node.motion(crate::panels::view::SIDE_SPRING) };
    let full_panel = s.settings.full_panel();
    opencode_ui::keymap::set_panel_layout_enabled(full_panel);
    if !full_panel { return apply_motion(toggle.pin(None, Some(top), Some(right), None)); }
    let style = style(s);
    let open = s.kernel.slots.try_get(&FOCUS_MODE).is_some_and(|st| st.tray.is_open_for(style));
    match style {
        SwitcherStyle::PopDown => pop_down(s, p, cx, toggle, top, right, resizing),
        SwitcherStyle::PerPane => per_pane(s, p, cx, top, right, snap),
        SwitcherStyle::HoverPill | SwitcherStyle::ClickPill => {
            let quiet = snap || s.reduced_motion() || s.software_decorative_reduced();
            inline_pill(s, p, cx, top, right, open, style, quiet)
        }
    }
}

/// Concept `00`: the baseline hover pop-down tray with 60 ms delays and the 0.35 s safe triangle.
fn pop_down(s: &App, p: &Pal, cx: &Cx<App>, toggle: El, top: f32, right: f32, resizing: bool) -> El {
    let sw = opencode_ui::style::settled_software();
    let snap = sw || resizing;
    let apply_motion = |node: El| if snap { node.motion(Spring::NONE).instant_changes() } else { node.motion(crate::panels::view::SIDE_SPRING) };
    let quiet = sw || s.reduced_motion();
    let active = super::current_layout(s);
    let tray_open = s.kernel.slots.try_get(&FOCUS_MODE).is_some_and(|st| st.tray.is_open_for(SwitcherStyle::PopDown));
    let tray = tray_open.then(|| {
        let hud = super::is_active(s).then(|| super::enter_chrome_menu_palette(s, cx));
        let tp: &Pal = hud.as_deref().unwrap_or(p);
        let item = |key: &'static str, layout: PanelLayout, glyph: &'static Icon, tip: &'static str, bind: Bind, mirror: bool| {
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
                    super::set_panel_layout(app, layout, tx);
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
            let _ = step_tray_aim(app, AimEvent::TrayLayout(rect));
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
                    let _ = step_tray_aim(app, AimEvent::TrayEnter);
                }
                tx.live_only();
            })
            .on_pointer_move_local(|app: &mut App, ev: rune::PointerEvent, tx: &mut Tx| {
                let _ = step_tray_aim(app, AimEvent::TrayMove([ev.window_x, ev.window_y]));
                tx.live_only();
            })
            .child(pill)
    });
    let toggle = if tray_open {
        toggle
            .fill(p.hover)
            .on_layout_tx(|app: &mut App, rect, tx| {
                let _ = step_tray_aim(app, AimEvent::TriggerLayout(rect));
                tx.live_only();
            })
            .on_pointer_move_local(|app: &mut App, ev: rune::PointerEvent, tx: &mut Tx| {
                let _ = step_tray_aim(app, AimEvent::TriggerMove([ev.window_x, ev.window_y]));
                tx.live_only();
            })
    } else {
        toggle
    };
    apply_motion(el().key("side-toggle-wrap").size(28.0, 28.0).pin(None, Some(top), Some(right), None).no_window_drag())
        .hover_delays(Duration::from_millis(if tray_open { 0 } else { 60 }), Duration::from_millis(60))
        .on_hover_change(|app: &mut App, inside: bool, tx: &mut Tx| {
            let changed = if inside {
                let fx = step_tray_aim(app, AimEvent::WrapEnter);
                apply_aim_effect(app, fx, tx)
                    | super::dispatch(app, Event::TrayEnter(SwitcherStyle::PopDown), tx)
            } else {
                let tray_open = app
                    .kernel
                    .slots
                    .try_untracked(&FOCUS_MODE)
                    .is_some_and(|st| st.tray.is_open());
                let fx = step_tray_aim(app, AimEvent::WrapLeave { tray_open, now: tx.clock() });
                apply_aim_effect(app, fx, tx)
            };
            if !changed {
                tx.live_only();
            }
        })
        .child(toggle)
        .children(tray)
}

/// Concept `03`: always-visible per-pane action buttons (split/expand/restore and close).
fn per_pane(s: &App, p: &Pal, cx: &Cx<App>, top: f32, right: f32, snap: bool) -> El {
    let hud = super::is_active(s).then(|| super::enter_chrome_menu_palette(s, cx));
    let tp: &Pal = hud.as_deref().unwrap_or(p);
    let active = super::current_layout(s);
    let node = match active {
        PanelLayout::Closed => el()
            .key("side-toggle-wrap")
            .size(28.0, 28.0)
            .pin(None, Some(top), Some(right), None)
            .no_window_drag()
            .child(
                pane_button(tp, "side-toggle", &crate::panels::view::LAYOUT_RIGHT_FULL, opencode_i18n::t!("rune.panel.split"), Bind::PanelSplit, true)
                    .on_press(|app: &mut App, tx: &mut Tx| {
                        let m = tx.mods();
                        let expand = m.alt && !m.cmd && !m.ctrl && !m.shift;
                        super::set_panel_layout(app, if expand { PanelLayout::Expanded } else { PanelLayout::Split }, tx);
                    }),
            ),
        PanelLayout::Split | PanelLayout::Expanded => {
            let (glyph, tip, bind, target) = if active == PanelLayout::Split {
                (&crate::panels::view::PANEL_EXPAND, opencode_i18n::t!("rune.panel.expand"), Bind::PanelFull, PanelLayout::Expanded)
            } else {
                (&crate::panels::view::PANEL_RESTORE, opencode_i18n::t!("rune.panel.restore"), Bind::PanelSplit, PanelLayout::Split)
            };
            row()
                .key("side-toggle-wrap")
                .justify_end()
                .gap(2.0)
                .h(28.0)
                .w(58.0)
                .pin(None, Some(top), Some(right), None)
                .no_window_drag()
                .child(
                    pane_button(tp, "side-toggle-expand", glyph, tip, bind, false)
                        .on_press(move |app: &mut App, tx: &mut Tx| super::set_panel_layout(app, target, tx)),
                )
                .child(
                    pane_button(tp, "side-toggle", &ic::CLOSE, opencode_i18n::t!("rune.panel.close"), Bind::PanelChatOnly, false)
                        .on_press(|app: &mut App, tx: &mut Tx| super::set_panel_layout(app, PanelLayout::Closed, tx)),
                )
        }
    };
    if snap { node.motion(Spring::NONE).instant_changes() } else { node.motion(crate::panels::view::SIDE_SPRING) }
}

fn pane_button(tp: &Pal, key: &'static str, glyph: &'static Icon, tip: &'static str, bind: Bind, mirror: bool) -> El {
    let glyph_el = icon(glyph, 16.0).color(tp.icon_muted);
    let glyph_el = if mirror { glyph_el.mirror_in_rtl() } else { glyph_el };
    el().key(key)
        .role("button")
        .label_static(tip)
        .help(tip)
        .help_keys(bind.keycaps())
        .help_side(rune::Side::Bottom)
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .hover(tp.hover)
        .press(tp.pressed)
        .focus_inset(tp)
        .no_window_drag()
        .child(glyph_el)
}

/// Concepts `01` and `04`: the 28×28 anchor that morphs leftward into an 86×28 inline pill.
#[allow(clippy::too_many_arguments)]
fn inline_pill(s: &App, p: &Pal, cx: &Cx<App>, top: f32, right: f32, open: bool, style: SwitcherStyle, quiet: bool) -> El {
    let hud = super::is_active(s).then(|| super::enter_chrome_menu_palette(s, cx));
    let tp: &Pal = hud.as_deref().unwrap_or(p);
    let active = super::current_layout(s);
    let in_strip = crate::panels::view::toggle_in_strip(s);
    let content = if open {
        row()
            .key("side-toggle-pill")
            .px(2.0)
            .py(2.0)
            .gap(2.0)
            .w(INLINE_PILL_W)
            .h(INLINE_PILL_H)
            .shrink_by(0.0)
            .no_window_drag()
            .on_press(|_: &mut App| {})
            .child(inline_item(tp, active, "panel-layout-closed", PanelLayout::Closed, &crate::panels::view::LAYOUT_RIGHT, true))
            .child(inline_item(tp, active, "panel-layout-split", PanelLayout::Split, &crate::panels::view::LAYOUT_RIGHT_FULL, true))
            .child(inline_anchor(tp, active, true, in_strip))
    } else {
        inline_anchor(tp, active, false, in_strip)
    };
    let content = if style == SwitcherStyle::HoverPill {
        content.on_hover_change(|app: &mut App, inside: bool, tx: &mut Tx| {
            let tray = app.kernel.slots.try_untracked(&FOCUS_MODE).map(|st| st.tray).unwrap_or_default();
            if inside {
                if tray == ToggleTray::Closed {
                    let _ = super::dispatch(app, Event::TrayHover(SwitcherStyle::HoverPill), tx);
                }
                tx.live_only();
            } else if matches!(tray, ToggleTray::Hovering(SwitcherStyle::HoverPill) | ToggleTray::Suppressed(SwitcherStyle::HoverPill))
                && super::dispatch(app, Event::TrayLeave, tx)
            {
                tx.animated();
            } else {
                tx.live_only();
            }
        })
    } else {
        content
    };
    let width = if open { INLINE_PILL_W } else { 28.0 };
    let wrap = row()
        .key("side-toggle-wrap")
        .justify_end()
        .h(INLINE_PILL_H)
        .w(width)
        .pin(None, Some(top), Some(right), None)
        .no_window_drag()
        .on_layout_tx(move |app: &mut App, rect, tx: &mut Tx| {
            if open && let Some(st) = app.kernel.slots.try_untracked(&FOCUS_MODE) {
                st.switcher_rect.set(Some(rect));
            }
            tx.live_only();
        })
        .child(
            row()
                .key("side-toggle-pill-clip")
                .w_full()
                .h_full()
                .justify_end()
                .clip_soft(0.0)
                .child(content),
        );
    let wrap = if open {
        let surface = wrap.radius(7.0);
        if glass::is_active() {
            glass::apply(surface, GlassTier::Menu)
        } else {
            surface
                .fill(opencode_ui::style::composer_fill(tp))
                .box_shadow(Pal::ring_out(tp.bg_base))
                .elevate(tp.floating)
        }
    } else {
        wrap
    };
    let wrap = if quiet {
        wrap.motion(Spring::NONE).instant_changes().transition(Transition::none())
    } else {
        wrap.motion(INLINE_SPRING).transition(Transition::none())
    };
    if style == SwitcherStyle::HoverPill {
        wrap.hover_delays(Duration::from_millis(INLINE_HOVER_OPEN_MS), Duration::from_millis(INLINE_HOVER_CLOSE_MS))
            .on_hover_change(|app: &mut App, inside: bool, tx: &mut Tx| {
                let changed = if inside {
                    let enter = app
                        .kernel
                        .slots
                        .try_untracked(&FOCUS_MODE)
                        .is_some_and(|st| matches!(st.tray, ToggleTray::Closed | ToggleTray::Hovering(SwitcherStyle::HoverPill)));
                    enter && super::dispatch(app, Event::TrayEnter(SwitcherStyle::HoverPill), tx)
                } else {
                    let leave = app
                        .kernel
                        .slots
                        .try_untracked(&FOCUS_MODE)
                        .is_some_and(|st| st.tray != ToggleTray::Closed);
                    leave && super::dispatch(app, Event::TrayLeave, tx)
                };
                if changed { tx.animated(); } else { tx.live_only(); }
            })
    } else {
        wrap
    }
}

fn inline_item(tp: &Pal, active: PanelLayout, key: &'static str, layout: PanelLayout, glyph: &'static Icon, mirror: bool) -> El {
    let (tip, bind) = match layout {
        PanelLayout::Closed => (opencode_i18n::t!("rune.panel.chatOnly"), Bind::PanelChatOnly),
        PanelLayout::Split => (opencode_i18n::t!("rune.panel.split"), Bind::PanelSplit),
        PanelLayout::Expanded => (opencode_i18n::t!("rune.panel.full"), Bind::PanelFull),
    };
    let lit = active == layout;
    let glyph_el = icon(glyph, 16.0).color(if lit { tp.icon } else { tp.icon_muted });
    let glyph_el = if mirror { glyph_el.mirror_in_rtl() } else { glyph_el };
    el().key(key)
        .role("button")
        .label_static(tip)
        .help(tip)
        .help_keys(bind.keycaps())
        .help_side(rune::Side::Bottom)
        .size(26.0, 24.0)
        .radius(5.0)
        .center()
        .focus_inset(tp)
        .fill(if lit { tp.row_active } else { tp.bg_base.alpha(0.0) })
        .hover(tp.hover)
        .press(tp.pressed)
        .no_window_drag()
        .child(glyph_el)
        .on_press(move |app: &mut App, tx: &mut Tx| {
            super::set_panel_layout(app, layout, tx);
            tx.animated();
        })
}

/// The anchor button shared by the rest state and the open pill's trailing `Expanded` slot.
fn inline_anchor(tp: &Pal, active: PanelLayout, open: bool, in_strip: bool) -> El {
    let (glyph, mirror) = if open {
        (&crate::panels::view::LAYOUT_FULL, false)
    } else {
        match active {
            PanelLayout::Closed => (&crate::panels::view::LAYOUT_RIGHT, true),
            PanelLayout::Split => (&crate::panels::view::LAYOUT_RIGHT_FULL, true),
            PanelLayout::Expanded => (&crate::panels::view::LAYOUT_FULL, false),
        }
    };
    let lit = open && active == PanelLayout::Expanded;
    let tip = if open { opencode_i18n::t!("rune.panel.full") } else { opencode_i18n::t!("rune.panel.toggle") };
    let bind = if open { Bind::PanelFull } else { Bind::SideToggle };
    let glyph_el = icon(glyph, 16.0).color(if lit { tp.icon } else { tp.icon_muted });
    let glyph_el = if mirror { glyph_el.mirror_in_rtl() } else { glyph_el };
    let node = if open {
        el().key("side-toggle")
            .size(26.0, 24.0)
            .radius(5.0)
            .center()
            .focus_inset(tp)
            .fill(if lit { tp.row_active } else { tp.bg_base.alpha(0.0) })
    } else {
        el().key("side-toggle").size(28.0, 28.0).radius(6.0).center()
    };
    let node = node
        .hover(tp.hover)
        .press(tp.pressed)
        .no_window_drag()
        .child(glyph_el);
    let node = if in_strip && !open {
        node.focusable(false)
            .a11y_hidden()
            .focus_ring_for("side-toggle-slot", opencode_ui::focus::WIDTH, opencode_ui::focus::INSET, opencode_ui::focus::color(tp))
            .help(tip)
            .help_keys(bind.keycaps())
            .help_side(rune::Side::Bottom)
    } else {
        node.role("button")
            .label_static(tip)
            .expanded(open)
            .focus_inset(tp)
            .help(tip)
            .help_keys(bind.keycaps())
            .help_side(rune::Side::Bottom)
    };
    node.on_press(move |app: &mut App, tx: &mut Tx| {
        if open {
            super::set_panel_layout(app, PanelLayout::Expanded, tx);
        } else {
            super::toggle_last_layout(app, true, tx);
        }
        tx.animated();
    })
}

/// Observes pointer motion across `window` only while the `00` pop-down tray is open so diagonal
/// moves through the safe triangle keep the tray open without intercepting clicks underneath.
pub(crate) fn watch_tray_pointer(s: &App, host: El) -> El {
    if style(s) != SwitcherStyle::PopDown
        || !s.settings.full_panel()
        || !s.kernel.slots.try_get(&FOCUS_MODE).is_some_and(|st| st.tray.is_open_for(SwitcherStyle::PopDown))
    {
        return host;
    }
    host.on_pointer_move_local(|app: &mut App, ev: rune::PointerEvent, tx: &mut Tx| {
        let fx = step_tray_aim(
            app,
            AimEvent::RootMove { pt: [ev.window_x, ev.window_y], now: tx.clock() },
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
        let fx = step_tray_aim(app, AimEvent::RootLeave);
        if !apply_aim_effect(app, fx, tx) {
            tx.live_only();
        }
    })
}
