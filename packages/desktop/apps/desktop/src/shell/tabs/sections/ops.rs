//! What a person does to sections and the selected tabs: gather them, move them (tabs anywhere in
//! the list, sections anywhere among its tabs), fold, rename, remove a section (Undo puts it
//! back), and close, archive or delete several tabs at once.

use std::time::Duration;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use rune::{Drag, Phase, PointerButton, Tx};
use rune_kit::shell::{TabTearMove, TabTearOut};

use super::model::{self, Doc, Drop, Item, Section};
use super::{FIELD, LIVE, SCROLL_KEY, arrange_tabs, drag, items_window_box, listed_uids, naming, select, shown, state, state_mut, sync_seen, update, visible_uids};
use crate::App;
use crate::tabs::undo_history::UndoSnapshot;
use crate::tabs::{ClosedGroup, Tab};

pub fn clear_selection(s: &mut App) {
    if !state(s).selection.is_empty() {
        state_mut(s).selection.step(select::Event::Clear);
    }
}

/// `uids` in the order the sidebar lists them.
fn in_list_order(s: &App, uids: &[String]) -> Vec<String> {
    listed_uids(s).into_iter().filter(|u| uids.contains(u)).collect()
}

pub(crate) fn shown_items(s: &App) -> Vec<Item> {
    let order: Vec<String> = shown(s).into_iter().map(|(_, u)| u).collect();
    grouped(s, model::items(&state(s).doc, &order))
}

fn canonical_items(s: &App) -> Vec<Item> {
    grouped(s, model::items(&state(s).doc, &super::unpinned_uids(s)))
}

/// `items` with Group by Project's groups, when it's on.
fn grouped(s: &App, mut items: Vec<Item>) -> Vec<Item> {
    model::regroup(&mut items, &super::grouping(s));
    items
}

pub fn naming_step(s: &mut App, event: naming::Event<'_>, tx: &mut Tx) {
    match state_mut(s).naming.step(event) {
        naming::Effect::None => {}
        naming::Effect::Focus => tx.focus(FIELD, false),
        naming::Effect::Save { section, name, created } => {
            tx.animated();
            let next = state(s).doc.unique_name(name.trim(), &section);
            let changed = state(s).doc.get(&section).is_some_and(|sec| sec.name != next);
            if changed && !created {
                let before = capture_snapshot(s, false, None);
                state_mut(s).history.push(before);
            }
            if changed {
                update(s, |d| {
                    if let Some(sec) = d.get_mut(&section) {
                        sec.name = next;
                    }
                });
            }
        }
    }
}

/// The name the titles of `uids` plainly share, if any.
fn shared_name(s: &App, uids: &[String]) -> Option<String> {
    let titles: Vec<String> = uids.iter().filter_map(|u| s.tab(u)).map(|t| crate::view::tab_strip::face(s, t).title.clone()).collect();
    naming::suggest(&titles.iter().map(String::as_str).collect::<Vec<_>>())
}

fn capture_snapshot(s: &App, created: bool, toast: Option<u64>) -> UndoSnapshot<Doc> {
    UndoSnapshot {
        doc: state(s).doc.clone(),
        order: s.tabs.iter().map(Tab::uid).collect(),
        at: *s.clock,
        created,
        toast,
    }
}

/// A new section of `uids` in place where the first of them stands, its name field open on the
/// name their titles share, or empty (an empty ⏎ keeps "New section").
pub fn create(s: &mut App, uids: &[String], tx: &mut Tx) {
    let uids = in_list_order(s, uids);
    if uids.is_empty() {
        return;
    }
    let before = capture_snapshot(s, true, None);
    state_mut(s).history.push(before);
    let guess = shared_name(s, &uids);
    let id = crate::windows::store::new_id();
    let name = state(s).doc.unique_name(guess.as_deref().unwrap_or(t!("rune.sections.new")), &id);
    let section = Section { id: id.clone(), name: name.clone(), collapsed: false, members: Vec::new(), ..Section::default() };
    rearrange(s, |items| model::gather(items, &uids, section));
    clear_selection(s);
    let text = if guess.is_some() { name.as_str() } else { "" };
    naming_step(s, naming::Event::Start { section: &id, text, before: &name, created: true }, tx);
}

