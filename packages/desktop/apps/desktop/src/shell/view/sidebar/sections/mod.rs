//! Experimental › Sidebar sections, drawn: one list of side tabs, some under quiet section headers
//! ("Whisper headers": a label, no box) anywhere in it, set 12 pt clear of neighbouring sections
//! and ungrouped tabs. With no sections it draws as the vertical `TabStrip` does (28 pt rows, 3 pt
//! apart). Selected tabs wear a quiet neutral surface and inset ring, and while any are selected a
//! small bar along the sidebar's foot counts them and offers Group (⌘G) and Clear.

mod bar;
mod header;
pub(crate) mod look;
mod menu;
pub(crate) mod preview;
mod row;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod story;

/// A status's mark in a side row's slot, shared by every sidebar row.
pub(super) use row::status_mark;

use super::*;
use crate::tabs::sections::{self as sec, Entry, LIVE};
use opencode_i18n::t;

/// The space the selection bar takes at the list's foot.
const BAR_ROOM: f32 = bar::H + 8.0;
/// Top and bottom scroll-fade feather, matching vertical `TabStrip` (`TabOverflow::VERTICAL_DEFAULT`).
const FADE: f32 = 16.0;
/// How far the list's clip reaches into the sidebar's start padding: a header's triangle hangs
/// there, before its label.
const GUTTER: f32 = 8.0;
/// Shared list geometry from `tabs::sections::model` so drawn rows and drag hit-testing stay locked.
pub(super) use crate::tabs::sections::model::{HEAD_H, REACH, ROW_H, SLOT_H};

/// What the list moves on: a tab gliding to its new slot (into a section, back out, past a
/// fold) and the rows a fold or a header pushes. Critical, never bouncy.
pub(super) const GLIDE: Spring = Spring::new(0.26, 0.0);

/// A fold opening or shutting: pops out of layout immediately on collapse so sibling blocks glide
/// on `GLIDE` without a held phantom box.
pub(super) fn fold(reduced_motion: bool) -> rune::Transition {
    if reduced_motion {
        return rune::Transition::none();
    }
    let mut t = rune::Transition::reveal(rune::Edge::Top).springs(rune::SpringPair::new(GLIDE, Spring::new(0.22, 0.0)));
    let wipe = Some(rune::Reveal { edge: rune::Edge::Top, feather: 10.0 });
    (t.insertion.reveal, t.removal.reveal) = (wipe, wipe);
    t.combined(rune::Transition::opacity())
}

