//! Positioning for the centered floating bottom composer, the single rolling `Drum` pill,
//! and the optional expanded reply card.

use std::rc::Rc;

use opencode_ui::palette::Pal;
use opencode_ui::style::{CODE, UI_SMALL};
use rune::{El, GrowthSpec, Spring, SpringPair, StreamEdge, Transition, Tx, Vec2, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;
use session_view::TimelineHost as _;

use super::STREAM_SCROLL_KEY;
use super::reel::StreamReel;
use super::state::{ActiveFocus, Event, FocusRects, OverlayPhase};
use super::stream::{
    TurnSnap, capture, card_surface, header_status, mini_icon_btn, render_markdown, scroll_body,
    status_glyph, tool_chip, truncate_chars,
};
use super::variants;
use crate::App;

/// Matches the inline desktop `panel` margin (`panel_mb` / `panel_inset_x` in `shell/view`).
const PANEL_MARGIN: f32 = 8.0;
const COMPOSER_EST_H: f32 = 104.0;
const PILL_GAP: f32 = 8.0;
const EXPANDED_GAP: f32 = 10.0;
const CARD_OPEN: Spring = Spring::new(0.34, 0.0);
const CARD_CLOSE: Spring = Spring::new(0.28, 0.0);

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    pub main_x: f32,
    pub total_w: f32,
    pub total_h: f32,
    pub bottom_reserve: f32,
}

#[derive(Clone, Copy)]
pub(super) enum LayerState<'a> {
    Active {
        active: ActiveFocus,
        reel: &'a StreamReel,
        session_id: &'a str,
    },
    Leaving {
        hold_w: f32,
    },
}

