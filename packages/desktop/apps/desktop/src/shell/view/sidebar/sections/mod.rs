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
#[cfg(not(target_arch = "wasm32"))]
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
pub(super) use crate::tabs::sections::model::{HEAD_H, REACH, ROW_H, SECTION_GAP, SLOT_H};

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
    let style = look::section_style(s);
    let joins = look::joins(s, &laid.entries);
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
    let place = |i: usize, uid: &str, over: bool, in_section: bool| look::Place {
        style,
        over,
        hidden: tab_hidden(uid),
        in_section,
        joins: joins.get(&i).copied().unwrap_or_default(),
    };
    let mut items = col().key(sec::ITEMS_KEY).w_full().mt(-REACH).motion(GLIDE).on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
        tx.live_only();
        let live = s.kernel.slots.untracked(&LIVE);
        live.rects.borrow_mut().insert("content".into(), r);
        live.content_scroll_y.set(live.scroll_pos.get().offset[1]);
    });
    // What the last entry left below its own ground: a row's slot reaches `REACH` past it.
    let mut below: Option<f32> = None;
    let mut prev_is_section = false;
    for (n, entry) in laid.entries.iter().enumerate() {
        match entry {
            Entry::Tab(i) => {
                if let Some(t) = s.tabs.get(*i) {
                    let uid = t.uid();
                    items = items.child(row::tab_row(s, p, t, *i, &nav_order, show_hints, place(*i, &uid, false, false)));
                }
                below = Some(REACH);
                prev_is_section = false;
            }
            Entry::Section(section, tabs) => {
                use crate::tabs::sections::model::SectionStyle;
                let above = style.above(prev_is_section, below);
                let hidden_sec = sec_hidden(&section.id);
                let created = st.naming.is_created(&section.id);
                let editing_this = st.naming.editing().is_some_and(|(id, _)| *id == section.id);
                let use_pill_head = style.pill_header() && !editing_this;
                let frame_style = if style.pill_header() && !use_pill_head { SectionStyle::SoftTray } else { style };
                let mut block = look::style_block(
                    col()
                        .key(format!("sec-block-{}", section.id))
                        .w_full()
                        .mt(above)
                        .motion(GLIDE)
                        .transition(block_transition(*s.appearance_state.reduced_motion)),
                    p,
                    frame_style,
                    section.collapsed,
                    (st.drag.head_shift(&section.id), st.drag.end_shift(&section.id)),
                    st.drag.head_dissolving(&section.id),
                );
                block = if use_pill_head {
                    block.child(header::pill_header(s, p, section, tabs, hidden_sec))
                } else {
                    block.child(header::header(s, p, section, tabs, style, hidden_sec))
                };
                if !section.collapsed {
                    let rows = tabs.iter().filter_map(|&i| {
                        let t = s.tabs.get(i)?;
                        let uid = t.uid();
                        Some(row::tab_row(s, p, t, i, &nav_order, show_hints, place(i, &uid, created, true)))
                    });
                    let mut group = col()
                        .key(format!("sec-rows-{}", section.id))
                        .w_full()
                        .children(rows)
                        .motion(GLIDE)
                        .transition(if created { rune::Transition::none() } else { fold(*s.appearance_state.reduced_motion) });
                    if !use_pill_head {
                        group = group.pt(REACH);
                    }
                    block = block.child(group);
                }
                let trail = style.trail(section.collapsed);
                // Vertical spacing and hairlines match `model::measure` so overlay drag stays locked.
                if let Some(next) = laid.entries.get(n + 1) {
                    let next_tab = matches!(next, Entry::Tab(_));
                    let after = style.after(next_tab, trail);
                    if after > 0.0 {
                        block = block.mb(after);
                    }
                    if !hidden_sec {
                        block = block.children(look::divider(
                            p,
                            style,
                            next_tab,
                            trail,
                            after,
                            st.drag.end_shift(&section.id),
                            st.drag.head_dissolving(&section.id),
                        ));
                    }
                }
                below = Some(trail);
                prev_is_section = true;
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
    let bar_look = look::bar(s);
    if picked && bar_look == look::Bar::Inline {
        let measured;
        let layout = match &settle_view {
            Some((l, _)) => l,
            None => {
                measured = crate::tabs::sections::model::measure(&sec::shown_items(s), style);
                &measured
            }
        };
        let mut rows = layout.blocks.iter().flat_map(|b| match b {
            crate::tabs::sections::model::BlockPos::Tab(r) => std::slice::from_ref(r),
            crate::tabs::sections::model::BlockPos::Section { rows, .. } => rows.as_slice(),
        });
        if let Some(first) = rows.find(|r| st.selection.contains(&r.uid)) {
            let y = if first.pill[0] >= bar::CHIP_H + 2.0 {
                first.pill[0] - bar::CHIP_H - 2.0
            } else {
                let mut bot = first.pill[1];
                for r in rows {
                    if st.selection.contains(&r.uid) && r.pill[0] - bot < bar::CHIP_H + 4.0 {
                        bot = r.pill[1];
                    } else {
                        break;
                    }
                }
                bot + 2.0
            };
            items = items.child(bar::chip(s, p).pin(None, Some(y), Some(0.0), None).raise());
        }
    }
    let foot_bar = picked && bar_look != look::Bar::Inline;
    let content = col()
        .key("sidebar-sections")
        .role("tablist")
        .label_static(t!("settings.general.row.interfaceMode.side"))
        .focus_group()
        .w_full()
        .pb(if foot_bar { BAR_ROOM } else { FADE })
        .motion(Spring::NONE)
        .children(lead)
        .child(items)
        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            s.strip_laid_out(r);
        });
    let live = s.kernel.slots.untracked(&LIVE);
    let scroll_pos = live.scroll_pos.clone();
    let viewport = col()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .ml(-GUTTER)
        .focus_inset(p)
        .scroll_fade(rune::ScrollFade::feather(FADE))
        .scroll_margin(FADE)
        .drawn_rect_into(&live.scroll_rect)
        .on_wheel(|s: &mut App, _, tx: &mut Tx| {
            s.preview_scroll_wheel(tx);
            false
        })
        .on_pointer_move_local(|s: &mut App, p: rune::PointerEvent, tx: &mut Tx| {
            s.preview_pointer_moved([p.window_x, p.window_y], tx);
        })
        .on_scroll_offset(move |at| scroll_pos.set(at))
        .chain_scroll_offset(crate::view::tab_preview::watch_scroll(s, crate::view::tab_preview::ScrollSurface::Sections));
    let scroll = session_view::scroller::scroller(sec::SCROLL_KEY)
        .bar(session_view::scroller::Bar::Hidden)
        .build::<App>(p, viewport, col().key("gutter").w_full().pl(GUTTER).child(content));
    col().key("sidebar-sections-list").w_full().grow(1.0).shrink().min_h(0.0).child(scroll).children(foot_bar.then(|| bar::bar(s, p, bar_look)))
}