/// Rename section `id` in place.
pub fn start_rename(s: &mut App, id: &str, tx: &mut Tx) {
    let Some(sec) = state(s).doc.get(id).cloned() else { return };
    naming_step(s, naming::Event::Start { section: id, text: &sec.name, before: &sec.name, created: false }, tx);
}

/// `uids` to the end of section `id`. A section none of whose tabs are open isn't listed, so it
/// comes back at the end of the list to take them.
pub fn move_to(s: &mut App, uids: &[String], id: &str) {
    let uids = in_list_order(s, uids);
    let hidden = state(s).doc.get(id).map(|sec| Section { members: Vec::new(), ..sec.clone() });
    rearrange_undoable(s, false, |items| {
        if let Some(sec) = hidden
            && !items.iter().any(|it| it.is_section(id))
        {
            items.push(Item::Section(sec));
        }
        model::land(items, &uids, &Drop::Into { id: id.to_owned(), prepend: false });
    });
    clear_selection(s);
}

/// `uids` out of their sections, each just below the one it left.
pub fn ungroup(s: &mut App, uids: &[String]) {
    rearrange_undoable(s, false, |items| model::ungroup(items, uids));
    clear_selection(s);
}

fn full_tab_order(s: &App, unpinned_order: Vec<String>) -> Vec<String> {
    let mut full: Vec<String> = s.tabs.iter().filter(|t| crate::tabs::pins::holds(s, t)).map(Tab::uid).collect();
    full.extend(unpinned_order);
    full
}

/// The list's top level changed by `f` over all open unpinned tabs (preserving `coming` and
/// hidden-server tabs), then saved: the sections, and the tabs in canonical order (keeping pinned
/// tabs ahead in their relative order).
fn rearrange(s: &mut App, f: impl FnOnce(&mut Vec<Item>)) {
    rearrange_dropping(s, None, f);
}

/// [`rearrange`], section `dropped` gone for good, its closed sessions too.
fn rearrange_dropping(s: &mut App, dropped: Option<&str>, f: impl FnOnce(&mut Vec<Item>)) {
    let listed = super::unpinned_uids(s);
    let mut items = grouped(s, model::items(&state(s).doc, &listed));
    f(&mut items);
    let (mut doc, unpinned_order) = model::split(items);
    model::keep_unlisted(&mut doc, &state(s).doc, &listed, dropped);
    let full = full_tab_order(s, unpinned_order);
    update(s, |d| *d = doc);
    arrange_tabs(s, &full, true);
}

fn rearrange_undoable(s: &mut App, created: bool, f: impl FnOnce(&mut Vec<Item>)) {
    let before = capture_snapshot(s, created, None);
    rearrange(s, f);
    let order_same =
        s.tabs.len() == before.order.len() && s.tabs.iter().zip(&before.order).all(|(t, u)| t.uid_eq(u));
    if state(s).doc != before.doc || !order_same {
        state_mut(s).history.push(before);
    }
}

pub fn toggle(s: &mut App, id: &str, tx: &mut Tx) {
    if model::is_group(id) {
        tx.animated();
        let folded = &mut state_mut(s).folded;
        match folded.iter().position(|f| f == id) {
            Some(at) => {
                folded.remove(at);
            }
            None => folded.push(id.to_owned()),
        }
        update(s, |_| {});
    } else if state(s).doc.get(id).is_some() {
        tx.animated();
        state_mut(s).history.clear_redo();
        update(s, |d| {
            if let Some(sec) = d.get_mut(id) {
                sec.collapsed = !sec.collapsed;
            }
        });
    } else {
        return;
    }
    if let Some(shown) = visible_uids(s) {
        state_mut(s).selection.step(select::Event::Retain(&shown));
    }
}

/// Section `id` goes, its tabs left where they are, none closed: only its header fades. The
/// toast's Undo (or ⌘Z) puts it back.
pub fn remove_section(s: &mut App, id: &str, tx: &mut Tx) {
    let before = state(s).doc.clone();
    if before.get(id).is_none() {
        return;
    }
    let mut snap = capture_snapshot(s, false, None);
    tx.animated();
    naming_step(s, naming::Event::Gone(id), tx);
    rearrange_dropping(s, Some(id), |items| model::dissolve(items, id));
    snap.toast = crate::undo::offer_tracked(s, t!("rune.sections.removed"), crate::undo::Undoable::Sections(Box::new(before)));
    state_mut(s).history.push(snap);
}

