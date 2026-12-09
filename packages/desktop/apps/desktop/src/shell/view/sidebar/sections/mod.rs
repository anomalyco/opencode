//! Experimental › Sidebar sections, drawn: one list of side tabs, some under quiet section headers
//! ("Whisper headers": a label, no box) anywhere in it, set 12 pt clear of neighbouring sections
//! and ungrouped tabs. With no sections it draws as the vertical `TabStrip` does (28 pt rows, 3 pt
//! apart). Selected tabs wear a quiet neutral surface and inset ring, and while any are selected a
//! small bar along the sidebar's foot counts them and offers Group (⌘G) and Clear.

mod bar;
mod header;
pub(crate) mod look;
mod menu;
mod row;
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
pub(super) fn fold() -> rune::Transition {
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
    let end = look::section_end(s);
    let joins = look::joins(s, &laid.entries);
    let place = |i: usize, over: bool| look::Place { over, joins: joins.get(&i).copied().unwrap_or_default() };
    let mut items = col().key("sidebar-sections-items").w_full().mt(-REACH).motion(GLIDE).on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
        tx.live_only();
        s.kernel.slots.untracked(&LIVE).rects.borrow_mut().insert("content".into(), r);
    });
    // What the last entry left below its own ground: a row's slot reaches `REACH` past it.
    let mut below: Option<f32> = None;
    for (n, entry) in laid.entries.iter().enumerate() {
        match entry {
            Entry::Tab(i) => {
                if let Some(t) = s.tabs.get(*i) {
                    items = items.child(row::tab_row(s, p, t, *i, &nav_order, show_hints, place(*i, false)));
                }
                below = Some(REACH);
            }
            Entry::Section(section, tabs) => {
                // 12 pt over a header, less what stands above it already; none over the first.
                let above = below.map_or(REACH, |b| SECTION_GAP - b);
                let carried_sec = st.drag.carried_section(&section.id);
                let landing_sec = !st.drag.is_gesture() && section.members.first().is_some_and(|u| st.drag.landing(u));
                let raised_sec = carried_sec.is_some() || landing_sec;
                let created = st.naming.is_created(&section.id);
                let mut block = col()
                    .key(format!("sec-block-{}", section.id))
                    .w_full()
                    .mt(above)
                    .radius(6.0)
                    .fill(p.bg_deep)
                    .motion(GLIDE)
                    .child(header::header(s, p, section, tabs));
                let trail = if !section.collapsed {
                    let rows = tabs.iter().filter_map(|&i| s.tabs.get(i).map(|t| row::tab_row(s, p, t, i, &nav_order, show_hints, place(i, created))));
                    let group = col()
                        .key(format!("sec-rows-{}", section.id))
                        .w_full()
                        .pt(REACH)
                        .children(rows)
                        .motion(GLIDE)
                        .transition(if created { rune::Transition::none() } else { fold() });
                    block = block.child(group);
                    REACH
                } else {
                    0.0
                };
                // Whatever follows, every section ends the same way (`look::SECTION_END`); the drag
                // model lays it out alike (`model::SectionEnd::after`).
                if let Some(next) = laid.entries.get(n + 1) {
                    let next_tab = matches!(next, Entry::Tab(_));
                    let after = end.after(next_tab, trail);
                    if after > 0.0 {
                        block = block.mb(after);
                    }
                    if end.line() && carried_sec.is_none() {
                        let gap = if next_tab { trail + after + REACH } else { after + SECTION_GAP };
                        block = block.child(look::end_line(
                            p,
                            gap / 2.0 - trail,
                            st.drag.end_shift(&section.id),
                            st.drag.head_dissolving(&section.id),
                        ));
                    }
                }
                below = Some(trail);
                block = match carried_sec {
                    Some(dy) => block.radius(6.0).elevate(p.floating).raise().offset(0.0, dy).offset_motion(rune::Anim::INSTANT),
                    None => {
                        let b = block.offset(0.0, st.drag.block_shift(&section.id));
                        if raised_sec { b.raise() } else { b }
                    }
                };
                items = items.child(block);
            }
        }
    }
    if let Some(shifts) = st.drag.shifts() {
        if let Some(ey) = shifts.end_line {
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
    }
    let picked = !st.selection.is_empty();
    let bar_look = look::bar(s);
    if picked && bar_look == look::Bar::Inline {
        let layout = crate::tabs::sections::model::measure(&sec::shown_items(s), end);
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
        .on_scroll_offset(move |at| scroll_pos.set(at));
    let scroll = session_view::scroller::scroller(sec::SCROLL_KEY)
        .bar(session_view::scroller::Bar::Hidden)
        .build::<App>(p, viewport, col().key("gutter").w_full().pl(GUTTER).child(content));
    col().key("sidebar-sections-list").w_full().grow(1.0).shrink().min_h(0.0).child(scroll).children(foot_bar.then(|| bar::bar(s, p, bar_look)))
}
