//! Side region, split pane, bottom pane, tab strip, New Tab launchers, and `Recently closed` UI
//! (`packages/app/src/runtime/plugin/side-region.tsx`, `closed-tabs-view.tsx`).

mod pane;
mod strip;

use opencode_ui::focus::FocusExt;
use opencode_ui::keymap::Bind;
use rune::{Anim, Curve, Cursor, Cx, Drag, Easing, El, Icon, Phase, Spring, Tx, col, el, icon};
use opencode_ui::palette::{Elevate as _, Pal};

use crate::SessionPane;
use crate::drag::note_zones;
use crate::host::PanelsHost;
use crate::keys::closing_side_entry;
use crate::resize::{DragAxis, ResizeEvent, step_resize_drag};
use crate::state::{
    CloseTabGuardEvent, ResolvedRegion, SPLIT_MIN_H, press_side_toggle, resolve_side_region, session_side_mut,
    side_mounted, side_open,
};
use crate::width::{SESSION_MIN_W, chat_width, chat_width_max, side_width, split_ratio};

pub use crate::dock::{bottom_dock, bottom_reserve_height};
pub use crate::menus::context_menus;
pub use strip::TAB_UI;

pub(crate) use pane::pane_box;
pub(crate) use strip::safe_id;

/// Shared panel spring matching `view/sidebar.rs::SIDEBAR_SPRING` and `panel-motion.ts`.
pub const SIDE_SPRING: Spring = Spring::new(0.3, 0.0);
/// How long the side region's contents glide with its edge while the sidebar flies: SIDE_SPRING
/// within half a point of where it lands.
pub const SIDE_FLIGHT: f64 = 0.6;
/// How long a SIDE_SPRING flight takes to come wholly to rest, its last stretch far under a
/// thousandth of a point, so what changes once it lands changes out of sight.
pub const SIDE_REST: f64 = 1.0;

const INSTANT: Anim = Anim::INSTANT;
/// Desktop's `panelOpacity` (`panel-motion.ts`): a side card's contents fade only across the
/// last 15% of its travel, `min(1, (1 - closed) / 0.15)`. Over SIDE_SPRING (critically damped,
/// ω = 2π / 0.3 s, travel `1 - (1 + ωt)e^-ωt`) that is opacity 1 for the first 161 ms of a
/// close, then down to 0 by about 400 ms; an open reaches 1 after its first 15%, 32.5 ms in.
/// Baked as the share of the change done at each share of the time.
const CLOSE_FADE: Anim = Anim::new(Curve::tween(
    0.4,
    Easing::Piecewise(&[
        [0.0, 0.0],
        [0.4035, 0.0],
        [0.45, 0.267],
        [0.5, 0.475],
        [0.55, 0.627],
        [0.6, 0.736],
        [0.65, 0.814],
        [0.7, 0.87],
        [0.75, 0.909],
        [0.8, 0.937],
        [0.9, 0.97],
        [1.0, 1.0],
    ]),
));
const OPEN_FADE: Anim = Anim::new(Curve::tween(
    0.0325,
    Easing::Piecewise(&[
        [0.0, 0.0],
        [0.23, 0.074],
        [0.46, 0.267],
        [0.69, 0.545],
        [0.92, 0.875],
        [1.0, 1.0],
    ]),
));
/// How far the open side card's elevation shows past the side region's start edge.
const SIDE_BLEED: f32 = 4.0;

/// The review toggle's own glyph (`session-header-actions.tsx`), mirrored so its pane sits on
/// the right, as Desktop draws it at 16 px.
static LAYOUT_RIGHT: Icon = Icon {
    name: "layout-right",
    view: 20.0,
    body: r#"<g transform="matrix(-1 0 0 1 20 0)"><path d="M2.917 2.916H17.084V17.083H2.917ZM7.917 2.916V17.083" stroke="currentColor" stroke-linecap="square"/></g>"#,
};

