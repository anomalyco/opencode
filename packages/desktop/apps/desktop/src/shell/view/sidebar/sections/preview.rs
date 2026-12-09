//! Floating shell overlay preview for dragged tabs and Whisper sections (`SURFACE_POPOVER`):
//! renders outside `sidebar-sections-scroll` and its 16 pt edge fades so a dragged row or section
//! stays completely unclipped anywhere in the sidebar (including over `Home`, `Search sessions`,
//! `Automations`, `New session` and the bottom selection bar), rubber-bands past the list ends,
//! and glides smoothly on `GLIDE` into its final landing slot before handing off to the in-list row.

use std::collections::HashMap;

use super::*;
use crate::tabs::sections::drag::{DragState, Settling};
use crate::tabs::sections::{self as sec, model};

/// Whether the sidebar sections surface is onscreen (story stage, docked open, or hover-peek open).
/// Closing the sidebar or leaving hover-peek immediately hides the overlay preview and restores
/// the in-list items inside the sliding-away sidebar.
pub(super) fn surface_open(s: &App) -> bool {
    sec::on(s)
        && !s.window.is_settings()
        && (s.fixture_run.stage.is_some() || *s.sidebar_open || s.peek_state().open())
}

/// Restricts settling `SURFACE_POPOVER` cards to resting rects inside `[vis_top - 0.5, vis_bot + 0.5]`
/// so a settling preview never paints outside `sidebar-sections-scroll` over surrounding chrome.
pub(super) fn in_viewport([top, bot]: [f32; 2], viewport: Option<[f32; 2]>) -> bool {
    match viewport {
        Some([vis_top, vis_bot]) => top >= vis_top - 0.5 && bot <= vis_bot + 0.5,
        None => true,
    }
}

/// Resolves `sidebar-sections-items`'s window box `[x, y, w, h]` (requiring `w > 0`) paired with
/// its scroll viewport `[vis_top, vis_bot]` in `ITEMS_KEY` space while `settling`.
/// Active drags already commit via `tx.animated()`; only settling subscribes to
/// `rune::memo::window_layout_with` so `preview::overlay` and `sections::list` stay in lockstep.
pub(super) fn items_box_and_viewport(s: &App, settling: bool) -> Option<([f32; 4], Option<[f32; 2]>)> {
    let win_layout = settling
        .then(|| {
            rune::memo::window_layout_with(sec::ITEMS_KEY, |r| {
                [(r[0] * 2.0).round() * 0.5, (r[1] * 2.0).round() * 0.5, r[2], r[3]]
            })
        })
        .flatten();
    let rect = win_layout.or_else(|| sec::items_window_box(s)).filter(|r| r[2] > 0.0)?;
    let viewport = settling.then(|| sec::viewport_bounds_from_items_y(s, rect[1])).flatten();
    Some((rect, viewport))
}

