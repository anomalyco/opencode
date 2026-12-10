//! Bounded undo/redo history and ⇧⌘T closed-tab membership restoration for Experimental › Tab
//! groups (`tabs::groups`).

use std::collections::HashMap;

use opencode_kernel::Slot;
use rune::Tx;

use super::{
    Color, Doc, LAYOUT, ManualGroup, Mode, Rename, TAB_GROUPS, canonicalize_now, effective_mode,
    model, reorder, state, state_mut, tab_key, update,
};
use crate::App;
use crate::tabs::undo_history::{UndoHistory, UndoSnapshot};
use crate::tabs::{ClosedGroup, Tab};

pub(super) static HISTORY: Slot<UndoHistory<Doc>> = Slot::new();

pub(super) fn active_manual_surface(s: &App) -> bool {
    matches!(s.nav_surface(), crate::tabs::actions::NavSurface::TabGroups)
        && effective_mode(s) == Mode::None
}

pub(super) fn prune_manual_meta(d: &mut Doc) {
    d.manual_groups = model::prune_empty(&d.manual_groups, &d.manual_assignments);
    d.collapsed.retain(|k, &mut v| match k.strip_prefix("manual:") {
        Some(id) => v && d.manual_groups.iter().any(|g| g.id == id),
        None => true,
    });
    d.group_order.retain(|k| match k.strip_prefix("manual:") {
        Some(id) => d.manual_groups.iter().any(|g| g.id == id),
        None => true,
    });
}

fn capture_snap(s: &App, created: bool) -> UndoSnapshot<Doc> {
    UndoSnapshot {
        doc: state(s).doc.clone(),
        order: s.tabs.iter().map(tab_key).collect(),
        at: *s.clock,
        created,
        toast: None,
    }
}

pub(super) fn push_undo(s: &mut App, created: bool) {
    let snap = capture_snap(s, created);
    s.kernel.slots.get_mut(&HISTORY).push(snap);
}

pub(super) fn clear_redo(s: &mut App) {
    if !s.kernel.slots.untracked(&HISTORY).stack(true).is_empty() {
        s.kernel.slots.get_mut(&HISTORY).clear_redo();
    }
}

pub(super) fn drop_noop_undo(s: &mut App) {
    let is_noop = s
        .kernel
        .slots
        .untracked(&HISTORY)
        .stack(false)
        .last()
        .is_some_and(|snap| resolve_target(s, snap).is_none());
    if is_noop {
        s.kernel.slots.get_mut(&HISTORY).pop_undo_if(|_| true);
    }
}

fn promotion_pairs(previous: &[String], next: &[String]) -> Vec<(String, String)> {
    if previous.len() != next.len() {
        return Vec::new();
    }
    previous
        .iter()
        .zip(next)
        .filter(|(p, n)| {
            p != n && (p.starts_with("draft:") || n.starts_with("draft:")) && !previous.contains(n)
        })
        .map(|(p, n)| (p.clone(), n.clone()))
        .collect()
}

fn apply_pairs(doc: &mut Doc, order: &mut [String], pairs: &[(String, String)]) {
    for (from, to) in pairs {
        if let Some(group_id) = doc.manual_assignments.remove(from) {
            doc.manual_assignments.insert(to.clone(), group_id);
        }
        for k in order.iter_mut() {
            if k == from {
                *k = to.clone();
            }
        }
    }
}

/// Rewrites draft↔session tab-key replacements across existing undo/redo snapshots so `⌘Z` still
/// preserves group membership even if other tabs open or close before undo runs.
pub(super) fn note_promotions(s: &mut App, previous: &[String], next: &[String]) {
    let pairs = promotion_pairs(previous, next);
    if pairs.is_empty() {
        return;
    }
    s.kernel.slots.get_mut(&HISTORY).for_each_mut(|snap| {
        apply_pairs(&mut snap.doc, &mut snap.order, &pairs);
    });
}