/// A press on section `id`'s header (its click): it folds, unless it ended a drag.
pub fn header_press(s: &mut App, id: &str, tx: &mut Tx) {
    if drag::step(&mut state_mut(s).drag, drag::Event::Press(Some(id.to_owned()))) == drag::Effect::Click {
        toggle(s, id, tx);
    }
}

fn move_or_up_event(s: &App, d: &Drag, now: f64, reduced_motion: bool, section: bool, tx: &mut Tx) -> drag::Event {
    match d.phase {
        Phase::Move => {
            let active = if section {
                matches!(state(s).drag, drag::DragState::DraggingSection { .. })
            } else {
                matches!(state(s).drag, drag::DragState::Dragging { .. })
            };
            if active { auto_scroll(s, d, tx); }
            let (dy, scroll_y, viewport) = (d.dy, scroll_offset(s), viewport_bounds(s));
            if section {
                drag::Event::MoveSection { dy, scroll_y, viewport, reduced_motion }
            } else {
                drag::Event::Move { dy, scroll_y, viewport, reduced_motion }
            }
        }
        Phase::Up if d.cancelled() => {
            reset_auto_scroll(s);
            drag::Event::Cancel { now, reduced_motion }
        }
        Phase::Up | Phase::Down => {
            reset_auto_scroll(s);
            drag::Event::Up { on_self: on_element(s, d), now, reduced_motion }
        }
    }
}

fn apply_drag_step(s: &mut App, event: drag::Event, was_active: bool, d: &Drag, tx: &mut Tx) {
    match drag::step(&mut state_mut(s).drag, event) {
        drag::Effect::None | drag::Effect::Click => {}
        drag::Effect::Redraw => {
            if !was_active && state(s).drag.is_active() { auto_scroll(s, d, tx); }
            tx.animated();
        }
        drag::Effect::Commit { uids, drop } => {
            tx.animated();
            land(s, &uids, &drop);
        }
        drag::Effect::Reorder { id, to } => {
            tx.animated();
            reorder_section(s, &id, to);
        }
    }
}

fn wake_if_landing(s: &App, tx: &mut Tx) {
    if let Some(until) = state(s).drag.land_due() { tx.wake_at(until); }
}

/// A drag on section `id`'s header: past 4 points it carries the section to another place.
pub fn header_drag(s: &mut App, id: &str, d: &mut Drag, tx: &mut Tx) {
    if tx.button() != PointerButton::Primary { return; }
    let (now, reduced_motion, was_active) = (tx.clock(), *s.appearance_state.reduced_motion, state(s).drag.is_active());
    let style = crate::view::sidebar::sections::look::section_style(s);
    let event = match d.phase {
        Phase::Down if in_end_slot(d) => drag::Event::Ignore,
        Phase::Down => {
            reset_auto_scroll(s);
            drag::Event::DownSection {
                id: id.to_owned(),
                items: shown_items(s),
                end: style,
                start_scroll: scroll_offset(s),
                touch: session_view::style::touch_controls(),
            }
        }
        Phase::Move | Phase::Up => move_or_up_event(s, d, now, reduced_motion, true, tx),
    };
    apply_drag_step(s, event, was_active, d, tx);
    wake_if_landing(s, tx);
}

/// Whether a header's press is on its end slot (Remove, under the pointer).
fn in_end_slot(d: &Drag) -> bool {
    let from_end = if opencode_i18n::direction() == opencode_i18n::Direction::Rtl { d.start_x } else { d.w - d.start_x };
    from_end <= 4.0 + 20.0
}

fn on_element(s: &App, d: &Drag) -> bool {
    let local = (0.0..=d.w).contains(&d.x) && (0.0..=d.h).contains(&d.y);
    let [sx, sy, sw, sh] = s.kernel.slots.untracked(&LIVE).scroll_rect.get();
    let wp = d.window_point();
    let in_scroll = sh <= 0.0 || ((sx..=sx + sw).contains(&wp[0]) && (sy..=sy + sh).contains(&wp[1]));
    local && in_scroll
}