/// The side tabs in sections, with `lead` (Consolidated's pinned area) above them.
pub(super) fn list(s: &App, p: &Pal, lead: Option<El>) -> El {
    let laid = sec::laid(s);
    let st = sec::state(s);
    let nav_order = s.nav_order();
    let show_hints = crate::tab_hints::shown(s);
    let row_ctx = row::RowCtx::new(s, p, show_hints);
    let style = look::section_style(s);
    let preview_on = st.drag.shows_preview() && preview::surface_open(s);
    let settling = st.drag.settling().is_some();
    let preview_frame = preview_on.then(|| preview::items_box_and_viewport(s, settling)).flatten();
    let settle_view = if settling {
        preview_frame.map(|(_, viewport)| {
            (crate::tabs::sections::model::measure(&sec::shown_items(s), style), viewport)
        })
    } else {
        None
    };
    let tab_hidden = |uid: &str| match &settle_view {
        Some((current, viewport)) => {
            st.drag.hides_tab(uid)
                && current.tab(uid).is_some_and(|pos| preview::in_viewport(pos.pill, *viewport))
        }
        None => preview_frame.is_some() && st.drag.hides_tab(uid),
    };
    let sec_hidden = |id: &str| match &settle_view {
        Some((current, viewport)) => {
            st.drag.hides_section(id)
                && current.visual_block_span(id, style).is_some_and(|span| preview::in_viewport(span, *viewport))
        }
        None => preview_frame.is_some() && st.drag.hides_section(id),
    };
    let place = |uid: &str, over: bool| look::Place { over, hidden: tab_hidden(uid) };
    let mut items = col().key(sec::ITEMS_KEY).w_full().mt(-REACH).motion(GLIDE).on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
        tx.live_only();
        let live = s.kernel.slots.untracked(&LIVE);
        live.rects.borrow_mut().insert("content".into(), r);
        live.content_scroll_y.set(live.scroll_pos.get().offset[1]);
    });
    // What the last entry left below its own ground: a row's slot reaches `REACH` past it.
    let mut below: Option<f32> = None;
    for (n, entry) in laid.entries.iter().enumerate() {
        match entry {
            Entry::Tab(i) => {
                if let Some(t) = s.tabs.get(*i) {
                    let uid = t.uid_str();
                    items = items.child(row::tab_row(s, p, t, *i, &nav_order, row_ctx, place(uid, false)));
                }
                below = Some(REACH);
            }
            Entry::Section(section, tabs) => {
                let above = style.above(below);
                let hidden_sec = sec_hidden(&section.id);
                let created = st.naming.is_created(&section.id);
                let mut block = col()
                    .key(format!("sec-block-{}", section.id))
                    .w_full()
                    .mt(above)
                    .radius(6.0)
                    .motion(GLIDE)
                    .transition(block_transition(*s.appearance_state.reduced_motion))
                    .child(header::header(s, p, section, tabs, hidden_sec));
                if !section.collapsed {
                    let rows = tabs.iter().filter_map(|&i| {
                        let t = s.tabs.get(i)?;
                        let uid = t.uid_str();
                        Some(row::tab_row(s, p, t, i, &nav_order, row_ctx, place(uid, created)))
                    });
                    let group = col()
                        .key(format!("sec-rows-{}", section.id))
                        .w_full()
                        .pt(REACH)
                        .children(rows)
                        .motion(GLIDE)
                        .transition(if created { rune::Transition::none() } else { fold(*s.appearance_state.reduced_motion) });
                    block = block.child(group);
                }
                let trail = style.trail(section.collapsed);
                // Vertical spacing matches `model::measure` so overlay drag stays locked.
                if let Some(next) = laid.entries.get(n + 1) {
                    let after = style.after(matches!(next, Entry::Tab(_)), trail);
                    if after > 0.0 {
                        block = block.mb(after);
                    }
                }
                below = Some(trail);
                block = if hidden_sec {
                    block.opacity(0.0).opacity_motion(Spring::NONE).offset(0.0, 0.0).offset_motion(rune::Anim::INSTANT).motion_intent(rune::MotionIntent::CUT)
                } else {
                    block.opacity(1.0).opacity_motion(Spring::NONE).offset(0.0, st.drag.block_shift(&section.id)).motion_intent(rune::MotionIntent::CUT)
                };
                items = items.child(block);
            }
        }
    }
    if let Some(shifts) = st.drag.shifts()
        && let Some(ey) = shifts.end_line
    {
        items = items.child(
            el().key("sections-end-drop")
                .pin(Some(8.0), Some(ey - 1.0), Some(8.0), None)
                .h(2.0)
                .radius(1.0)
                .fill(p.accent.alpha(0.8))
                .raise()
                .a11y_hidden(),
        );
    }
    let picked = !st.selection.is_empty();
    let content = col()
        .key("sidebar-sections")
        .role("tablist")
        .label_static(t!("settings.general.row.interfaceMode.side"))
        .focus_group()
        .w_full()
        .pb(if picked { BAR_ROOM } else { FADE })
        .motion(Spring::NONE)
        .children(lead)
        .child(items)
        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            s.strip_laid_out(r);
        });
    let live = s.kernel.slots.untracked(&LIVE);
    let scroll_pos = live.scroll_pos.clone();
    let [top_fade, bot_fade] = scroll_fades(std::rc::Rc::as_ptr(&scroll_pos).addr());
    let (top_cb, bot_cb) = (top_fade.clone(), bot_fade.clone());
    let viewport = col()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .ml(-GUTTER)
        .focus_inset(p)
        .scroll_margin(FADE)
        .drawn_rect_into(&live.scroll_rect)
        .on_wheel(|s: &mut App, _, tx: &mut Tx| {
            s.preview_scroll_wheel(tx);
            false
        })
        .on_pointer_move_local(|s: &mut App, p: rune::PointerEvent, tx: &mut Tx| {
            s.preview_pointer_moved([p.window_x, p.window_y], tx);
        })
        .on_scroll_offset(move |at| {
            scroll_pos.set(at);
            let top_dist = if at.max[1] > 0.0 { at.offset[1] } else { 0.0 };
            let bot_dist = if at.max[1] > 0.0 { at.max[1] - at.offset[1] } else { 0.0 };
            top_cb.set(fade_height_frac(top_dist));
            bot_cb.set(fade_height_frac(bot_dist));
        })
        .chain_scroll_offset(crate::view::tab_preview::watch_scroll(s, crate::view::tab_preview::ScrollSurface::Sections));
    let scroll = session_view::scroller::scroller(sec::SCROLL_KEY)
        .bar(session_view::scroller::Bar::Hidden)
        .build::<App>(p, viewport, col().key("gutter").w_full().pl(GUTTER).child(content));
    // Stationary edge-pinned gradient overlays over `p.bg_deep` replace `ScrollFade::feather`
    // so vertical tab scrolling stays in the main render pass with zero offscreen `Kind::Layer`.
    // `live_h_frac` scales each scrim's height proportionally to hidden scroll distance (`0..=FADE`).
    let clear = p.bg_deep.alpha(0.0);
    let top_scrim = el()
        .key("sections-fade-top")
        .pin(Some(-GUTTER), Some(0.0), Some(0.0), None)
        .h(FADE)
        .origin(0.5, 0.0)
        .linear_gradient(std::f32::consts::PI, [(0.0, p.bg_deep), (1.0, clear)])
        .live_h_frac(&top_fade)
        .inert()
        .a11y_hidden();
    let bot_scrim = el()
        .key("sections-fade-bottom")
        .pin(Some(-GUTTER), None, Some(0.0), Some(0.0))
        .h(FADE)
        .origin(0.5, 1.0)
        .linear_gradient(0.0, [(0.0, p.bg_deep), (1.0, clear)])
        .live_h_frac(&bot_fade)
        .inert()
        .a11y_hidden();
    let frame = col()
        .key("sidebar-sections-frame")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(scroll)
        .child(top_scrim)
        .child(bot_scrim);
    col().key("sidebar-sections-list").w_full().grow(1.0).shrink().min_h(0.0).child(frame).children(picked.then(|| bar::bar(s, p)))
}

/// Height fraction (`0.0..=1.0`) matching `ScrollFade::feather`'s partial-scroll height ramp;
/// omits the scrim completely when `dist <= 0.5 pt`.
#[inline]
fn fade_height_frac(dist: f32) -> f32 {
    if dist <= 0.5 { 0.0 } else { (dist / FADE).clamp(0.0, 1.0) }
}

/// Bounded per-window `Live<f32>` pair driving top/bottom edge scrim height fraction.
fn scroll_fades(key: usize) -> [rune::Live<f32>; 2] {
    const CAP: usize = 32;
    thread_local! {
        static FADES: std::cell::RefCell<Vec<(usize, [rune::Live<f32>; 2])>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    FADES.with_borrow_mut(|entries| {
        if let Some((_, pair)) = entries.iter().find(|(k, _)| *k == key) {
            return pair.clone();
        }
        if entries.len() >= CAP {
            entries.remove(0);
        }
        let pair = [rune::Live::new(0.0), rune::Live::new(0.0)];
        entries.push((key, pair.clone()));
        pair
    })
}