fn resolve_target(s: &App, snap: &UndoSnapshot<Doc>) -> Option<(Doc, Vec<String>)> {
    let open: Vec<String> = s.tabs.iter().map(tab_key).collect();
    let mut snap_doc = snap.doc.clone();
    let mut snap_order = snap.order.clone();
    let seen_pairs = promotion_pairs(&state(s).seen_tabs, &open);
    if !seen_pairs.is_empty() {
        apply_pairs(&mut snap_doc, &mut snap_order, &seen_pairs);
    }
    let snap_pairs = promotion_pairs(&snap_order, &open);
    if !snap_pairs.is_empty() {
        apply_pairs(&mut snap_doc, &mut snap_order, &snap_pairs);
    }
    if let Some(reconciled) = model::reconcile(&snap_order, &open, &snap_doc.manual_assignments) {
        snap_doc.manual_assignments = reconciled;
    } else {
        snap_doc.manual_assignments.retain(|k, _| open.contains(k));
    }
    prune_manual_meta(&mut snap_doc);

    let mut cur_doc = state(s).doc.clone();
    if !seen_pairs.is_empty() {
        let mut empty = Vec::new();
        apply_pairs(&mut cur_doc, &mut empty, &seen_pairs);
    }
    cur_doc.manual_assignments.retain(|k, _| open.contains(k));
    prune_manual_meta(&mut cur_doc);
    let cur_manual_order: Vec<String> =
        cur_doc.group_order.iter().filter(|k| k.starts_with("manual:")).cloned().collect();
    cur_doc.group_order.retain(|k| !k.starts_with("manual:"));
    cur_doc.group_order.extend(cur_manual_order);

    let mut doc = cur_doc.clone();
    doc.mode = Mode::None;
    doc.manual_groups = snap_doc.manual_groups;
    doc.manual_assignments = snap_doc.manual_assignments;
    doc.collapsed.retain(|k, _| !k.starts_with("manual:"));
    for (k, v) in snap_doc.collapsed {
        if k.starts_with("manual:") {
            doc.collapsed.insert(k, v);
        }
    }
    doc.group_order.retain(|k| !k.starts_with("manual:"));
    doc.group_order.extend(snap_doc.group_order.into_iter().filter(|k| k.starts_with("manual:")));
    prune_manual_meta(&mut doc);

    let rank: HashMap<&str, usize> =
        snap_order.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
    let mut sorted = open.clone();
    sorted.sort_by_key(|k| rank.get(k.as_str()).copied().unwrap_or(usize::MAX));
    let target_order = if !doc.manual_groups.is_empty() {
        model::canonical_order(&sorted, &doc.manual_assignments)
    } else {
        sorted
    };

    if (&doc.manual_groups, &doc.manual_assignments, &doc.collapsed, &doc.group_order)
        == (&cur_doc.manual_groups, &cur_doc.manual_assignments, &cur_doc.collapsed, &cur_doc.group_order)
        && target_order == open
    {
        None
    } else {
        Some((doc, target_order))
    }
}

pub fn undo_at(s: &App, redo: bool) -> Option<f64> {
    if !active_manual_surface(s) {
        return None;
    }
    s.kernel
        .slots
        .get(&HISTORY)
        .stack(redo)
        .iter()
        .rev()
        .find(|snap| resolve_target(s, snap).is_some())
        .map(|snap| snap.at)
}

pub fn run_undo(s: &mut App, redo: bool, tx: &mut Tx) -> bool {
    if !active_manual_surface(s) {
        return false;
    }
    let open_now: Vec<String> = s.tabs.iter().map(tab_key).collect();
    let prev_seen = s.kernel.slots.untracked(&TAB_GROUPS).seen_tabs.clone();
    if prev_seen != open_now {
        if let Some(assignments) =
            model::reconcile(&prev_seen, &open_now, &s.kernel.slots.untracked(&TAB_GROUPS).doc.manual_assignments)
        {
            update(s, |d| {
                d.manual_assignments = assignments;
                prune_manual_meta(d);
            });
        }
        note_promotions(s, &prev_seen, &open_now);
        state_mut(s).seen_tabs = open_now;
    }
    let current = capture_snap(s, false);
    while let Some(snap) = s.kernel.slots.get_mut(&HISTORY).pop(redo) {
        let Some((doc, target_order)) = resolve_target(s, &snap) else {
            continue;
        };
        s.kernel
            .slots
            .get_mut(&HISTORY)
            .record_opposite(redo, UndoSnapshot { created: snap.created, ..current });
        if !matches!(state(s).rename, Rename::Idle) {
            state_mut(s).rename = Rename::Idle;
            tx.blur();
        }
        update(s, |d| *d = doc);
        reorder(s, &target_order);
        let keys: Vec<String> = s.tabs.iter().map(tab_key).collect();
        state_mut(s).seen_tabs = keys;
        s.kernel.slots.untracked(&LAYOUT).seen_tabs_ver.set(Some(rune::Tracked::version(&s.tabs)));
        if *s.appearance_state.reduced_motion {
            tx.instant();
        } else {
            tx.animated();
        }
        let title = if snap.created && !redo {
            opencode_i18n::t!("rune.undo.groupUndone")
        } else {
            opencode_i18n::t!("rune.undo.groupRestored")
        };
        crate::status_toast::say(s, title, "");
        return true;
    }
    false
}