fn scroll_offset(s: &App) -> f32 {
    s.kernel.slots.untracked(&LIVE).scroll_pos.get().offset[1]
}

pub(crate) fn viewport_bounds_from_items_y(s: &App, items_y: f32) -> Option<[f32; 2]> {
    let [_, sy, _, sh] = s.kernel.slots.untracked(&LIVE).scroll_rect.get();
    (sh > 0.0).then_some([sy - items_y, sy + sh - items_y])
}

pub(crate) fn viewport_bounds(s: &App) -> Option<[f32; 2]> {
    let [_, items_y, _, _] = items_window_box(s)?;
    viewport_bounds_from_items_y(s, items_y)
}

fn reset_auto_scroll(s: &App) {
    s.kernel.slots.untracked(&LIVE).last_auto_scroll_at.set(None);
}

/// Scrolls `sidebar-sections-scroll` smoothly when a dragged tab or section approaches or passes
/// the top or bottom edge of the viewport, scheduling 120 Hz drag repeats while held there.
fn auto_scroll(s: &App, d: &Drag, tx: &mut Tx) {
    const VELOCITY: f32 = 540.0;
    const TOLERANCE: f32 = 48.0;
    const FRAME: Duration = Duration::from_micros(8_333);
    // Past the last place the drag can land, enough list to clear the edge fade and a header.
    const ROOM: f32 = 48.0;

    let live = s.kernel.slots.untracked(&LIVE);
    let (at, [x, y, w, h]) = (live.scroll_pos.get(), live.scroll_rect.get());
    if h <= 0.0 || at.max[1] <= 0.0 {
        live.last_auto_scroll_at.set(None);
        return;
    }
    let p = d.window_point();
    if !(x - TOLERANCE..=x + w + TOLERANCE).contains(&p[0]) {
        live.last_auto_scroll_at.set(None);
        return;
    }
    let band = (h * 0.12).clamp(24.0, 44.0);
    let pos = p[1] - y;
    let [top, bottom] = state(s).drag.reach();
    let (above, below) = viewport_bounds(s).map_or((true, true), |[vt, vb]| (vt > top - ROOM, vb < bottom + ROOM));
    let rate = if pos <= band && at.offset[1] > 0.0 && above {
        -VELOCITY * ((band - pos) / band).clamp(0.0, 1.5)
    } else if pos >= h - band && at.offset[1] < at.max[1] && below {
        VELOCITY * ((pos - (h - band)) / band).clamp(0.0, 1.5)
    } else {
        0.0
    };
    if rate == 0.0 {
        live.last_auto_scroll_at.set(None);
        return;
    }
    let now = tx.clock();
    let dt = match live.last_auto_scroll_at.get() {
        Some(prev) if now <= prev => return,
        Some(prev) => (now - prev).clamp(1.0 / 240.0, 0.05) as f32,
        None => 1.0 / 120.0,
    };
    live.last_auto_scroll_at.set(Some(now));
    let to = (at.offset[1] + rate * dt).clamp(0.0, at.max[1]);
    if (to - at.offset[1]).abs() > 0.01 {
        let mut moved = at;
        moved.offset[1] = to;
        live.scroll_pos.set(moved);
        tx.scroll_to_instant(SCROLL_KEY, 0.0, to);
        tx.drag_repeat_after(FRAME);
    }
}

fn same_entry(a: &Item, b: &Item) -> bool {
    match (a, b) {
        (Item::Tab(u1), Item::Tab(u2)) => u1 == u2,
        (Item::Section(s1), Item::Section(s2)) => s1.id == s2.id,
        _ => false,
    }
}

/// Section `id` moved to index `to` among the shown list's top-level entries (`0..shown.len()`),
/// anchored against its shown neighbours so hidden-server or `coming` tabs are never displaced.
pub fn reorder_section(s: &mut App, id: &str, to: usize) {
    if model::is_group(id) {
        reorder_group(s, id, to);
        return;
    }
    let mut shown = shown_items(s);
    if shown.iter().any(|it| it.is_section(id)) {
        model::place_section(&mut shown, id, to);
        let Some(pos) = shown.iter().position(|it| it.is_section(id)) else { return };
        let after_neighbor = shown.get(pos + 1).cloned();
        let before_neighbor = pos.checked_sub(1).and_then(|p| shown.get(p)).cloned();
        rearrange_undoable(s, false, |items| {
            let Some(from) = items.iter().position(|it| it.is_section(id)) else { return };
            let sec = items.remove(from);
            let target = after_neighbor
                .as_ref()
                .and_then(|n| items.iter().position(|it| same_entry(it, n)))
                .or_else(|| {
                    before_neighbor
                        .as_ref()
                        .and_then(|n| items.iter().position(|it| same_entry(it, n)).map(|i| i + 1))
                })
                .unwrap_or_else(|| to.min(items.len()));
            items.insert(target.min(items.len()), sec);
        });
    } else {
        rearrange_undoable(s, false, |items| model::place_section(items, id, to));
    }
}

