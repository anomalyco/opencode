//! Dragging in the sections list as one explicit state machine:
//! - Vertical press + 4 pt travel on a tab drags it (or every selected tab in list order when the
//!   pressed tab is part of a multi-selection): the floating preview rides in a shell overlay
//!   layer above the scroll viewport (never clipped by the list or its edge fades), siblings part
//!   smoothly on `GLIDE` to show the exact landing slot, section headers light when targeted, and
//!   a drop bar previews bare drops at the list's end.
//! - Past the first or last drop slot (or viewport edge while auto-scrolling), the preview follows
//!   the pointer with iOS-style rubber-band resistance (`0.55` damping, `24 pt` cap; clamped with
//!   zero overshoot under Reduce Motion) and springs back on release into the nearest valid slot.
//! - Vertical press + 4 pt travel on a Whisper header lifts and carries the entire section
//!   (header + member rows together) in the same overlay layer with the same rubber-band bounds.
//! - Hysteresis stabilizes every boundary against pointer tremor; `Escape`, window blur or pointer
//!   cancel springs everything back cleanly; trailing clicks are swallowed only when released over
//!   the pressed element itself.

use std::collections::HashMap;
use std::rc::Rc;

use rustc_hash::FxHashMap;

use super::model::{
    self, BlockPos, Drop, HEAD_H, INDEX_THRESHOLD, Item, Layout, REACH, RowPos, SECTION_GAP,
    SectionStyle,
};

const MOUSE_SLOP: f32 = 4.0;
const TOUCH_SLOP: f32 = 8.0;
/// Half-width of the deadband (`±HYST`) around every hit-test boundary so crossing never flickers.
const HYST: f32 = 2.0;
/// iOS rubber-band damping and asymptotic cap past the first or last drop slot
/// (`rune_motion::gesture::rubber_band`, `c = 0.55`, `dimension = 24.0`).
const RUBBER_DAMPING: f32 = 0.55;
const RUBBER_CAP: f32 = 24.0;
/// How long the overlay preview stays gliding on `GLIDE` after release before handing off in-list.
pub const LAND_SETTLE: f64 = 0.35;
/// Transient placeholder UID used only while measuring incoming cross-window drop shifts.
pub const INCOMING_UID: &str = "\0incoming";