/// Builds the centered floating composer and the rolling status pill (or expanded reply card).
pub(super) fn render_floating(
    s: &App,
    p: &Pal,
    rects: &Rc<FocusRects>,
    state: LayerState<'_>,
    b: Bounds,
) -> Vec<El> {
    let chrome = crate::view::chrome();
    let dock_pad = session_view::style::DOCK_SIDE;
    let bottom = (chrome.foot() + b.bottom_reserve + PANEL_MARGIN).max(0.0);
    let sw = opencode_ui::style::settled_software();
    let (pane_left, pane_w, inset_x) = match state {
        LayerState::Active { .. } => (b.main_x, (b.total_w - b.main_x).max(280.0), PANEL_MARGIN + dock_pad),
        LayerState::Leaving { hold_w } => (b.main_x + PANEL_MARGIN, hold_w, dock_pad),
    };

    // `composer-dock` applies `px(dock_pad)` and `pb(dock_pad)` around `composer`, so size the
    // outer frame `dock_pad * 2` wider than `card_w` to match inline `dock_w()` and bottom Y.
    let card_w = session_view::style::dock_w().min((pane_w - inset_x * 2.0).max(200.0));
    let composer_frame_w = card_w + dock_pad * 2.0;
    let composer_left = pane_left + ((pane_w - card_w) * 0.5).max(inset_x) - dock_pad;
    let (stack_gap, above) = match state {
        LayerState::Active { active, reel, session_id } => {
            let gap = match active.phase {
                OverlayPhase::Reel => PILL_GAP,
                OverlayPhase::Expanded => EXPANDED_GAP,
            };
            let top_inset = chrome.top() + 100.0;
            let bottom_y = bottom + dock_pad;
            let avail_above = (b.total_h - top_inset - bottom_y - COMPOSER_EST_H - gap).max(160.0);
            let quiet = s.reduced_motion() || s.software_decorative_reduced();
            let node = match active.phase {
                OverlayPhase::Reel => reel.current_cue().map(|cue| variants::render_pill(s, p, cue, card_w)),
                OverlayPhase::Expanded => {
                    Some(render_expanded_card(s, p, session_id, active, card_w, avail_above, quiet))
                }
            };
            (gap, node)
        }
        LayerState::Leaving { .. } => (PILL_GAP, None),
    };
    let overlay_el = match above {
        Some(node) => {
            let r_slot = Rc::clone(rects);
            Some(node.ml(dock_pad).mr(dock_pad).on_layout_tx(move |_: &mut App, r, tx| {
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
        .transition(Transition::identity())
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

    let stage_h = (b.total_h - bottom).max(480.0);
    let overlay_stage = col()
        .key("focus-overlay-stage")
        .anchored("focus-composer-frame", rune::Side::Top, rune::Align::Center, 0.0)
        .anchored_flip(false)
        .anchored_flip_align(false)
        .anchored_shift(false)
        // Anchored nodes register a wheel hit box over their full bounds even when empty;
        // let wheel events in the open space above the composer reach the panel beneath.
        .wheel_passes_below()
        .w(composer_frame_w + 48.0)
        .h(stage_h)
        .px(24.0)
        .pb(stack_gap)
        .justify_end()
        .items_start()
        .clip_soft(0.0)
        .transition(Transition::identity())
        .children(overlay_el);

    let stack = col()
        .key("focus-composer-stack")
        .transition(Transition::identity())
        .motion(if sw { Spring::NONE } else { crate::panels::view::SIDE_SPRING })
        .pin(Some(composer_left), None, None, Some(bottom))
        .w(composer_frame_w)
        .items_start()
        .child(composer_card);

    vec![overlay_stage, stack]
}

fn render_expanded_card(
    s: &App,
    p: &Pal,
    session_id: &str,
    active: ActiveFocus,
    width: f32,
    max_h: f32,
    quiet: bool,
) -> El {
    let tx_ver = s.own_transcript_version(session_id);
    let (busy, status_label, has_error) = header_status(s, session_id);
    let smooth = !quiet && s.smooth_timeline();
    let growth_spring = smooth.then(|| session_view::knobs::growth(&s.diag.knobs));
    let growth_spec = growth_spring.map(|spring| GrowthSpec {
        spring,
        edge: StreamEdge {
            word_fade: 0.0,
            ..session_view::experiments::stream_edge_for(&s.diag.knobs, false)
        },
    });
    let knobs_ver = smooth.then(|| rune::Tracked::version(&s.diag.knobs));
    let header = row()
        .key("focus-expanded-header")
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .child(status_glyph(p, busy, has_error))
        .child(text(status_label).font(UI_SMALL).color(if has_error { p.danger } else { p.muted }).nowrap().truncate())
        .child(spacer())
        .child(mini_icon_btn(p, "focus-expanded-close", &ic::CHEVRON_DOWN, "Collapse response", false, |s, tx| {
            super::dispatch(s, Event::Collapse, tx);
        }));

    let body_max = (max_h - 40.0).clamp(120.0, 380.0);
    let follows = s.kernel.slots.try_untracked(&super::FOCUS_MODE).is_some_and(|st| st.body_scroll.get() == super::state::BodyScroll::Follows);
    let content_w = width - 24.0;
    let body_ver = (
        session_id,
        tx_ver,
        busy,
        active.selected_tool,
        (
            p.theme,
            p.generation,
            p.dark,
            p.forced,
            p.readable,
            opencode_ui::readability::stamp(),
            opencode_ui::glass::stamp(),
        ),
        content_w.to_bits(),
        quiet,
        smooth,
        knobs_ver,
    );
    let content = rune::region_with("focus-expanded-body", body_ver, || {
        let snap = capture(s, session_id);
        match snap.latest() {
            Some(turn) => col().w_full().px(12.0).py(10.0).child(render_turn_body(
                p,
                turn,
                content_w,
                active.selected_tool,
                quiet,
                growth_spec,
            )),
            None => col()
                .w_full()
                .py(14.0)
                .px(12.0)
                .center()
                .child(text("No messages yet.").font(UI_SMALL).color(p.muted)),
        }
    });

    let mut card = card_surface(p, 12.0)
        .key("focus-expanded-card")
        // Keep pointer and wheel events over the non-scrolling header from reaching the panel below.
        .hit()
        .w(width)
        .max_w(width)
        .transition(card_transition(quiet));
    if let Some(spring) = growth_spring {
        card = card.animate_layout().motion(spring).animated_changes();
    }
    let contents = content_transition(quiet);
    card.child(header.transition(contents))
        .child(rune::rule(0.5, p.border_muted).key("focus-expanded-rule").transition(contents))
        .child(scroll_body(p, STREAM_SCROLL_KEY, body_max, content, growth_spring, follows).transition(contents))
}

/// The card opens as one surface out of the pill's place: it grows up from its bottom-left
/// corner (where the pill sits), rises 6 pt and turns opaque in the first half of its open,
/// on critically damped springs (0.34 s open, 0.28 s close). Closing shrinks it back toward
/// that corner while it fades. The surface's own opacity keeps its glass blur sampling the page.
fn card_transition(quiet: bool) -> Transition {
    if quiet {
        return Transition::none();
    }
    let corner = Vec2::new(0.0, 1.0);
    let mut open = Transition::scale_anchor(0.95, corner).combined(Transition::offset(0.0, 6.0));
    open.insertion.opacity_window = (0.0, 0.55);
    let mut close = Transition::scale_anchor(0.97, corner).combined(Transition::offset(0.0, 4.0));
    // A critically damped close covers half its travel in its first 70 ms; holding the fade until
    // 15 % of it has passed keeps the card from blinking out faster than it opened.
    close.removal.opacity_window = (0.0, 0.85);
    Transition::asymmetric(open, close).springs(SpringPair::new(CARD_OPEN, CARD_CLOSE))
}

/// The card's header, rule and body fade in once its surface is a third of the way open, and
/// leave with it.
fn content_transition(quiet: bool) -> Transition {
    if quiet {
        return Transition::none();
    }
    let mut t = Transition::opacity().springs(SpringPair::new(CARD_OPEN, CARD_CLOSE));
    t.insertion.opacity_window = (0.35, 1.0);
    t
}

fn render_turn_body(
    p: &Pal,
    turn: &TurnSnap,
    width: f32,
    selected_tool: Option<usize>,
    quiet: bool,
    growth: Option<GrowthSpec>,
) -> El {
    let mut body = col().key("focus-turn-body").w_full().min_w(0.0).gap(8.0);
    if let Some(spec) = growth {
        body = body.whole_rows().growth(spec);
    }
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
        body = body.child(col().key("focus-turn-user").w_full().items_end().child(bubble));
    }
    let thinking = turn.streaming && turn.tools.is_empty() && turn.reply_md.is_empty();
    // One activity row, chip-tall from the start: "Thinking…" until the first tool call, then the
    // chips in its place, so the swap crossfades without the stack growing and shrinking at once.
    if thinking || !turn.tools.is_empty() {
        let row = row().key("focus-turn-tools").w_full().min_w(0.0).min_h(22.0).gap(4.0).flex_wrap();
        body = body.child(if thinking {
            row.center_y().child(text("Thinking…").key("focus-turn-thinking").font(UI_SMALL).color(p.muted))
        } else {
            row.children(turn.tools.iter().enumerate().map(|(i, t)| tool_chip(p, t, i, selected_tool == Some(i))))
        });
    }
    if let Some(idx) = selected_tool
        && let Some(sel) = turn.tools.get(idx)
        && !sel.preview.is_empty()
    {
        body = body.child(
            col()
                .key(format!("focus-tool-preview-{idx}"))
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .fill(p.code_bg)
                .border(1.0, p.border_muted)
                .transition(if quiet {
                    Transition::none()
                } else {
                    Transition::offset(0.0, -3.0)
                        .combined(Transition::opacity())
                        .springs(SpringPair::new(Spring::new(0.18, 0.0), Spring::new(0.12, 0.0)))
                })
                .child(text(sel.preview.clone()).font(CODE).color(p.muted).w_full().wrap()),
        );
    }
    if !turn.reply_md.is_empty() {
        body = body.child(
            col()
                .key("focus-turn-reply")
                .w_full()
                .min_w(0.0)
                .clip_soft(0.0)
                .child(render_markdown(p, &turn.reply_md, turn.streaming, width)),
        );
    }
    if let Some(err) = &turn.error {
        body = body.child(
            row()
                .key("focus-turn-error")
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