/// Project group `id` moved to index `to` among the shown list's top-level entries: the groups
/// keep that order (groups not shown, and the Recent sidebar's groups no tab is in, keep their
/// places), and the tabs follow.
fn reorder_group(s: &mut App, id: &str, to: usize) {
    let mut shown = shown_items(s);
    model::place_section(&mut shown, id, to);
    let mut moved = shown.iter().filter_map(|it| match it {
        Item::Section(sec) if model::is_group(&sec.id) => Some(sec.id.clone()),
        _ => None,
    });
    let order: Vec<String> = super::grouping(s)
        .groups
        .into_iter()
        .map(|(g, _)| if shown.iter().any(|it| it.is_section(&g)) { moved.next().unwrap_or(g) } else { g })
        .collect();
    state_mut(s).group_order = model::merged_order(&state(s).group_order, &order);
    rearrange(s, |_| {});
}

/// Undo on a removed section's toast: the sections as they were, less tabs closed or pinned since.
pub fn put_back(s: &mut App, mut doc: Doc, toast: u64) {
    state_mut(s).history.forget_toast(toast);
    state_mut(s).history.clear_redo();
    let open = super::unpinned_uids(s);
    doc.retain_open(&open);
    update(s, |d| *d = doc);
    rearrange(s, |_| {});
    sync_seen(s);
}

fn resolve_undo_target(s: &App, snap: &UndoSnapshot<Doc>) -> Option<(Doc, Vec<String>)> {
    let mut unpinned = super::unpinned_uids(s);
    let mut doc = snap.doc.clone();
    doc.retain_open(&unpinned);
    let rank: std::collections::HashMap<&str, usize> =
        snap.order.iter().enumerate().map(|(i, u)| (u.as_str(), i)).collect();
    unpinned.sort_by_key(|u| rank.get(u.as_str()).copied().unwrap_or(usize::MAX));
    let (canonical_doc, unpinned_order) = model::split(grouped(s, model::items(&doc, &unpinned)));
    let full = full_tab_order(s, unpinned_order);
    let order_same =
        s.tabs.len() == full.len() && s.tabs.iter().zip(&full).all(|(t, u)| t.uid_eq(u));
    if canonical_doc == model::split(canonical_items(s)).0 && order_same {
        None
    } else {
        let mut target = canonical_doc;
        model::keep_unlisted(&mut target, &doc, &unpinned, None);
        Some((target, full))
    }
}

/// Clock timestamp of the newest non-noop undoable (or redoable) section edit while active.
pub fn undo_at(s: &App, redo: bool) -> Option<f64> {
    if !super::on(s) {
        return None;
    }
    state(s)
        .history
        .stack(redo)
        .iter()
        .rev()
        .find(|snap| resolve_undo_target(s, snap).is_some())
        .map(|snap| snap.at)
}

/// Runs ⌘Z (`redo = false`) or ⇧⌘Z (`redo = true`) on the sidebar section undo stack.
pub fn run_undo(s: &mut App, redo: bool, tx: &mut Tx) -> bool {
    if !super::on(s) {
        return false;
    }
    let current = capture_snapshot(s, false, None);
    while let Some(snap) = state_mut(s).history.pop(redo) {
        let Some((target_doc, target_order)) = resolve_undo_target(s, &snap) else {
            if let Some(toast) = snap.toast {
                crate::undo::dismiss_offer(s, toast);
            }
            continue;
        };
        state_mut(s).history.record_opposite(redo, UndoSnapshot { created: snap.created, ..current });
        if state(s).naming.editing().is_some() {
            state_mut(s).naming = naming::Naming::Idle;
            tx.blur();
        }
        clear_selection(s);
        if let Some(toast) = snap.toast {
            crate::undo::dismiss_offer(s, toast);
        }
        update(s, |d| *d = target_doc);
        arrange_tabs(s, &target_order, true);
        sync_seen(s);
        if *s.appearance_state.reduced_motion {
            tx.instant();
        } else {
            tx.animated();
        }
        let title = if snap.created && !redo {
            t!("rune.undo.sectionUndone")
        } else {
            t!("rune.undo.sectionRestored")
        };
        crate::status_toast::say(s, title, "");
        return true;
    }
    false
}