static LAYOUT_RIGHT_FULL: Icon = Icon {
    name: "layout-right-full",
    view: 20.0,
    body: r#"<g transform="matrix(-1 0 0 1 20 0)"><path d="M2.917 2.916H7.917V17.083H2.917Z" fill="currentColor"/><path d="M2.917 2.916H17.084V17.083H2.917ZM7.917 2.916V17.083" stroke="currentColor" stroke-linecap="square"/></g>"#,
};

/// Right-hand column of `Side` tabs, animated on `SIDE_SPRING`.
///
/// The thin outer width frame (`side-region`, `side-region-clip`, `side-column`, `side-panel`)
/// sits outside `region_with("side-body", ...)` so every 1 px divider drag updates layout width
/// continuously and lets Taffy flex-resize and wrap text smoothly with zero rebuild of the inner
/// body, tab strip, or `resolve_side_region`. During horizontal drags `body_w` steps per 32 pt
/// bucket (matching `plugin_host::ui::panels::RESIZE_BUCKET_PX`) and snaps exact on `Phase::Up`.
pub fn side_region<H: PanelsHost + 'static>(
    host: &H,
    p: &Pal,
    zoomed_w: f32,
    bottom_reserve: f32,
    main: [f32; 2],
    cx: &mut Cx<H>,
) -> El {
    // A drag's drop zones are read from the last layout every build, region or not.
    note_zones(host);
    // Until the window is first measured, the last width it had.
    if zoomed_w > 0.0 {
        host.side().laid_w.set(zoomed_w);
    }
    let laid_w = host.side().laid_w.get();
    let on_session = host.active_session_id().is_some() && !host.settings_open();
    let col_open = on_session && side_open(host);
    let in_strip = toggle_in_strip(host);
    let shown = col_open || cx.layout_with("side-region", |r| r[2] > 0.5).unwrap_or(false);
    let w = side_width(host, laid_w);
    let scale = cx.env().scale;
    let chrome = host.panel_chrome();
    let slot_w = if col_open { w + 8.0 } else { 0.0 };

    let outer = el()
        .key("side-region")
        .role("complementary")
        .w(slot_w)
        .h_full()
        .motion(SIDE_SPRING)
        // Desktop moves the side panel by layout (the chat's width springs, `session/screen.tsx`),
        // and Chromium paints a box layout moves on whole device pixels each frame, so the card's
        // ring and shadow keep their resting profile mid-flight instead of blending.
        .motion_snaps();
    // The slot clips what slides out of it, but lets the card's raised ring and shadow
    // ("--v2-elevation-raised", outside its box) show past its start edge while it is open or
    // still sliding shut, as Desktop's aside does; a slot at rest shut shows none.
    let bleed = if shown { SIDE_BLEED } else { 0.0 };
    let mut clip = el().key("side-region-clip").pin(Some(-bleed), Some(0.0), Some(0.0), Some(0.0)).clip_soft(0.0);

    // The column's opacity track exists before the first open. Its heavy body mounts only if
    // this session has shown it; another session's pane never pays for it here.
    // `session-side-panel-content` (`screen.tsx:521`, `will-change-[opacity]`) opens its own
    // composited layer: `layer_top` aligns vertically with `<main>`, while `paint_contained_self`
    // locks horizontal snapping to the panel's own left edge during resizes and `SIDE_SPRING` slides.
    let col_bottom = (if col_open { 8.0 + bottom_reserve } else { 8.0 }) + chrome.foot;
    let top = chrome.top;
    let main_top = main[1];
    let layer_top = if scale > 0.0 {
        ((main_top * scale + 0.5).floor() + ((top - main_top) * scale + 0.5).floor()) / scale
    } else {
        top
    };
    let mut column = col()
        .key("side-column")
        .pin(Some(bleed), Some(layer_top), None, Some(col_bottom - (layer_top - top)))
        .w(w)
        .paint_contained_self()
        .opacity(if col_open { 1.0 } else { 0.0 })
        .opacity_motion(if col_open { OPEN_FADE } else { CLOSE_FADE });
    if on_session {
        // Mount the card's frame with the column: its border follows the same track even on the
        // first open. At zero opacity no body, plugin output or row layout is needed.
        let mut card = card_frame(p, w)
            .key("side-panel")
            .role("region")
            .label_static(opencode_i18n::t!("session.panel.reviewAndFiles"))
            // No ring, as `#review-panel` (`tabIndex={-1}`, `outline-none`, `side-region.tsx:105-109`).
            .focusable(col_open)
            .tab_index(-1)
            .no_focus_ring()
            .grow(1.0)
            .min_h(0.0);
        if shown && side_mounted(host) {
            let compact = crate::width::active_compact_in_pane(host, SessionPane::Side);
            let compact_bar = w <= 88.0;
            let resizing_w = host.side().chat_resize.dragging() || host.sidebar_resizing();
            let body_w = crate::width::quantize_drag_w(
                &host.side().body_drag_w,
                w,
                resizing_w,
                compact.is_some() || w < 96.0,
            );
            let flying = host.side().edge_flight.is_flying();
            let ratio = split_ratio(host);
            let body_inputs = (
                (p.theme, p.generation, p.dark),
                opencode_i18n::locale().id(),
                (col_open, in_strip, compact, compact_bar, resizing_w, flying),
                (body_w.to_bits(), ratio.to_bits(), scale.to_bits()),
                host.plugin_surfaces_version(),
                host.plugin_tooltip_version(),
                host.composer_focused(),
            );
            // Leave the `region_with` placeholder unmodified for Rune's `same_root_el` reuse.
            let body = rune::region_with("side-body", body_inputs, || {
                let Some(reg) = resolve_side_region(host) else {
                    return col().key("side-body").w_full().grow(1.0).min_h(0.0);
                };
                let col_h = cx.layout_with("side-column", |r| r[3]).unwrap_or(720.0 / host.zoom());
                region_body(host, p, &reg, body_w, col_h, scale)
            });
            card = card.child(body);
        }
        if !col_open {
            card = card.inert();
        }
        column = column.child(card);
    }
    clip = clip.child(if col_open { column } else { column.inert() });
    el().key("side-region-wrap").h_full().paint_contained(main).child(outer.child(clip))
}

