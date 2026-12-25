//! Positioning for the centered floating bottom composer, the single rolling `Drum` pill,
//! and the optional expanded reply card.

use std::rc::Rc;

use opencode_ui::palette::Pal;
use opencode_ui::style::{CODE, UI_SMALL};
use rune::{El, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::STREAM_SCROLL_KEY;
use super::reel::StreamReel;
use super::state::{ActiveFocus, Event, FocusRects, OverlayPhase};
use super::stream::{
    StreamSnapshot, TurnSnap, card_surface, mini_icon_btn, render_markdown, scroll_body,
    status_glyph, tool_chip, truncate_chars,
};
use super::variants;
use crate::App;

const FLOAT_INSET: f32 = 16.0;
const COMPOSER_EST_H: f32 = 104.0;
const PILL_GAP: f32 = 8.0;
const EXPANDED_GAP: f32 = 10.0;

pub(super) struct Bounds {
    pub main_x: f32,
    pub total_w: f32,
    pub total_h: f32,
    pub bottom_reserve: f32,
}

/// Builds the centered floating composer and the rolling status pill (or expanded reply card).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_floating(
    s: &App,
    p: &Pal,
    active: ActiveFocus,
    rects: &Rc<FocusRects>,
    stream_reel: &StreamReel,
    snap: Option<&StreamSnapshot>,
    b: Bounds,
) -> Vec<El> {
    let chrome = crate::view::chrome();
    let pane_left = b.main_x;
    let pane_w = (b.total_w - b.main_x).max(280.0);
    let top_inset = chrome.top() + if super::browser_bar_shown(s) { 100.0 } else { 56.0 };
    let dock_pad = session_view::style::DOCK_SIDE;
    let bottom_y = chrome.foot() + b.bottom_reserve + FLOAT_INSET;

    let card_w = (session_view::style::dock_w() - dock_pad * 2.0).min((pane_w - FLOAT_INSET * 2.0).max(200.0));
    let composer_frame_w = card_w + dock_pad * 2.0;
    let composer_left = pane_left + ((pane_w - card_w) * 0.5).max(FLOAT_INSET) - dock_pad;
    let stack_gap = match active.phase {
        OverlayPhase::Reel => PILL_GAP,
        OverlayPhase::Expanded => EXPANDED_GAP,
    };
    let avail_above = (b.total_h - top_inset - bottom_y - COMPOSER_EST_H - stack_gap).max(160.0);

    let above = match active.phase {
        OverlayPhase::Reel => stream_reel
            .current_cue()
            .map(|cue| variants::render_pill(s, p, cue, card_w)),
        OverlayPhase::Expanded => snap.map(|sn| render_expanded_card(p, active, sn, card_w, avail_above)),
    };
    let overlay_el = match above {
        Some(node) => {
            let r_slot = Rc::clone(rects);
            Some(node.on_layout_tx(move |_: &mut App, r, tx| {
                r_slot.overlay.set(Some(r));
                tx.live_only();
            }))
        }
        None => {
            rects.overlay.set(None);
            None
        }
    };

    let comp_rect = Rc::clone(rects);
    let composer_card = el()
        .key("focus-composer-frame")
        .w(composer_frame_w)
        .press_on_down()
        .preserve_focus_on_press(true)
        .on_press(|app: &mut App, tx: &mut Tx| {
            crate::panels::blur_side_focus(app);
            super::dispatch(app, Event::ComposerPressed, tx);
        })
        .on_layout_tx(move |_: &mut App, r, tx| {
            comp_rect.composer.set(Some([
                r[0] + dock_pad,
                r[1],
                (r[2] - dock_pad * 2.0).max(0.0),
                (r[3] - dock_pad).max(0.0),
            ]));
            tx.live_only();
        })
        .child(crate::view::composer_dock(s, p));

    let stack = col()
        .key("focus-composer-stack")
        .pin(Some(composer_left), None, None, Some((bottom_y - dock_pad).max(0.0)))
        .w(composer_frame_w)
        .center()
        .gap(stack_gap)
        .children(overlay_el)
        .child(composer_card);

    vec![stack]
}

fn render_expanded_card(p: &Pal, active: ActiveFocus, snap: &StreamSnapshot, width: f32, max_h: f32) -> El {
    let has_error = snap.latest().is_some_and(|t| t.error.is_some());
    let header = row()
        .key("focus-expanded-header")
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .child(status_glyph(p, snap.busy, has_error))
        .child(text(snap.status_label.clone()).font(UI_SMALL).color(if has_error { p.danger } else { p.muted }).nowrap().truncate())
        .child(spacer())
        .child(mini_icon_btn(p, "focus-expanded-close", &ic::CHEVRON_DOWN, "Collapse response", false, |s, tx| {
            super::dispatch(s, Event::Collapse, tx);
        }));

    let body_max = (max_h - 40.0).clamp(120.0, 380.0);
    let content_w = width - 24.0;
    let content = match snap.latest() {
        Some(turn) => col().w_full().px(12.0).py(10.0).child(render_turn_body(p, turn, content_w, active.selected_tool)),
        None => col()
            .w_full()
            .py(14.0)
            .px(12.0)
            .center()
            .child(text("No messages yet.").font(UI_SMALL).color(p.muted)),
    };

    card_surface(p, 12.0)
        .key("focus-expanded-card")
        .w(width)
        .max_w(width)
        .child(header)
        .child(rune::rule(0.5, p.border_muted))
        .child(scroll_body(p, STREAM_SCROLL_KEY, body_max, content))
}

fn render_turn_body(p: &Pal, turn: &TurnSnap, width: f32, selected_tool: Option<usize>) -> El {
    let mut body = col().w_full().min_w(0.0).gap(8.0);
    if !turn.user_prompt.is_empty() {
        // Match the session timeline's trailing-aligned, width-capped user bubble (`parts_ui.rs:158-163`).
        let bubble_cap = (width * 0.82).min(session_view::style::bubble_max());
        let bubble = col()
            .max_w(bubble_cap)
            .px(12.0)
            .py(8.0)
            .radius(10.0)
            .fill(p.layer2)
            .child(text(truncate_chars(&turn.user_prompt, 240)).font(UI_SMALL).color(p.text).wrap());
        body = body.child(col().w_full().items_end().child(bubble));
    }
    if !turn.tools.is_empty() {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(4.0)
                .flex_wrap()
                .children(turn.tools.iter().enumerate().map(|(i, t)| tool_chip(p, t, i, selected_tool == Some(i)))),
        );
        if let Some(sel) = selected_tool.and_then(|i| turn.tools.get(i))
            && !sel.preview.is_empty()
        {
            body = body.child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(6.0)
                    .fill(p.code_bg)
                    .border(1.0, p.border_muted)
                    .child(text(sel.preview.clone()).font(CODE).color(p.muted).w_full().wrap()),
            );
        }
    }
    if !turn.reply_md.is_empty() {
        body = body.child(render_markdown(p, &turn.reply_md, turn.streaming, width));
    } else if turn.streaming && turn.tools.is_empty() {
        body = body.child(text("Thinking…").font(UI_SMALL).color(p.muted));
    }
    if let Some(err) = &turn.error {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .gap(6.0)
                .radius(6.0)
                .fill(p.danger_bg)
                .border(1.0, p.danger_border)
                .child(icon(&ic::WARNING, 14.0).color(p.danger))
                .child(text(err.clone()).font(UI_SMALL).color(p.danger).w_full().wrap()),
        );
    }
    body
}