/// Captures tab `uid`'s section membership immediately before closing it while sections are active.
pub fn closed_membership(s: &App, uid: &str) -> Option<ClosedGroup> {
    if !super::on(s) || s.tab(uid).is_some_and(|t| crate::tabs::pins::holds(s, t)) {
        return None;
    }
    let sec = state(s).doc.section_of(uid)?;
    let member_index = sec.members.iter().position(|m| m == uid)?;
    Some(ClosedGroup { id: sec.id.clone(), name: sec.name.clone(), member_index, collapsed: sec.collapsed })
}

/// Pulls closed draft `tab` out of its section immediately; a session stays in its.
pub fn on_tab_closed(s: &mut App, tab: &Tab) {
    let uid = tab.uid();
    if !model::lasting(&uid) && s.kernel.slots.untracked(&super::SECTIONS).doc.section_of(&uid).is_some() {
        let gone = [uid];
        update(s, |d| d.pull(&gone));
    }
    sync_seen(s);
}

/// Computes where a reopened section member should be inserted in `s.tabs` so an existing section
/// stays at its current position instead of jumping back to a stale `fallback_index`.
pub fn reopen_tab_index(s: &App, section_id: &str, member_index: usize, fallback_index: usize) -> usize {
    if !super::on(s) {
        return fallback_index.min(s.tabs.len());
    }
    let Some(sec) = state(s).doc.get(section_id) else {
        return fallback_index.min(s.tabs.len());
    };
    let open_indices: Vec<usize> = sec.members.iter().filter_map(|m| s.tab_at(m)).collect();
    if open_indices.is_empty() {
        return fallback_index.min(s.tabs.len());
    }
    if member_index == 0 {
        open_indices[0]
    } else if let Some(&prev) = open_indices.get(member_index - 1) {
        (prev + 1).min(s.tabs.len())
    } else {
        (open_indices.last().copied().unwrap_or(0) + 1).min(s.tabs.len())
    }
}

/// Restores reopened tab `uid` back into its original sidebar section (or recreates a 1-tab
/// section that dissolved when its last tab closed), persisting both `sidebar.sections` and tabs.
pub fn restore_closed(s: &mut App, uid: &str, group: &ClosedGroup, activate: bool) {
    if !super::on(s) {
        return;
    }
    state_mut(s).history.clear_redo();
    let uid_owned = uid.to_owned();
    update(s, |d| {
        d.pull(std::slice::from_ref(&uid_owned));
        if let Some(sec) = d.get_mut(&group.id) {
            let at = group.member_index.min(sec.members.len());
            sec.members.insert(at, uid_owned.clone());
            if activate {
                sec.collapsed = false;
            }
        } else {
            let unique = d.unique_name(&group.name, &group.id);
            d.sections.push(Section {
                id: group.id.clone(),
                name: unique,
                collapsed: group.collapsed && !activate,
                members: vec![uid_owned.clone()],
                ..Section::default()
            });
        }
    });
    rearrange(s, |_| {});
    sync_seen(s);
}

pub fn close_tabs(s: &mut App, uids: &[String], tx: &mut Tx) {
    clear_selection(s);
    s.close_tabs_bulk(uids, tx);
}

/// The sessions behind `uids` (drafts have none): server and id.
fn sessions_of(s: &App, uids: &[String]) -> Vec<(ServerKey, String)> {
    uids.iter().filter_map(|u| s.tab(u)).filter(|t| !t.is_draft()).map(|t| (t.server.clone(), t.id.clone())).collect()
}

pub fn session_count(s: &App, uids: &[String]) -> usize {
    sessions_of(s, uids).len()
}