/// Standalone card for storybook stages (`side_stories.rs`).
pub fn story_card<H: PanelsHost + 'static>(host: &H, p: &Pal, width: f32, height: f32) -> El {
    let Some(reg) = resolve_side_region(host) else {
        return el().key("side-panel").size(width, height);
    };
    card_frame(p, width)
        .child(region_body(host, p, &reg, width, height, 2.0))
        .key("side-panel")
        .size(width, height)
}

fn card_frame(p: &Pal, width: f32) -> El {
    col().w(width).radius(10.0).fill(p.bg_base).elevate(p.raised)
}

fn region_body<H: PanelsHost + 'static>(
    host: &H,
    p: &Pal,
    reg: &ResolvedRegion,
    width: f32,
    col_h: f32,
    env_scale: f32,
) -> El {
    // A tab switch lands the contents at once. While the sidebar's flight moves the region's edge
    // they glide with it instead (`App::toggle_sidebar`): what keeps to the start rides the edge,
    // what keeps to the end stays, as Desktop's holdLandingWidth "blocks" does (`screen.tsx:171`).
    let flying = host.side().edge_flight.is_flying();
    let panes = visible_side_panes(host, reg);
    let split_h = (col_h * (1.0 - split_ratio(host))).round();

    let mut body = col()
        .key("side-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .clip_rounded(10.0)
        .on_background_press(|s: &mut H| focus_side_body(s));

    for (idx, &pane) in panes.iter().enumerate() {
        let ph = if panes.len() == 1 {
            col_h
        } else if idx == 0 {
            (col_h - split_h).max(0.0)
        } else {
            split_h
        };
        let pane_el = pane_box(host, p, reg, pane, (width, ph), env_scale, idx == 0);
        // The lower pane takes its height from the split, under a 1 px `border-base` rule.
        let sized = if idx == 0 {
            pane_el.grow(1.0).min_h(0.0)
        } else {
            col()
                .w_full()
                .h(split_h)
                .paint_contained_self()
                .child(el().w_full().h(1.0).fill(p.border))
                .child(pane_el.grow(1.0).min_h(0.0))
        };
        body = body.child(sized);
    }
    if panes.len() > 1 {
        body = body.child(split_handle::<H>(col_h, split_h));
    }

    if flying { body } else { body.instant_changes() }
}

fn visible_side_panes(host: &dyn PanelsHost, reg: &ResolvedRegion) -> &'static [SessionPane] {
    let has_split = !reg.pane_entries(SessionPane::Split).is_empty()
        || closing_side_entry(host, reg, SessionPane::Split).is_some()
        || host
            .side()
            .adding
            .iter()
            .any(|n| n.session_id == reg.session_id && n.pane == SessionPane::Split);
    let has_side = !reg.pane_entries(SessionPane::Side).is_empty()
        || host
            .side()
            .adding
            .iter()
            .any(|n| n.session_id == reg.session_id && n.pane == SessionPane::Side);

    match (has_side, has_split) {
        (_, false) => &[SessionPane::Side],
        (false, true) => &[SessionPane::Split],
        (true, true) => &[SessionPane::Side, SessionPane::Split],
    }
}