/// Post-release overlay glide target carrying only the data valid for that item kind.
#[derive(Clone, Debug, PartialEq)]
pub enum Settling {
    Tabs { lead: String, uids: Vec<String> },
    Section { id: String },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shifts {
    pub tabs: FxHashMap<String, f32>,
    pub heads: FxHashMap<String, f32>,
    pub blocks: FxHashMap<String, f32>,
    pub dissolve_heads: Vec<String>,
    pub end_line: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabDragSpec {
    pub lead: String,
    pub uids: Vec<String>,
    pub items: Vec<Item>,
    pub end: SectionStyle,
    pub grab_y: f32,
    pub start_scroll: f32,
    /// Group by Project: a tab only lands in its own project's group.
    pub grouping: Rc<model::Grouping>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SectionDragSpec {
    pub id: String,
    pub items: Vec<Item>,
    pub end: SectionStyle,
    pub start_scroll: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum DragState {
    #[default]
    Idle,
    /// Modifier-click (`⌘`/`⇧`) or header end-slot button press: ignore drag phases until release.
    Ignoring,
    /// Pressed on tab `spec.lead`, carrying `spec.uids` once vertical travel reaches slop.
    Pending { spec: TabDragSpec, touch: bool },
    Dragging {
        lead: String,
        uids: Vec<String>,
        items: Vec<Item>,
        end: SectionStyle,
        grab_y: f32,
        start_scroll: f32,
        grouping: Rc<model::Grouping>,
        dy: f32,
        raw_zone: Option<Drop>,
        drop: Option<Drop>,
        shifts: Shifts,
    },
    /// Pressed on section `spec.id`'s header.
    PendingSection { spec: SectionDragSpec, touch: bool },
    /// Carrying section `id` (header + rows as one block) to index `to` among top-level items.
    DraggingSection {
        id: String,
        items: Vec<Item>,
        end: SectionStyle,
        start_scroll: f32,
        dy: f32,
        raw_to: usize,
        to: Option<usize>,
        shifts: Shifts,
    },
    /// Released over `source` after a drag: swallows any trailing `Press` for `source` in this
    /// frame without affecting clicks on any other tab or section header.
    Dropped { source: String, settling: Option<Settling>, until: f64 },
    /// Settling after a drag: keeps the overlay preview gliding to its landing slot until `until`.
    Landed { settling: Settling, until: f64 },
    /// A tab dragged from another window hovering over this sidebar (never hides existing rows).
    Incoming { raw_zone: Option<Drop>, drop: Option<Drop>, shifts: Shifts, indicator_y: Option<f32> },
}

pub enum Event {
    Ignore,
    Down { spec: TabDragSpec, touch: bool },
    Move { dy: f32, scroll_y: f32, viewport: Option<[f32; 2]>, reduced_motion: bool },
    /// Horizontal tear-out took the pointer outside the sidebar: close in-sidebar preview shifts
    /// while keeping the press ready if the pointer re-enters the sidebar before release.
    Park,
    DownSection { id: String, items: Vec<Item>, end: SectionStyle, start_scroll: f32, touch: bool },
    MoveSection { dy: f32, scroll_y: f32, viewport: Option<[f32; 2]>, reduced_motion: bool },
    Up { on_self: bool, now: f64, reduced_motion: bool },
    Cancel { now: f64, reduced_motion: bool },
    /// The row's or header's `on_press` after `Up` (`Some(key)` for the pressed tab uid or section
    /// id; `None` when `poll` flushes an unconsumed `Dropped` state on the next tick).
    Press(Option<String>),
    /// Clock tick for clearing `Landed` back to `Idle` once the glide settles.
    Tick { now: f64 },
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    None,
    Redraw,
    Commit { uids: Vec<String>, drop: Drop },
    Reorder { id: String, to: usize },
    Click,
}

fn slop(touch: bool) -> f32 {
    if touch { TOUCH_SLOP } else { MOUSE_SLOP }
}

fn rubber_band(overshoot: f32) -> f32 {
    if !overshoot.is_finite() {
        return 0.0;
    }
    let x = overshoot.abs();
    ((1.0 - 1.0 / (x * RUBBER_DAMPING / RUBBER_CAP + 1.0)) * RUBBER_CAP).copysign(overshoot)
}

fn constrain_top(raw_top: f32, lo_top: f32, hi_top: f32, reduced_motion: bool) -> f32 {
    let hi_top = hi_top.max(lo_top);
    if reduced_motion {
        raw_top.clamp(lo_top, hi_top)
    } else if raw_top < lo_top {
        lo_top + rubber_band(raw_top - lo_top)
    } else if raw_top > hi_top {
        hi_top + rubber_band(raw_top - hi_top)
    } else {
        raw_top
    }
}

fn finish_drag(source: String, settling: Option<Settling>, on_self: bool, now: f64) -> DragState {
    let until = if settling.is_some() { now + LAND_SETTLE } else { now };
    match (on_self, settling) {
        (true, settling) => DragState::Dropped { source, settling, until },
        (false, Some(settling)) => DragState::Landed { settling, until },
        (false, None) => DragState::Idle,
    }
}

pub fn step(state: &mut DragState, event: Event) -> Effect {
    match (std::mem::take(state), event) {
        (_, Event::Ignore) => {
            *state = DragState::Ignoring;
            Effect::None
        }
        (DragState::Ignoring, Event::Move { .. } | Event::MoveSection { .. } | Event::Park) => {
            *state = DragState::Ignoring;
            Effect::None
        }
        (DragState::Ignoring, Event::Up { .. } | Event::Cancel { .. }) => Effect::None,
        (DragState::Ignoring, Event::Press(Some(_))) => Effect::Click,
        (_, Event::Down { spec, touch }) => {
            *state = DragState::Pending { spec, touch };
            Effect::None
        }
        (_, Event::DownSection { id, items, end, start_scroll, touch }) => {
            *state = DragState::PendingSection { spec: SectionDragSpec { id, items, end, start_scroll }, touch };
            Effect::None
        }
        (DragState::Dragging { lead, uids, items, end, grab_y, start_scroll, grouping, .. }, Event::Park) => {
            *state = DragState::Pending { spec: TabDragSpec { lead, uids, items, end, grab_y, start_scroll, grouping }, touch: false };
            Effect::Redraw
        }
        (s @ DragState::Pending { .. }, Event::Park) => {
            *state = s;
            Effect::None
        }
        (DragState::Pending { spec, touch }, Event::Move { dy, scroll_y, viewport, reduced_motion }) => {
            let vdy = dy + (scroll_y - spec.start_scroll);
            if vdy.abs() < slop(touch) {
                *state = DragState::Pending { spec, touch };
                return Effect::None;
            }
            *state = update_tab_drag(spec, vdy, viewport, reduced_motion, None);
            Effect::Redraw
        }
        (DragState::Dragging { lead, uids, items, end, grab_y, start_scroll, grouping, raw_zone, .. }, Event::Move { dy, scroll_y, viewport, reduced_motion }) => {
            let vdy = dy + (scroll_y - start_scroll);
            *state = update_tab_drag(TabDragSpec { lead, uids, items, end, grab_y, start_scroll, grouping }, vdy, viewport, reduced_motion, raw_zone);
            Effect::Redraw
        }
        (DragState::PendingSection { spec, touch }, Event::MoveSection { dy, scroll_y, viewport, reduced_motion }) => {
            let vdy = dy + (scroll_y - spec.start_scroll);
            if vdy.abs() < slop(touch) {
                *state = DragState::PendingSection { spec, touch };
                return Effect::None;
            }
            let from = spec.items.iter().position(|it| it.is_section(&spec.id)).unwrap_or(0);
            *state = update_section_drag(spec, vdy, viewport, reduced_motion, from);
            Effect::Redraw
        }
        (DragState::DraggingSection { id, items, end, start_scroll, raw_to, .. }, Event::MoveSection { dy, scroll_y, viewport, reduced_motion }) => {
            let vdy = dy + (scroll_y - start_scroll);
            *state = update_section_drag(SectionDragSpec { id, items, end, start_scroll }, vdy, viewport, reduced_motion, raw_to);
            Effect::Redraw
        }
        (DragState::Dragging { lead, uids, items, drop: Some(drop), .. }, Event::Up { on_self, now, reduced_motion }) => {
            let into_collapsed = matches!(
                &drop,
                Drop::Into { id, .. } if items.iter().any(|it| matches!(it, Item::Section(s) if s.id == *id && s.collapsed))
            );
            let settling = (!reduced_motion && !into_collapsed).then(|| Settling::Tabs {
                lead: lead.clone(),
                uids: uids.clone(),
            });
            *state = finish_drag(lead, settling, on_self, now);
            Effect::Commit { uids, drop }
        }
        (DragState::DraggingSection { id, to: Some(to), .. }, Event::Up { on_self, now, reduced_motion }) => {
            let settling = (!reduced_motion).then(|| Settling::Section { id: id.clone() });
            *state = finish_drag(id.clone(), settling, on_self, now);
            Effect::Reorder { id, to }
        }
        (DragState::Dragging { lead, uids, dy, .. }, Event::Up { on_self, now, reduced_motion }) => {
            let settling = (!reduced_motion && (dy.abs() > 0.5 || uids.len() > 1))
                .then(|| Settling::Tabs { lead: lead.clone(), uids });
            *state = finish_drag(lead, settling, on_self, now);
            Effect::Redraw
        }
        (DragState::DraggingSection { id, dy, .. }, Event::Up { on_self, now, reduced_motion }) => {
            let settling = (!reduced_motion && dy.abs() > 0.5)
                .then(|| Settling::Section { id: id.clone() });
            *state = finish_drag(id, settling, on_self, now);
            Effect::Redraw
        }
        (DragState::Dragging { lead, uids, dy, .. }, Event::Cancel { now, reduced_motion }) => {
            if !reduced_motion && (dy.abs() > 0.5 || uids.len() > 1) {
                *state = DragState::Landed {
                    settling: Settling::Tabs { lead, uids },
                    until: now + LAND_SETTLE,
                };
            }
            Effect::Redraw
        }
        (DragState::DraggingSection { id, dy, .. }, Event::Cancel { now, reduced_motion }) => {
            if !reduced_motion && dy.abs() > 0.5 {
                *state = DragState::Landed {
                    settling: Settling::Section { id },
                    until: now + LAND_SETTLE,
                };
            }
            Effect::Redraw
        }
        (DragState::Dropped { source, settling, until }, Event::Press(pressed)) => {
            *state = match settling {
                Some(settling) => DragState::Landed { settling, until },
                None => DragState::Idle,
            };
            if pressed.is_none() || pressed.as_deref() == Some(source.as_str()) {
                Effect::None
            } else {
                Effect::Click
            }
        }
        (
            DragState::Idle
            | DragState::Pending { .. }
            | DragState::PendingSection { .. }
            | DragState::Landed { .. }
            | DragState::Dragging { .. }
            | DragState::DraggingSection { .. }
            | DragState::Incoming { .. },
            Event::Press(Some(_)),
        ) => Effect::Click,
        (DragState::Landed { until, .. }, Event::Tick { now }) if now >= until => Effect::Redraw,
        (s @ DragState::Landed { .. }, Event::Tick { .. }) => {
            *state = s;
            Effect::None
        }
        (DragState::Pending { .. } | DragState::PendingSection { .. }, Event::Up { .. } | Event::Cancel { .. }) => Effect::None,
        (s, _) => {
            *state = s;
            Effect::None
        }
    }
}

fn clamp_drag_dy(
    own_top: f32,
    raw_dy: f32,
    first_top: f32,
    last_top: f32,
    viewport: Option<[f32; 2]>,
    fit_h: impl FnOnce(f32, f32) -> f32,
    reduced_motion: bool,
) -> (f32, f32) {
    let (lo_top, hi_top, hit_dy) = match viewport {
        Some([vis_top, vis_bot]) => {
            let h = fit_h(vis_top, vis_bot);
            let lo = first_top.max(vis_top).min(last_top);
            let hi = last_top.min(vis_bot - h).max(lo);
            let hit_lo = vis_top - 16.0;
            let hit_hi = (vis_bot - h + 24.0).max(hit_lo);
            (lo, hi, (own_top + raw_dy).clamp(hit_lo, hit_hi) - own_top)
        }
        None => (first_top, last_top, raw_dy),
    };
    (constrain_top(own_top + raw_dy, lo_top, hi_top, reduced_motion) - own_top, hit_dy)
}

fn update_tab_drag(spec: TabDragSpec, raw_dy: f32, viewport: Option<[f32; 2]>, reduced_motion: bool, prev_raw: Option<Drop>) -> DragState {
    let TabDragSpec { lead, uids, items, end, grab_y, start_scroll, grouping } = spec;
    let before = model::measure(&items, end);
    let (dy, hit_dy, base_y) = match before.tab(&lead) {
        Some(r) => {
            let mut end_items = items.clone();
            model::land(&mut end_items, &uids, &Drop::End);
            let row_h = r.pill[1] - r.pill[0];
            let end_pill_top = model::measure(&end_items, end).tab(&lead).map_or(before.total_h - REACH - row_h, |er| er.pill[0]);
            let last_top = end_pill_top.max(before.total_h - REACH - row_h).max(REACH);
            let (dy, hit_dy) = clamp_drag_dy(r.pill[0], raw_dy, REACH, last_top, viewport, |_, _| row_h, reduced_motion);
            (dy, hit_dy, (r.pill[0] + r.pill[1]) * 0.5)
        }
        None => (raw_dy, raw_dy, grab_y),
    };
    // Measure from the carried pill's vertical centre with a gentle leading-edge advance so a
    // 1-slot drag (`±31 pt`) swaps cleanly regardless of where inside the 28 pt row the press landed.
    let pointer_y = base_y + hit_dy + hit_dy.clamp(-8.0, 8.0);
    let next_raw = zone_at(&before, end, &uids, pointer_y);
    let raw_zone = match prev_raw {
        p if p != next_raw && (zone_at(&before, end, &uids, pointer_y - HYST) == p || zone_at(&before, end, &uids, pointer_y + HYST) == p) => p,
        _ => next_raw,
    };
    let mut after_items = items.clone();
    let drop = raw_zone.clone().filter(|d| fits_group(&items, &uids, d, &grouping)).filter(|d| {
        model::land(&mut after_items, &uids, d);
        model::regroup(&mut after_items, &grouping);
        after_items != items
    });
    let shifts = drop.as_ref().map_or_else(Shifts::default, |d| tab_shifts(&before, &model::measure(&after_items, end), &uids, d));
    DragState::Dragging { lead, uids, items, end, grab_y, start_scroll, grouping, dy, raw_zone, drop, shifts }
}

/// Under Group by Project a tab's group comes from its project: it lands in a section, in its own
/// project's group, or out of a section among the groups (which puts it in its own); never in
/// another project's group, nor out of its group into none.
fn fits_group(items: &[Item], uids: &[String], drop: &Drop, g: &model::Grouping) -> bool {
    if g.groups.is_empty() {
        return true;
    }
    let holder = |u: &str| items.iter().find_map(|it| match it {
        Item::Section(s) if s.members.iter().any(|m| m == u) => Some(s.id.as_str()),
        _ => None,
    });
    let target = match drop {
        Drop::Into { id, .. } => Some(id.as_str()),
        Drop::Before(u) | Drop::After(u) => holder(u),
        Drop::BeforeSection(_) | Drop::End => None,
    };
    match target {
        Some(id) if model::is_group(id) => uids.iter().all(|u| g.group_of(u) == id),
        Some(_) => true,
        None => {
            let members = model::section_members(items);
            if uids.len() > INDEX_THRESHOLD && members > INDEX_THRESHOLD {
                let mut in_group: HashMap<&str, bool> = HashMap::with_capacity(members);
                for it in items {
                    if let Item::Section(s) = it {
                        let grouped = model::is_group(&s.id);
                        for m in &s.members { in_group.entry(m.as_str()).or_insert(grouped); }
                    }
                }
                uids.iter().all(|u| !in_group.get(u.as_str()).copied().unwrap_or(false))
            } else {
                uids.iter().all(|u| !holder(u).is_some_and(model::is_group))
            }
        }
    }
}

fn update_section_drag(spec: SectionDragSpec, raw_dy: f32, viewport: Option<[f32; 2]>, reduced_motion: bool, prev_raw: usize) -> DragState {
    let SectionDragSpec { id, items, end, start_scroll } = spec;
    let before = model::measure(&items, end);
    let Some(from) = items.iter().position(|it| it.is_section(&id)) else {
        return DragState::DraggingSection { id, items, end, start_scroll, dy: raw_dy, raw_to: 0, to: None, shifts: Shifts::default() };
    };
    let own = before.blocks[from].visual_span(end);
    let sec_h = (own[1] - own[0]).max(1.0);
    let mut end_items = items.clone();
    model::place_section(&mut end_items, &id, items.len() - 1);
    let last_top = model::measure(&end_items, end).visual_block_span(&id, end).map_or(before.total_h - sec_h, |s| s[0]).max(REACH);
    let (dy, hit_dy) = clamp_drag_dy(own[0], raw_dy, REACH, last_top, viewport, |vt, vb| sec_h.min((vb - vt - HEAD_H).max(HEAD_H)), reduced_motion);
    // Project groups stay below a person's sections: a section moves among the sections, a
    // group among the groups.
    let grouped = |it: &Item| matches!(it, Item::Section(s) if model::is_group(&s.id));
    let (lo, hi) = if model::is_group(&id) {
        (items.iter().position(grouped).unwrap_or(from), items.len() - 1)
    } else {
        (0, items.iter().rposition(|it| !grouped(it)).unwrap_or(0))
    };
    let slot = |dy: f32| section_slot(&before, end, from, own, dy).clamp(lo, hi.max(lo));
    let next_raw = slot(hit_dy);
    let raw_to = if next_raw != prev_raw
        && (slot(hit_dy - HYST) == prev_raw
            || slot(hit_dy + HYST) == prev_raw)
    {
        prev_raw
    } else {
        next_raw
    };
    let to = (raw_to != from).then_some(raw_to);
    let shifts = to.map_or_else(Shifts::default, |target| {
        let mut after_items = items.clone();
        model::place_section(&mut after_items, &id, target);
        section_shifts(&before, &model::measure(&after_items, end), &id)
    });
    DragState::DraggingSection { id, items, end, start_scroll, dy, raw_to, to, shifts }
}

fn section_slot(layout: &Layout, style: SectionStyle, from: usize, own: [f32; 2], dy: f32) -> usize {
    let mid = |b: &BlockPos| {
        let s = b.visual_span(style);
        (s[0] + s[1]) * 0.5
    };
    if dy < 0.0 {
        let drag_top = own[0] + dy;
        from - layout.blocks[..from].iter().filter(|b| drag_top < mid(b)).count()
    } else if dy > 0.0 {
        let drag_bot = own[1] + dy;
        from + layout.blocks[from + 1..].iter().filter(|b| drag_bot > mid(b)).count()
    } else {
        from
    }
}

fn row_drop(r: &RowPos, y: f32) -> Drop {
    if y < (r.pill[0] + r.pill[1]) * 0.5 { Drop::Before(r.uid.clone()) } else { Drop::After(r.uid.clone()) }
}

fn section_end(bot: f32, next: Option<&BlockPos>, style: SectionStyle, gap_scale: f32, tail_pad: f32) -> f32 {
    match next {
        Some(BlockPos::Tab(nr)) => (bot + nr.pill[0]) * 0.5,
        Some(next_block @ BlockPos::Section { .. }) => {
            let gap = next_block.visual_span(style)[0] - bot;
            bot + (gap / SECTION_GAP) * gap_scale
        }
        None => bot + tail_pad,
    }
}

/// Exhaustive partition of `(-∞, +∞)` into drop candidates for `carried` at content `y`.
fn zone_at(layout: &Layout, style: SectionStyle, carried: &[String], y: f32) -> Option<Drop> {
    let blocks = &layout.blocks;
    if blocks.is_empty() { return None; }
    for (n, block) in blocks.iter().enumerate() {
        let next = blocks.get(n + 1);
        match block {
            BlockPos::Tab(r) => {
                let end = match next {
                    Some(BlockPos::Tab(nr)) => (r.pill[1] + nr.pill[0]) * 0.5,
                    Some(next_block @ BlockPos::Section { .. }) => next_block.visual_span(style)[0] - 4.5,
                    None => f32::INFINITY,
                };
                if y < end { return Some(row_drop(r, y)); }
            }
            BlockPos::Section { id, collapsed, members, head, rows, .. } => {
                if y < head[0] + if *collapsed { 4.0 } else { 7.5 } {
                    return Some(Drop::BeforeSection(id.clone()));
                }
                let bot = block.visual_span(style)[1];
                if *collapsed {
                    if y < section_end(bot, next, style, 3.5, 6.0) {
                        return Some(Drop::Into { id: id.clone(), prepend: false });
                    }
                    if next.is_none() { return Some(Drop::End); }
                    continue;
                }
                let from_this = carried.iter().all(|u| members.contains(u));
                let stay: Vec<&RowPos> = rows.iter().filter(|r| !carried.contains(&r.uid)).collect();
                if y < rows.first().map_or(head[1] + 2.0, |r| r.pill[0]) {
                    return if from_this { stay.first().map(|r| Drop::Before(r.uid.clone())) } else { Some(Drop::Into { id: id.clone(), prepend: true }) };
                }
                let sec_end = section_end(bot, next, style, 4.5, 9.0);
                if y < sec_end {
                    for (k, r) in rows.iter().enumerate() {
                        let r_end = rows.get(k + 1).map_or(sec_end, |nr| (r.pill[1] + nr.pill[0]) * 0.5);
                        if y < r_end { return Some(row_drop(r, y)); }
                    }
                    return None;
                }
                if next.is_none() { return Some(Drop::End); }
            }
        }
    }
    Some(Drop::End)
}

fn record_tab_shift(after: &Layout, r: &RowPos, out: &mut FxHashMap<String, f32>) -> bool {
    if let Some(ar) = after.tab(&r.uid) {
        let d = ar.slot_top - r.slot_top;
        if d.abs() > 0.01 {
            out.insert(r.uid.clone(), d);
            return true;
        }
    }
    false
}

fn tab_shifts(before: &Layout, after: &Layout, carried: &[String], drop: &Drop) -> Shifts {
    let mut out = Shifts::default();
    let mut any_moved = false;
    for b in &before.blocks {
        match b {
            BlockPos::Tab(r) if !carried.contains(&r.uid) => any_moved |= record_tab_shift(after, r, &mut out.tabs),
            BlockPos::Section { id, head, rows, .. } => {
                match after.head_top(id) {
                    Some(ah) => {
                        let d = ah - head[0];
                        if d.abs() > 0.01 {
                            out.heads.insert(id.clone(), d);
                            any_moved = true;
                        }
                    }
                    None => out.dissolve_heads.push(id.clone()),
                }
                for r in rows.iter().filter(|r| !carried.contains(&r.uid)) {
                    any_moved |= record_tab_shift(after, r, &mut out.tabs);
                }
            }
            BlockPos::Tab(_) => {}
        }
    }
    if matches!(drop, Drop::End) && !any_moved && let Some(first) = carried.first() && let Some(ar) = after.tab(first) {
        out.end_line = Some(ar.pill[0] - REACH);
    }
    out
}

fn section_shifts(before: &Layout, after: &Layout, dragged_id: &str) -> Shifts {
    let mut out = Shifts::default();
    for b in &before.blocks {
        match b {
            BlockPos::Tab(r) => { record_tab_shift(after, r, &mut out.tabs); }
            BlockPos::Section { id, block, .. } if id != dragged_id => {
                if let Some(ab) = after.block_span(id) {
                    let d = ab[0] - block[0];
                    if d.abs() > 0.01 { out.blocks.insert(id.clone(), d); }
                }
            }
            BlockPos::Section { .. } => {}
        }
    }
    out
}

/// Fallback drop target when Group by Project rejects a hovered zone: lands at the end of the
/// incoming tab's own project group, or the sorted group boundary (or list end) if unseen.
fn fallback_group_drop(items: &[Item], grouping: &model::Grouping, own_id: &str) -> Drop {
    for it in items {
        if let Item::Section(s) = it && s.id == own_id {
            return if !s.collapsed && let Some(last) = s.members.last() {
                Drop::After(last.clone())
            } else {
                Drop::Into { id: s.id.clone(), prepend: false }
            };
        }
    }
    if let Some(pos) = grouping.groups.iter().position(|(id, _)| id == own_id) {
        for (next_id, _) in &grouping.groups[pos + 1..] {
            if items.iter().any(|it| it.is_section(next_id)) {
                return Drop::BeforeSection(next_id.clone());
            }
        }
    }
    Drop::End
}

/// Computes the next [`DragState::Incoming`] for an external tab hovering at content `y`,
/// returning `None` when a local drag owns `prev` or when the resulting state is unchanged.
pub fn incoming_state(
    prev: &DragState,
    items: &[Item],
    end: SectionStyle,
    grouping: &model::Grouping,
    y: f32,
) -> Option<DragState> {
    let prev_raw = match prev {
        DragState::Idle => None,
        DragState::Incoming { raw_zone, .. } => raw_zone.clone(),
        _ => return None,
    };
    if items.is_empty() {
        let shifts = Shifts { end_line: Some(REACH + 1.0), ..Shifts::default() };
        let next = DragState::Incoming { raw_zone: None, drop: Some(Drop::End), shifts, indicator_y: Some(REACH + 1.0) };
        return (next != *prev).then_some(next);
    }
    let before = model::measure(items, end);
    let carried = [INCOMING_UID.to_owned()];
    let next_raw = zone_at(&before, end, &carried, y);
    let raw_zone = match prev_raw {
        p if p != next_raw && (zone_at(&before, end, &carried, y - HYST) == p || zone_at(&before, end, &carried, y + HYST) == p) => p,
        _ => next_raw,
    };
    let candidate = raw_zone.clone().filter(|d| fits_group(items, &carried, d, grouping)).unwrap_or_else(|| {
        if grouping.groups.is_empty() { Drop::End } else { fallback_group_drop(items, grouping, grouping.group_of(INCOMING_UID)) }
    });
    let mut after_items = items.to_vec();
    model::land(&mut after_items, &carried, &candidate);
    model::regroup(&mut after_items, grouping);
    let max_y = (before.total_h + 8.0).max(REACH + 1.0);
    let (shifts, indicator_y) = if after_items.as_slice() != items {
        let after = model::measure(&after_items, end);
        let mut shifts = tab_shifts(&before, &after, &carried, &candidate);
        if let Some(ey) = &mut shifts.end_line { *ey = ey.min(max_y); }
        if shifts.end_line.is_none() && shifts.tabs.is_empty() && shifts.heads.is_empty() && !matches!(candidate, Drop::Into { .. }) {
            shifts.end_line = Some(after.tab(INCOMING_UID).map_or(max_y, |ar| (ar.pill[0] - REACH).min(max_y)));
        }
        let iy = shifts.end_line.or_else(|| after.tab(INCOMING_UID).map(|ar| ar.pill[0] - REACH)).or_else(|| match &candidate {
            Drop::Into { id, .. } => before.head_top(id).map(|y| y + HEAD_H * 0.5),
            _ => after.head_top(grouping.group_of(INCOMING_UID)),
        });
        (shifts, iy)
    } else {
        let ey = before.total_h.max(REACH + 1.0);
        (Shifts { end_line: Some(ey), ..Shifts::default() }, Some(ey))
    };
    let next = DragState::Incoming { raw_zone, drop: Some(candidate), shifts, indicator_y };
    (next != *prev).then_some(next)
}

impl DragState {
    pub fn is_idle(&self) -> bool {
        matches!(self, DragState::Idle)
    }

    pub fn is_active(&self) -> bool {
        matches!(self, DragState::Dragging { .. } | DragState::DraggingSection { .. } | DragState::Incoming { .. })
    }

    pub fn is_gesture(&self) -> bool {
        matches!(
            self,
            DragState::Pending { .. }
                | DragState::Dragging { .. }
                | DragState::PendingSection { .. }
                | DragState::DraggingSection { .. }
        )
    }

    /// Post-release settling glide target, if any.
    pub fn settling(&self) -> Option<&Settling> {
        match self {
            DragState::Dropped { settling, .. } => settling.as_ref(),
            DragState::Landed { settling, .. } => Some(settling),
            _ => None,
        }
    }

    /// Whether the shell overlay layer has an active or settling drag preview right now.
    pub fn shows_preview(&self) -> bool {
        matches!(self, DragState::Dragging { .. } | DragState::DraggingSection { .. }) || self.settling().is_some()
    }

    /// Whether tab `uid` is currently represented by an active or settling drag preview.
    pub fn hides_tab(&self, uid: &str) -> bool {
        match self {
            DragState::Dragging { uids, .. } => uids.iter().any(|u| u == uid),
            _ => matches!(self.settling(), Some(Settling::Tabs { uids, .. }) if uids.iter().any(|u| u == uid)),
        }
    }

    /// Whether section `id` is currently represented by an active or settling drag preview.
    pub fn hides_section(&self, id: &str) -> bool {
        match self {
            DragState::DraggingSection { id: dragged, .. } => dragged == id,
            _ => matches!(self.settling(), Some(Settling::Section { id: dragged }) if dragged == id),
        }
    }

    pub fn multi_dragging(&self) -> bool {
        matches!(self, DragState::Pending { spec: TabDragSpec { uids, .. }, .. } | DragState::Dragging { uids, .. } if uids.len() > 1)
    }

    pub fn drop(&self) -> Option<&Drop> {
        match self {
            DragState::Dragging { drop, .. } | DragState::Incoming { drop, .. } => drop.as_ref(),
            _ => None,
        }
    }

    /// Content-local Y of the active incoming drop indicator, if any.
    pub fn incoming_y(&self) -> Option<f32> {
        match self { DragState::Incoming { indicator_y, .. } => *indicator_y, _ => None }
    }

    /// Takes the active cross-window incoming drop target, returning the state to `Idle`.
    pub fn take_incoming(&mut self) -> Option<Drop> {
        if !matches!(self, DragState::Incoming { .. }) {
            return None;
        }
        match std::mem::take(self) {
            DragState::Incoming { drop, .. } => drop,
            _ => None,
        }
    }

    /// Whether the active drop brings at least one external tab into section `id` via a member row.
    pub fn joining_section(&self, members: &[String]) -> bool {
        match self {
            DragState::Dragging { uids, drop: Some(Drop::Before(u) | Drop::After(u)), .. } => {
                members.contains(u) && uids.iter().any(|c| !members.contains(c))
            }
            DragState::Incoming { drop: Some(Drop::Before(u) | Drop::After(u)), .. } => {
                members.contains(u)
            }
            _ => false,
        }
    }

    /// Clock deadline when `Dropped` or `Landed` wakes `poll` to flush or return to `Idle`.
    pub fn land_due(&self) -> Option<f64> {
        match self {
            DragState::Dropped { until, .. } | DragState::Landed { until, .. } => Some(*until),
            _ => None,
        }
    }

    pub fn shifts(&self) -> Option<&Shifts> {
        match self {
            DragState::Dragging { shifts, .. }
            | DragState::DraggingSection { shifts, .. }
            | DragState::Incoming { shifts, .. } => Some(shifts),
            _ => None,
        }
    }

    pub fn tab_shift(&self, uid: &str) -> f32 {
        self.shifts().and_then(|s| s.tabs.get(uid).copied()).unwrap_or(0.0)
    }

    pub fn head_shift(&self, id: &str) -> f32 {
        self.shifts().and_then(|s| s.heads.get(id).copied()).unwrap_or(0.0)
    }

    pub fn head_dissolving(&self, id: &str) -> bool {
        self.shifts().is_some_and(|s| s.dissolve_heads.iter().any(|x| x == id))
    }

    pub fn block_shift(&self, id: &str) -> f32 {
        self.shifts().and_then(|s| s.blocks.get(id).copied()).unwrap_or(0.0)
    }
}
