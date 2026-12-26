//! Floating shell overlay preview for dragged tabs and Whisper sections (`SURFACE_POPOVER`):
//! renders outside `sidebar-sections-scroll` and its 16 pt edge fades so a dragged row or section
//! stays completely unclipped anywhere in the sidebar (including over `Home`, `Search sessions`,
//! `Automations`, `New session` and the bottom selection bar), rubber-bands past the list ends,
//! and glides smoothly on `GLIDE` into its final landing slot before handing off to the in-list row.

use super::*;
use crate::tabs::sections::drag::{DragState, Settling};
use crate::tabs::sections::model::Item;
use crate::tabs::sections::{self as sec, model};
use opencode_ui::virtual_key::with_prefixed_key;

/// How a pill answers the pointer: `Live` in the list; `Held` is a drag's card, fixed in the look
/// its row had under the pointer when picked up, so picking up and letting go change nothing in it;
/// `Still` is any other card in the drag overlay, at rest.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Look {
    Live,
    Held,
    Still,
}

impl Look {
    /// `e` at `rest` opacity, or `hovered` while the pointer is over its row.
    pub(super) fn swap(self, e: El, rest: f32, hovered: f32) -> El {
        if self == Look::Held { e.opacity(hovered) } else { e.group_opacity(rest, hovered) }
    }
}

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
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    // A tab's card across the list: as wide as its row, indented in a project's group. The list hides
    // the row in one frame and shows it again in one, so its card can't fade (every element's default):
    // nothing would be drawn in its place meanwhile.
    let tab_card = |uid: &str, bare: bool| {
        let indent = if bare { super::super::section_head::GROUP_INDENT } else { 0.0 };
        with_prefixed_key("sec-preview-tab-", uid, |k| el().key(k))
            .absolute(if rtl { x } else { x + indent }, 0.0)
            .unmirrored()
            .w((items_w - indent).max(0.0))
            .motion(super::GLIDE)
            .mount_whole()
            .transition(rune::Transition::none())
    };

    match &st.drag {
        DragState::Dragging { lead, uids, items, end, dy, .. } => {
            let before = model::measure(items, *end);
            let Some(lead_pos) = before.tab(lead) else { return Vec::new() };
            let lead_y = origin_y + lead_pos.pill[0] + *dy;
            let count = (uids.len() > 1).then_some(uids.len());
            // The cards keep the look of the row picked up, wherever they pass; letting go changes it.
            let group = group_of(items, lead);
            let bare = group.bare();
            for u in uids.iter().filter(|u| *u != lead) {
                if let Some(tab) = s.tab(u) {
                    let pos = before.tab(u);
                    let card = super::row::preview_tab(s, p, tab, &nav_order, show_hints, Look::Still, false, None, group);
                    cards.push(
                        tab_card(u, bare)
                            .h(pos.map_or(super::ROW_H, |r| r.pill[1] - r.pill[0]))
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
                let card = super::row::preview_tab(s, p, tab, &nav_order, show_hints, Look::Held, true, count, group);
                cards.push(
                    tab_card(lead, bare)
                        .h(lead_pos.pill[1] - lead_pos.pill[0])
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
            if let Some(card) = section_card(s, p, id, &nav_order, show_hints, true) {
                cards.push(
                    with_prefixed_key("sec-preview-sec-", id, |k| card.key(k))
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
            let shown = sec::shown_items(s);
            let current = model::measure(&shown, style);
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
                        let group = group_of(&shown, u);
                        let bare = group.bare();
                        let look = if u == lead { Look::Held } else { Look::Still };
                        let card = super::row::preview_tab(s, p, tab, &nav_order, show_hints, look, false, None, group);
                        let wrap = tab_card(u, bare)
                            .h(pos.pill[1] - pos.pill[0])
                            .opacity(1.0)
                            .opacity_motion(Spring::NONE)
                            .offset(0.0, origin_y + pos.pill[0])
                            .offset_motion(super::GLIDE)
                            .motion_intent(rune::MotionIntent::CUT);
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
                    if let Some(card) = section_card(s, p, id, &nav_order, show_hints, false) {
                        cards.push(
                            with_prefixed_key("sec-preview-sec-", id, |k| card.key(k))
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
            .transition(rune::Transition::none())
            .inert()
            .a11y_hidden()
            .raise()
            .children(cards),
    ]
}

fn section_card(
    s: &App,
    p: &Pal,
    id: &str,
    nav_order: &[String],
    show_hints: bool,
    lifted: bool,
) -> Option<El> {
    // A project's group isn't in the doc: it's laid out from the tabs' projects.
    let found = sec::shown_items(s).into_iter().find_map(|it| match it {
        Item::Section(sec) if sec.id == id => Some(sec),
        _ => None,
    })?;
    let section = &found;
    let shown = sec::shown(s);
    let tab_indices: Vec<usize> = section
        .members
        .iter()
        .filter_map(|m| shown.iter().find(|(_, u)| u == m).map(|(i, _)| *i))
        .collect();
    let mut block = col()
        .radius(6.0)
        .fill(p.bg_deep)
        .motion(super::GLIDE)
        .mount_whole()
        .transition(rune::Transition::none())
        .child(super::header::preview_header(s, p, section, &tab_indices));
    if !section.collapsed {
        let group = super::look::Group::from_section(id);
        let grouped = group.bare();
        let style = super::look::section_style(s);
        let rows = tab_indices.iter().filter_map(|&i| {
            let tab = s.tabs.get(i)?;
            Some(
                with_prefixed_key("row-", tab.uid_str(), |k| el().key(k))
                    .w_full()
                    .h(style.slot_h(tab.uid_str(), Some(id)))
                    .py(super::REACH)
                    .child(super::row::preview_tab(s, p, tab, nav_order, show_hints, Look::Still, false, None, group)),
            )
        });
        block = block.child(super::rows_column(super::REACH, grouped.then_some(p.border_muted)).key("rows").children(rows));
    }
    if lifted {
        block = block.elevate(p.floating);
    }
    Some(block)
}

/// A tab's project-group context in `items`; under any project group the row leaves its avatar off.
fn group_of(items: &[Item], uid: &str) -> super::look::Group {
    let mut grouped = super::look::Group::None;
    for it in items {
        let Item::Section(s) = it else { continue };
        if s.members.iter().any(|m| m == uid) {
            return super::look::Group::from_section(&s.id);
        }
        if model::is_group(&s.id) {
            grouped = super::look::Group::Project;
        }
    }
    grouped
}