/// The split's `ResizeHandle` (`direction="vertical" edge="start"`, `resize-handle.css`,
/// `opencode#67765`): 8 tall across the lower pane's top edge, sizing it between `SPLIT_MIN_H`
/// and the column less `SPLIT_MIN_H`.
fn split_handle<H: PanelsHost + 'static>(col_h: f32, split_h: f32) -> El {
    el().key("side-split-resize")
        .absolute(0.0, col_h - split_h - 4.0)
        .w_full()
        .h(8.0)
        .cursor(Cursor::ResizeRow)
        .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| on_split_resize_drag(s, col_h, split_h, d, tx))
}

/// Persistent top-end side-panel toggle button (`SessionReviewToggle` in `packages/app/src/session/screen.tsx`,
/// mirroring `sidebar_toggle`): one mounted button rides `SIDE_SPRING` across its reserved slots in
/// the session header and the open side strip (`side-toggle-slot`) without unmounting or clipping
/// inside `side-region-clip` while its glyph cross-fades `LAYOUT_RIGHT` <-> `LAYOUT_RIGHT_FULL`.
/// While the open strip owns the toggle (`toggle_in_strip`), `side-toggle-slot` holds the Tab stop
/// right after the strip's `+` (`opencode#65213`, `UP-131`) and `side-toggle` draws its focus ring.
pub fn side_toggle<H: PanelsHost + 'static>(host: &H, p: &Pal) -> Option<El> {
    Some(
        side_toggle_shell(host, p)?
            .on_press_tx(|s: &mut H, tx: &mut Tx| press_side_toggle(s, tx)),
    )
}

/// Whether the floating top-end `side-toggle` chrome button is shown: active session header in a
/// wide non-settings window outside Storybook `--stage` captures (matching `shell/view/header.rs`
/// and `view/pane.rs`, where neither slot is reserved on stage).
fn side_toggle_shown(host: &dyn PanelsHost) -> bool {
    let Some(sid) = host.active_session_id() else { return false };
    !host.settings_open() && !host.narrow() && !host.stage_active() && host.session_has_header(sid)
}

/// Whether the open side region's first strip reserves the toggle's slot and Tab stop instead of
/// the chat header (`opencode#65213`, `UP-131`). Returns `false` when the open `Side` pane is a
/// chromeless sole-tab compact strip so the chat header reserves `header-side-slot` beside the
/// sliding toggle.
pub fn toggle_in_strip(host: &dyn PanelsHost) -> bool {
    side_toggle_shown(host) && side_open(host) && !crate::width::side_bar_hidden(host)
}