/// Delete each session, once confirmed: they and their subagents leave the list and open tabs at
/// once and one toast offers them all back; the deletes go only when it does (`session_menu::delete`).
pub fn delete(s: &mut App, uids: &[String], tx: &mut Tx) {
    clear_selection(s);
    let targets = sessions_of(s, uids);
    s.delete_sessions_bulk(targets, tx);
}

/// Opens `uid` when it isn't already the active visible page (including leaving Settings when
/// clicking the previously active tab); pointer clicks on the active tab still hand focus on.
fn open_tab(s: &mut App, uid: &str, tx: &mut Tx) {
    if s.settings_open() || s.current_tab().as_deref() != Some(uid) {
        s.select_tab_from_tablist(uid, tx);
    } else if !tx.by_keys() {
        let can_compose = {
            let ro: &App = s;
            ro.active_session_id().is_none_or(|id| crate::launch::saved::page_tab::root_of(ro, id) == id)
        };
        s.focus_opened_entry(can_compose, false, tx);
    }
}

/// A press on tab `uid` (its click): ⌘ toggles it in the selection, ⇧ takes the run to it, a
/// plain click opens it and drops the selection.
pub fn press(s: &mut App, uid: &str, tx: &mut Tx) {
    if drag::step(&mut state_mut(s).drag, drag::Event::Press(Some(uid.to_owned()))) != drag::Effect::Click {
        return;
    }
    tx.instant();
    let mods = tx.mods();
    if mods.shift {
        let order = visible_uids(s).unwrap_or_default();
        let from = s.current_tab();
        state_mut(s).selection.step(select::Event::Range { to: uid, order: &order, from: from.as_deref() });
        return;
    }
    if mods.cmd {
        state_mut(s).selection.step(select::Event::Toggle(uid));
        crate::tab_hints::picked(s, tx);
        return;
    }
    clear_selection(s);
    open_tab(s, uid, tx);
}

/// A drag on tab `uid` (at `index` in the window's tabs).
pub fn tab_drag(s: &mut App, uid: &str, index: usize, d: &mut Drag, tx: &mut Tx) {
    if tx.button() != PointerButton::Primary {
        return;
    }
    let index = s.tab_at(uid).unwrap_or(index);
    let now = tx.clock();
    let reduced_motion = *s.appearance_state.reduced_motion;
    if d.phase == Phase::Down {
        reset_auto_scroll(s);
        let mods = tx.mods();
        if mods.cmd || mods.shift {
            drag::step(&mut state_mut(s).drag, drag::Event::Ignore);
            return;
        }
        cancel_tab_tear(s);
        if matches!(state(s).drag, drag::DragState::Ignoring) {
            state_mut(s).drag = drag::DragState::Idle;
        }
        let picked = state(s).selection.contains(uid);
        if !picked {
            if !state(s).selection.is_empty() {
                tx.instant();
            }
            clear_selection(s);
            if !session_view::style::touch_controls() {
                open_tab(s, uid, tx);
            }
        }
    } else if matches!(state(s).drag, drag::DragState::Ignoring) {
        drag::step(
            &mut state_mut(s).drag,
            if d.phase == Phase::Up {
                drag::Event::Up { on_self: false, now, reduced_motion }
            } else {
                drag::Event::Move { dy: 0.0, scroll_y: 0.0, viewport: None, reduced_motion }
            },
        );
        return;
    }
    if !state(s).drag.multi_dragging() && handle_tab_tear(s, uid, index, d, tx) {
        if d.phase == Phase::Up {
            reset_auto_scroll(s);
            state_mut(s).drag = if !d.cancelled() && on_element(s, d) {
                drag::DragState::Dropped { source: uid.to_owned(), settling: None, until: now }
            } else {
                drag::DragState::Idle
            };
            wake_if_landing(s, tx);
        } else if torn_out(s) && drag::step(&mut state_mut(s).drag, drag::Event::Park) == drag::Effect::Redraw {
            reset_auto_scroll(s);
            tx.animated();
        }
        return;
    }
    let pending_horizontal_tap = d.phase == Phase::Up
        && !d.cancelled()
        && matches!(&state(s).drag, drag::DragState::Pending { spec, .. } if spec.lead == uid)
        && on_element(s, d)
        && d.dx.abs() > 4.0;
    let was_active = state(s).drag.is_active();
    let event = match d.phase {
        Phase::Down => {
            let sel = state(s).selection.uids().to_vec();
            let picked = sel.iter().any(|u| u == uid);
            let uids = if picked && sel.len() > 1 { in_list_order(s, &sel) } else { vec![uid.to_owned()] };
            let items = shown_items(s);
            let end = crate::view::sidebar::sections::look::section_style(s);
            let grab_y = model::measure(&items, end).tab(uid).map_or(d.start_y, |r| r.pill[0] + d.start_y);
            drag::Event::Down {
                spec: drag::TabDragSpec { lead: uid.to_owned(), uids, items, end, grab_y, start_scroll: scroll_offset(s), grouping: std::rc::Rc::new(super::grouping(s)) },
                touch: session_view::style::touch_controls(),
            }
        }
        Phase::Move | Phase::Up => move_or_up_event(s, d, now, reduced_motion, false, tx),
    };
    apply_drag_step(s, event, was_active, d, tx);
    if pending_horizontal_tap {
        tx.instant();
        clear_selection(s);
        open_tab(s, uid, tx);
        state_mut(s).drag = drag::DragState::Dropped { source: uid.to_owned(), settling: None, until: now };
    }
    wake_if_landing(s, tx);
}