pub(crate) fn overlay(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    let st = sec::state(s);
    if !st.drag.shows_preview() || !surface_open(s) {
        return Vec::new();
    }
    let Some(([items_x, items_y, items_w, _], viewport)) =
        items_box_and_viewport(s, st.drag.settling().is_some())
    else {
        return Vec::new();
    };
    let [zx, zy, _, _] = cx.layout("zoomed").unwrap_or([0.0; 4]);
    let (x, origin_y) = (items_x - zx, items_y - zy);
    let p = &pal(s.dark(cx));
    let nav_order = s.nav_order();
    let show_hints = crate::tab_hints::shown(s);
    let mut cards = Vec::new();

    match &st.drag {
        DragState::Dragging { lead, uids, items, end, dy, .. } => {
            let before = model::measure(items, *end);
            let Some(lead_pos) = before.tab(lead) else { return Vec::new() };
            let lead_y = origin_y + lead_pos.pill[0] + *dy;
            let count = (uids.len() > 1).then_some(uids.len());
            let plain = super::look::Place { style: *end, ..Default::default() };
            for u in uids.iter().filter(|u| *u != lead) {
                if let Some(tab) = s.tab(u) {
                    let card = super::row::preview_tab(s, p, tab, &nav_order, show_hints, false, None, plain);
                    cards.push(
                        el().key(format!("sec-preview-tab-{u}"))
                            .absolute(x, 0.0)
                            .unmirrored()
                            .w(items_w)
                            .h(super::ROW_H)
                            .opacity(0.0)
                            .opacity_motion(Spring::NONE)
                            .offset(0.0, lead_y + 3.0)
                            .offset_motion(rune::Anim::INSTANT)
                            .motion_intent(rune::MotionIntent::CUT)
                            .child(card),
                    );
                }
            }
            if let Some(tab) = s.tab(lead) {
                let card = super::row::preview_tab(s, p, tab, &nav_order, show_hints, true, count, plain);
                cards.push(
                    el().key(format!("sec-preview-tab-{lead}"))
                        .absolute(x, 0.0)
                        .unmirrored()
                        .w(items_w)
                        .h(super::ROW_H)
                        .opacity(1.0)
                        .opacity_motion(Spring::NONE)
                        .offset(0.0, lead_y)
                        .offset_motion(rune::Anim::INSTANT)
                        .motion_intent(rune::MotionIntent::CUT)
                        .child(card),
                );
            }
        }
        DragState::DraggingSection { id, items, end, dy, .. } => {
            let before = model::measure(items, *end);
            let Some(span) = before.block_span(id) else { return Vec::new() };
            if let Some(card) = section_card(s, p, id, &nav_order, show_hints, *end, true, None) {
                cards.push(
                    card.key(format!("sec-preview-sec-{id}"))
                        .absolute(x, 0.0)
                        .unmirrored()
                        .w(items_w)
                        .offset(0.0, origin_y + span[0] + *dy)
                        .offset_motion(rune::Anim::INSTANT)
                        .motion_intent(rune::MotionIntent::CUT),
                );
            }
        }
        DragState::Dropped { settling: Some(settling), .. } | DragState::Landed { settling, .. } => {
            let style = super::look::section_style(s);
            let current = model::measure(&sec::shown_items(s), style);
            let joins = super::look::joins(s, &sec::laid(s).entries);
            match settling {
                Settling::Tabs { lead, uids } => {
                    for u in uids.iter().filter(|u| *u != lead).chain(std::iter::once(lead)) {
                        let (Some(pos), Some(tab_idx)) = (current.tab(u), s.tab_at(u)) else {
                            continue;
                        };
                        if !in_viewport(pos.pill, viewport) {
                            continue;
                        }
                        let Some(tab) = s.tabs.get(tab_idx) else { continue };
                        let in_section = current.in_section(u);
                        let in_tray = in_section && style.has_tray();
                        let inset = if in_tray { model::TRAY_PAD_X } else { 0.0 };
                        let place = super::look::Place {
                            style,
                            in_section,
                            joins: joins.get(&tab_idx).copied().unwrap_or_default(),
                            ..Default::default()
                        };
                        let card = super::row::preview_tab(s, p, tab, &nav_order, show_hints, false, None, place);
                        let mut wrap = el()
                            .key(format!("sec-preview-tab-{u}"))
                            .absolute(x + inset, 0.0)
                            .unmirrored()
                            .w(items_w - inset * 2.0)
                            .h(super::ROW_H)
                            .opacity(1.0)
                            .opacity_motion(Spring::NONE)
                            .offset(0.0, origin_y + pos.pill[0])
                            .offset_motion(super::GLIDE)
                            .motion_intent(rune::MotionIntent::CUT);
                        if in_tray {
                            wrap = wrap
                                .radius(model::TRAY_INNER_RADIUS)
                                .fill(p.bg_deep)
                                .child(
                                    el().key("tray-tint")
                                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                                        .radius(model::TRAY_INNER_RADIUS)
                                        .fill(super::look::tray_fill(p))
                                        .a11y_hidden(),
                                );
                        }
                        cards.push(wrap.child(card));
                    }
                }
                Settling::Section { id } => {
                    let (Some(span), Some(visual)) = (current.block_span(id), current.visual_block_span(id, style)) else {
                        return Vec::new();
                    };
                    if !in_viewport(visual, viewport) {
                        return Vec::new();
                    }
                    if let Some(card) = section_card(s, p, id, &nav_order, show_hints, style, false, Some(&joins)) {
                        cards.push(
                            card.key(format!("sec-preview-sec-{id}"))
                                .absolute(x, 0.0)
                                .unmirrored()
                                .w(items_w)
                                .offset(0.0, origin_y + span[0])
                                .offset_motion(super::GLIDE)
                                .motion_intent(rune::MotionIntent::CUT),
                        );
                    }
                }
            }
        }
        _ => {}
    }

    if cards.is_empty() {
        return Vec::new();
    }
    vec![
        el().key("sec-drag-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .inert()
            .a11y_hidden()
            .raise()
            .children(cards),
    ]
}

#[allow(clippy::too_many_arguments)]
fn section_card(
    s: &App,
    p: &Pal,
    id: &str,
    nav_order: &[String],
    show_hints: bool,
    style: model::SectionStyle,
    lifted: bool,
    joins: Option<&HashMap<usize, (bool, bool)>>,
) -> Option<El> {
    let section = sec::state(s).doc.get(id)?;
    let shown = sec::shown(s);
    let tab_indices: Vec<usize> = section
        .members
        .iter()
        .filter_map(|m| shown.iter().find(|(_, u)| u == m).map(|(i, _)| *i))
        .collect();
    let mut block = super::look::style_block(
        col().fill(p.bg_deep).motion(super::GLIDE),
        p,
        style,
        section.collapsed,
        (0.0, 0.0),
        false,
    );
    block = if style.pill_header() {
        block.child(super::header::preview_pill_header(p, section, &tab_indices, lifted))
    } else {
        block.child(super::header::preview_header(s, p, section, &tab_indices, style, lifted))
    };
    if !section.collapsed {
        let rows = tab_indices.iter().filter_map(|&i| {
            let tab = s.tabs.get(i)?;
            let place = super::look::Place {
                style,
                in_section: true,
                joins: joins.and_then(|j| j.get(&i).copied()).unwrap_or_default(),
                ..Default::default()
            };
            Some(
                el().key(format!("row-{}", tab.uid()))
                    .w_full()
                    .h(super::SLOT_H)
                    .py(super::REACH)
                    .child(super::row::preview_tab(s, p, tab, nav_order, show_hints, false, None, place)),
            )
        });
        let mut group = col().key("rows").w_full().children(rows);
        if !style.pill_header() {
            group = group.pt(super::REACH);
        }
        block = block.child(group);
    }
    if lifted {
        block = block.elevate(p.floating);
    }
    Some(block)
}