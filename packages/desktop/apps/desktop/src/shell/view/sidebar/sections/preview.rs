//! Floating shell overlay preview for dragged tabs and Whisper sections (`SURFACE_POPOVER`):
//! renders outside `sidebar-sections-scroll` and its 16 pt edge fades so a dragged row or section
//! stays completely unclipped anywhere in the sidebar (including over `Home`, `Search sessions`,
//! `Automations`, `New session` and the bottom selection bar), rubber-bands past the list ends,
//! and glides smoothly on `GLIDE` into its final landing slot before handing off to the in-list row.

use super::*;
use crate::tabs::sections::drag::{DragState, Settling};
use crate::tabs::sections::model::{Drop, Item};
use crate::tabs::sections::{self as sec, model};
use opencode_ui::virtual_key::with_prefixed_key;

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
        DragState::Dragging { lead, uids, items, end, dy, drop, .. } => {
            let before = model::measure(items, *end);
            let Some(lead_pos) = before.tab(lead) else { return Vec::new() };
            let lead_y = origin_y + lead_pos.pill[0] + *dy;
            let count = (uids.len() > 1).then_some(uids.len());
            let bare = |u: &str| bare(items, u, drop.as_ref());
            for u in uids.iter().filter(|u| *u != lead) {
                if let Some(tab) = s.tab(u) {
                    let pos = before.tab(u);
                    let card = super::row::preview_tab(s, p, tab, &nav_order, show_hints, false, None, bare(u));
                    cards.push(
                        with_prefixed_key("sec-preview-tab-", u, |k| el().key(k))
                            .absolute(x, 0.0)
                            .unmirrored()
                            .w(items_w)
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
                let card = super::row::preview_tab(s, p, tab, &nav_order, show_hints, true, count, bare(lead));
                cards.push(
                    with_prefixed_key("sec-preview-tab-", lead, |k| el().key(k))
                        .absolute(x, 0.0)
                        .unmirrored()
                        .w(items_w)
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
        DragState::Incoming { uid, items, end, grouping, at, drop, .. } => {
            // The arriving tab is not held here (or is, with no landing): its card copy rides in
            // `Live`, keyed by the uid the machine holds, centred on the pointer like a local
            // drag's lead card.
            let live = s.kernel.slots.untracked(&sec::LIVE);
            let stored = live.incoming_tab.borrow();
            let Some(tab) = stored.as_ref().filter(|t| t.uid_str() == uid.as_str()) else { return Vec::new() };
            let bare = incoming_bare(items, uid, drop.as_ref(), !grouping.groups.is_empty());
            let row_h = (*end).row_h(uid, bare);
            let card = super::row::preview_tab(s, p, tab, &nav_order, show_hints, true, None, bare);
            cards.push(
                with_prefixed_key("sec-preview-tab-", uid, |k| el().key(k))
                    .absolute(x, 0.0)
                    .unmirrored()
                    .w(items_w)
                    .h(row_h)
                    .opacity(1.0)
                    .opacity_motion(Spring::NONE)
                    .offset(0.0, origin_y + (at[1] - items_y) - row_h * 0.5)
                    .offset_motion(rune::Anim::INSTANT)
                    .motion_intent(rune::MotionIntent::CUT)
                    .child(card),
            );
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
                        let card = super::row::preview_tab(s, p, tab, &nav_order, show_hints, false, None, bare(&shown, u, None));
                        let wrap = with_prefixed_key("sec-preview-tab-", u, |k| el().key(k))
                            .absolute(x, 0.0)
                            .unmirrored()
                            .w(items_w)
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
        .child(super::header::preview_header(s, p, section, &tab_indices, lifted));
    if !section.collapsed {
        let grouped = model::is_group(id);
        let style = super::look::section_style(s);
        let rows = tab_indices.iter().filter_map(|&i| {
            let tab = s.tabs.get(i)?;
            Some(
                with_prefixed_key("row-", tab.uid_str(), |k| el().key(k))
                    .w_full()
                    .h(style.slot_h(tab.uid_str(), grouped))
                    .py(super::REACH)
                    .child(super::row::preview_tab(s, p, tab, nav_order, show_hints, false, None, grouped)),
            )
        });
        block = block.child(col().key("rows").w_full().pt(super::REACH).children(rows));
    }
    if lifted {
        block = block.elevate(p.floating);
    }
    Some(block)
}

/// Whether tab `uid` sits under a project's group, whose header already shows its avatar: where
/// `drop` lands it, or where it is in `items`.
fn bare(items: &[Item], uid: &str, drop: Option<&Drop>) -> bool {
    let holder = |u: &str| {
        items.iter().find_map(|it| match it {
            Item::Section(s) if s.members.iter().any(|m| m == u) => Some(s.id.as_str()),
            _ => None,
        })
    };
    let grouped = items.iter().any(|it| matches!(it, Item::Section(s) if model::is_group(&s.id)));
    let target = match drop {
        Some(Drop::Into { id, .. }) => Some(id.as_str()),
        Some(Drop::Before(u) | Drop::After(u)) => holder(u),
        Some(Drop::BeforeSection(_) | Drop::End) => None,
        None => holder(uid),
    };
    grouped && target.is_none_or(model::is_group)
}

/// `bare` for a tab from another window: as [`bare`] where its drop lands it, except that with
/// no drop (or a bare-list drop) it is not among `items` to ask — it lands in its own project's
/// group whenever Group by Project groups this list (`grouping_on`, built counting it), even
/// when that group does not exist here yet.
fn incoming_bare(items: &[Item], uid: &str, drop: Option<&Drop>, grouping_on: bool) -> bool {
    let holder = |u: &str| {
        items.iter().find_map(|it| match it {
            Item::Section(s) if s.members.iter().any(|m| m == u) => Some(s.id.as_str()),
            _ => None,
        })
    };
    match drop {
        Some(Drop::Into { id, .. }) => model::is_group(id),
        Some(Drop::Before(u) | Drop::After(u)) => holder(u).is_some_and(model::is_group),
        Some(Drop::BeforeSection(_) | Drop::End) => grouping_on,
        None => holder(uid).map_or(grouping_on, model::is_group),
    }
}