pub fn closed_membership(s: &App, tab: &Tab) -> Option<ClosedGroup> {
    if !active_manual_surface(s) {
        return None;
    }
    let doc = &state(s).doc;
    let key = tab_key(tab);
    let id = doc.manual_assignments.get(&key)?;
    let g = doc.manual_groups.iter().find(|g| g.id == *id)?;
    let member_index = s
        .tabs
        .iter()
        .map(tab_key)
        .filter(|k| doc.manual_assignments.get(k) == Some(id))
        .position(|k| k == key)
        .unwrap_or(0);
    Some(ClosedGroup::ManualGroup {
        id: g.id.clone(),
        name: g.name.clone(),
        color: g.color.name(),
        member_index,
    })
}

pub fn on_tab_closed(s: &mut App, tab: &Tab) {
    if !s.settings.tab_groups() {
        return;
    }
    let key = tab_key(tab);
    if s.kernel.slots.untracked(&TAB_GROUPS).doc.manual_assignments.contains_key(&key) {
        update(s, |d| {
            d.manual_assignments.remove(&key);
            prune_manual_meta(d);
        });
    }
    state_mut(s).seen_tabs = s.tabs.iter().map(tab_key).collect();
    s.kernel.slots.untracked(&LAYOUT).seen_tabs_ver.set(Some(rune::Tracked::version(&s.tabs)));
}

pub fn reopen_tab_index(s: &App, group_id: &str, member_index: usize, fallback_index: usize) -> usize {
    if !active_manual_surface(s) {
        return fallback_index.min(s.tabs.len());
    }
    let doc = &state(s).doc;
    let open_indices: Vec<usize> = s
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, t)| doc.manual_assignments.get(&tab_key(t)).map(String::as_str) == Some(group_id))
        .map(|(i, _)| i)
        .collect();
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

pub fn restore_closed(
    s: &mut App,
    tab: &Tab,
    id: &str,
    name: &str,
    color: &str,
    member_index: usize,
    activate: bool,
) {
    if !active_manual_surface(s) {
        return;
    }
    clear_redo(s);
    let key = tab_key(tab);
    update(s, |d| {
        if !d.manual_groups.iter().any(|g| g.id == id) {
            d.manual_groups.push(ManualGroup {
                id: id.to_owned(),
                name: name.to_owned(),
                color: Color::parse(Some(color)).unwrap_or_else(|| model::next_manual_color(&d.manual_groups)),
            });
        }
        d.manual_assignments.insert(key.clone(), id.to_owned());
        if activate {
            d.collapsed.insert(format!("manual:{id}"), false);
        }
        prune_manual_meta(d);
    });
    let peer_indices: Vec<usize> = s
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            let k = tab_key(t);
            k != key && state(s).doc.manual_assignments.get(&k).map(String::as_str) == Some(id)
        })
        .map(|(i, _)| i)
        .collect();
    if !peer_indices.is_empty()
        && let Some(cur) = s.tabs.iter().position(|t| tab_key(t) == key)
    {
        let target_before = peer_indices.get(member_index).copied();
        let already_placed = match target_before {
            Some(next_peer) => cur + 1 == next_peer,
            None => peer_indices.last().is_some_and(|&last_peer| cur == last_peer + 1),
        };
        if !already_placed {
            let moved = s.tabs.remove(cur);
            let adj_peers: Vec<usize> = peer_indices.into_iter().map(|i| if i > cur { i - 1 } else { i }).collect();
            let dest = if member_index == 0 {
                adj_peers[0]
            } else if let Some(&prev) = adj_peers.get(member_index - 1) {
                (prev + 1).min(s.tabs.len())
            } else {
                (adj_peers.last().copied().unwrap_or(0) + 1).min(s.tabs.len())
            };
            s.tabs.insert(dest, moved);
            s.save_tabs();
        }
    }
    canonicalize_now(s);
    state_mut(s).seen_tabs = s.tabs.iter().map(tab_key).collect();
    s.kernel.slots.untracked(&LAYOUT).seen_tabs_ver.set(Some(rune::Tracked::version(&s.tabs)));
}