fn side_toggle_shell(host: &dyn PanelsHost, p: &Pal) -> Option<El> {
    // A narrow window has none (`screen.tsx:456`).
    if !side_toggle_shown(host) {
        return None;
    }
    let open = side_open(host);
    let in_strip = open && !crate::width::side_bar_hidden(host);
    // On the session header's and strip's centre line, 12 pt inside the card's end edge (`8 + 12 = 20`).
    // When the side region is open without a tab bar (sole-tab compact strip), slide inward on
    // `SIDE_SPRING` along the chat panel's end edge.
    let side_offset = if open && !in_strip {
        side_width(host, host.side().laid_w.get()) + 8.0
    } else {
        0.0
    };
    let mut toggle = el()
        .key("side-toggle")
        .pin(None, Some(host.panel_chrome().top + 10.0), Some(20.0 + side_offset), None)
        .motion(SIDE_SPRING)
        .help(opencode_i18n::t!("command.review.toggle"))
        .help_keys(Bind::SideToggle.keycaps())
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT);
    toggle = if in_strip {
        toggle
            .focusable(false)
            .a11y_hidden()
            .focus_ring_for(
                "side-toggle-slot",
                opencode_ui::focus::WIDTH,
                opencode_ui::focus::INSET,
                opencode_ui::focus::color(p),
            )
    } else {
        toggle
            .role("button")
            // `SessionHeaderActions`: "Toggle review" and its keybind in the tooltip under it.
            .label_static(opencode_i18n::t!("command.review.toggle"))
            .expanded(open)
            .focus_inset(p)
    };
    Some(
        toggle
            .child(
                icon(&LAYOUT_RIGHT_FULL, 16.0)
                    .color(p.icon_muted)
                    .mirror_in_rtl()
                    .absolute(6.0, 6.0)
                    .opacity(if open { 1.0 } else { 0.0 })
                    .opacity_motion(SIDE_SPRING),
            )
            .child(
                icon(&LAYOUT_RIGHT, 16.0)
                    .color(p.icon_muted)
                    .mirror_in_rtl()
                    .absolute(6.0, 6.0)
                    .opacity(if open { 0.0 } else { 1.0 })
                    .opacity_motion(SIDE_SPRING),
            ),
    )
}

/// The chat panel's `ResizeHandle` (`screen.tsx`): 8 wide across the gap after the chat panel.
/// A drag sets the session's chat width, 1:1 with the pointer, between `SESSION_MIN_W` and what
/// leaves the side region `SIDE_PANE_MIN_W`; the side region takes the rest. A double press
/// does nothing, as Desktop's handle ignores one.
pub fn resize_handle<H: PanelsHost + 'static>(host: &H, _p: &Pal, zoomed_w: f32) -> Option<El> {
    if host.active_session_id().is_none() || host.settings_open() || !side_open(host) || zoomed_w <= 0.0 {
        return None;
    }
    let x = (zoomed_w - side_width(host, zoomed_w) - 16.0).max(0.0);
    let chat = chat_width(host, zoomed_w);
    let max = chat_width_max(host, zoomed_w);
    Some(
        el().key("side-resize")
            .pin(Some(x), Some(host.panel_chrome().top), None, Some(8.0))
            .w(8.0)
            .cursor(Cursor::ResizeColumn)
            .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| on_chat_resize_drag(s, chat, max, d, tx)),
    )
}

fn focus_side_body(host: &mut dyn PanelsHost) {
    {
        let side = host.side_mut();
        side.focus.press();
        side.menu.close();
        side.close_guard.step(CloseTabGuardEvent::RegionOpened);
    }
    host.set_composer_focused(false);
}