/// Horizontal detach/reattach distances outside the sidebar (matching `TabStrip`'s 48 / 24 pt
/// `TearOutSpec` deadband so pointer tremor does not toggle the torn preview window).
const TEAR_DETACH_DX: f32 = 48.0;
const TEAR_REATTACH_DX: f32 = 24.0;

pub(crate) fn torn_out(s: &App) -> bool {
    s.kernel.slots.untracked(&LIVE).tearing.get()
}

fn tear_distance(s: &App, d: &Drag) -> f32 {
    let [sx, _, sw, sh] = s.kernel.slots.untracked(&LIVE).scroll_rect.get();
    if sw > 0.0 && sh > 0.0 {
        let px = d.window_point()[0];
        (sx - px).max(px - (sx + sw)).max(0.0)
    } else {
        d.dx.abs()
    }
}

/// Clears a stale horizontal tear-out (putting a torn-out preview window back).
pub(super) fn cancel_tab_tear(s: &mut App) {
    if torn_out(s) {
        s.kernel.slots.untracked(&LIVE).tearing.set(false);
        s.tear_back();
    }
}

/// A tab dragged sideways out of the list tears out into its own window, as the vertical strip's.
fn handle_tab_tear(s: &mut App, uid: &str, tab_index: usize, d: &Drag, tx: &mut Tx) -> bool {
    if !s.can_tear() {
        cancel_tab_tear(s);
        return false;
    }
    let was_tearing = torn_out(s);
    let dist = tear_distance(s, d);
    let now_tearing = if was_tearing { dist > TEAR_REATTACH_DX } else { dist >= TEAR_DETACH_DX };
    match d.phase {
        Phase::Down if was_tearing => {
            cancel_tab_tear(s);
            false
        }
        Phase::Move if now_tearing || was_tearing => {
            s.kernel.slots.untracked(&LIVE).tearing.set(now_tearing);
            let mv = TabTearMove { id: uid.to_owned(), index: tab_index, torn: now_tearing, grab: [16.0, 14.0], window_point: d.window_point(), screen_point: d.screen_point() };
            s.tear_move(mv, tx);
            true
        }
        Phase::Up if was_tearing => {
            s.kernel.slots.untracked(&LIVE).tearing.set(false);
            if d.cancelled() {
                s.tear_back();
            } else {
                let out = TabTearOut { id: uid.to_owned(), index: tab_index, offset: [d.dx, d.dy], window_point: Some(d.window_point()), screen_point: d.screen_point() };
                s.tear_release(out, tx);
            }
            true
        }
        _ => false,
    }
}

/// `uids` land at `drop`: in a section, or anywhere in the list out of one.
pub fn land(s: &mut App, uids: &[String], drop: &Drop) {
    rearrange_undoable(s, false, |items| model::land(items, uids, drop));
    if let Some(shown) = visible_uids(s) {
        state_mut(s).selection.step(select::Event::Retain(&shown));
    }
}