fn on_split_resize_drag(host: &mut dyn PanelsHost, col_h: f32, split_h: f32, d: &Drag, tx: &mut Tx) {
    let stored = match host.panel_session_id() {
        Some(sid) => host.side().sessions.get(host.panel_root(sid)).and_then(|st| st.split_ratio),
        None if matches!(d.phase, Phase::Up) => None,
        None => return tx.live_only(),
    };
    let event = match d.phase {
        Phase::Down => ResizeEvent::Down { size: split_h, stored, clicks: d.clicks },
        Phase::Move => ResizeEvent::Move { by: -d.dy },
        Phase::Up => ResizeEvent::Up { cancelled: d.cancelled() },
    };
    if step_resize_drag(
        host,
        DragAxis::Split,
        event,
        |s| s.split_resize,
        |s, r| s.split_resize = r,
        stored,
        |h| (col_h > 1.0).then(|| 1.0 - h.clamp(SPLIT_MIN_H, SPLIT_MIN_H.max(col_h - SPLIT_MIN_H)) / col_h),
        |st, v| st.split_ratio = v,
    ) {
        tx.instant();
    } else {
        tx.live_only();
    }
}

fn on_chat_resize_drag(host: &mut dyn PanelsHost, chat: f32, max: f32, d: &Drag, tx: &mut Tx) {
    use crate::width::{CompactDrag, CompactDragEffect, CompactDragEvent, active_compact_in_pane, set_panel_compact};
    let mut stored = match host.panel_session_id() {
        Some(sid) => host.side().sessions.get(host.panel_root(sid)).and_then(|st| st.session_width),
        None if matches!(d.phase, Phase::Up) => None,
        None => return tx.live_only(),
    };
    let hi_w = max.max(SESSION_MIN_W);
    let mut mutated = false;
    match d.phase {
        Phase::Down => {
            let active_compact = active_compact_in_pane(host, SessionPane::Side);
            if (active_compact.is_some() && d.clicks <= 1) || !matches!(host.side().compact.chat_drag, CompactDrag::Idle) {
                mutated = true;
                host.side_mut().compact.chat_drag.step(CompactDragEvent::Down { active_compact, clicks: d.clicks });
            }
        }
        Phase::Move => {
            if matches!(host.side().compact.chat_drag, CompactDrag::Armed { .. })
                && let CompactDragEffect::Promote(ps, pk) = host.side_mut().compact.chat_drag.step(CompactDragEvent::Move)
            {
                mutated = true;
                set_panel_compact(host, &ps, &pk, false);
                // Seed anchor and initial size at the promoted full-mode side minimum (`hi_w`) so
                // dragging immediately widens the side pane with zero dead zone or 1-frame flash.
                {
                    let side = host.side_mut();
                    side.chat_resize.step(ResizeEvent::Reanchor { size: hi_w });
                    side.live_drag.clear(DragAxis::Chat);
                }
                if stored.map(f32::to_bits) != Some(hi_w.to_bits()) {
                    if let Some(sid) = host.panel_session_id().map(str::to_owned) {
                        session_side_mut(host, &sid).session_width = Some(hi_w);
                    }
                    stored = Some(hi_w);
                }
            }
        }
        Phase::Up => {
            if !matches!(host.side().compact.chat_drag, CompactDrag::Idle) {
                mutated = true;
                if let CompactDragEffect::Restore(ps, pk) = host.side_mut().compact.chat_drag.step(CompactDragEvent::Up { cancelled: d.cancelled() }) {
                    set_panel_compact(host, &ps, &pk, true);
                }
            }
        }
    }
    let event = match d.phase {
        Phase::Down => ResizeEvent::Down { size: chat, stored, clicks: d.clicks },
        // The chat grows toward the side region: right, or left in a right-to-left window.
        Phase::Move => ResizeEvent::Move {
            by: if opencode_i18n::direction() == opencode_i18n::Direction::Rtl { -d.dx } else { d.dx },
        },
        Phase::Up => ResizeEvent::Up { cancelled: d.cancelled() },
    };
    if step_resize_drag(
        host,
        DragAxis::Chat,
        event,
        |s| s.chat_resize,
        |s, r| s.chat_resize = r,
        stored,
        |w| Some(w.clamp(SESSION_MIN_W, hi_w)),
        |st, v| st.session_width = v,
    ) || mutated {
        tx.instant();
    } else {
        tx.live_only();
    }
}
