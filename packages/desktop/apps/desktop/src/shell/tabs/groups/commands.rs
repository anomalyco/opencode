//! Group edits, context menu commands, and drag and rename interactions.

use rune::Tx;
use rune_kit::shell::{TabTearMove, TabTearOut};

use super::history::{self, push_undo};
use super::{
    Color, ManualGroup, Mode, Rename, RenameEffect, RenameEvent, canonicalize_now, drag,
    effective_mode, groups_for, layout, model, on, remember_auto, reorder, state, state_mut,
    tab_key, tab_keys, untracked, update,
};
use crate::App;
use crate::tabs::Tab;

/// Horizontal tear-out threshold out of a vertical strip (`tab_strip.rs:105`: 48 pt).
const TEAR_DX: f32 = 48.0;

pub fn torn_out(s: &App) -> bool {
    layout(s).tearing.get()
}

/// Clears any stale horizontal tear-out flag (and restores a torn-out preview window) when a
/// fresh press begins or the window loses focus.
pub fn cancel_tab_tear(s: &mut App) {
    if torn_out(s) {
        layout(s).tearing.set(false);
        s.tear_back();
    }
}

pub fn toggle_collapsed(s: &mut App, key: &str) {
    history::clear_redo(s);
    update(s, |d| {
        if let Some(v) = d.collapsed.get_mut(key) {
            *v = !*v;
        } else {
            d.collapsed.insert(key.to_owned(), true);
        }
        history::prune_manual_meta(d);
    });
}

fn record_group_edit(s: &mut App, key: &str) {
    if effective_mode(s) == Mode::None && key.starts_with("manual:") {
        push_undo(s, false);
    } else {
        history::clear_redo(s);
    }
}

pub fn rename(s: &mut App, key: &str, name: String) {
    if state(s).rename.editing(key).is_none() {
        let differs = match key.strip_prefix("manual:") {
            Some(id) => state(s).doc.manual_groups.iter().any(|g| g.id == id && g.name != name),
            None => state(s).doc.overrides.get(key).and_then(|o| o.name.as_deref()) != Some(name.as_str()),
        };
        if differs { record_group_edit(s, key); }
    }
    update(s, |d| match key.strip_prefix("manual:") {
        Some(id) => d.manual_groups.iter_mut().filter(|g| g.id == id).for_each(|g| g.name = name.clone()),
        None => d.overrides.entry(key.to_owned()).or_default().name = Some(name),
    });
}

pub fn recolor(s: &mut App, key: &str, color: Color) {
    let differs = match key.strip_prefix("manual:") {
        Some(id) => state(s).doc.manual_groups.iter().any(|g| g.id == id && g.color != color),
        None => state(s).doc.overrides.get(key).and_then(|o| o.color) != Some(color),
    };
    if !differs { return; }
    record_group_edit(s, key);
    update(s, |d| match key.strip_prefix("manual:") {
        Some(id) => d.manual_groups.iter_mut().filter(|g| g.id == id).for_each(|g| g.color = color),
        None => d.overrides.entry(key.to_owned()).or_default().color = Some(color),
    });
}

fn unnamed(n: usize) -> String {
    opencode_i18n::t!("tabs.groups.unnamed", number = n)
}

pub fn create(s: &mut App, seed: Option<&str>) -> Option<String> {
    let uid = seed
        .map(str::to_owned)
        .or_else(|| s.current_tab())
        .or_else(|| s.tabs.iter().find(|t| s.tab_visible(t)).map(Tab::uid))?;
    let key = s.tab(&uid).map(tab_key)?;
    push_undo(s, true);
    let id = crate::windows::store::new_id();
    update(s, |d| {
        let color = model::next_manual_color(&d.manual_groups);
        let name = unnamed(model::next_manual_number(&d.manual_groups, &unnamed));
        d.mode = Mode::None;
        d.manual_groups.push(ManualGroup { id: id.clone(), name, color });
        d.manual_assignments.insert(key, id);
        history::prune_manual_meta(d);
    });
    canonicalize_now(s);
    Some(uid)
}

pub fn assign(s: &mut App, uid: &str, id: Option<&str>) {
    let Some(key) = s.tab(uid).map(tab_key) else { return };
    if state(s).doc.manual_assignments.get(&key).map(String::as_str) == id && state(s).doc.mode == Mode::None {
        return;
    }
    push_undo(s, false);
    update(s, |d| {
        d.mode = Mode::None;
        match id {
            Some(id) => {
                d.manual_assignments.insert(key, id.to_owned());
                d.collapsed.insert(format!("manual:{id}"), false);
            }
            None => _ = d.manual_assignments.remove(&key),
        }
        history::prune_manual_meta(d);
    });
    canonicalize_now(s);
}

pub fn ungroup(s: &mut App, id: &str) {
    if !state(s).doc.manual_groups.iter().any(|g| g.id == id) { return; }
    push_undo(s, false);
    update(s, |d| {
        d.manual_groups.retain(|g| g.id != id);
        d.manual_assignments.retain(|_, g| g != id);
        history::prune_manual_meta(d);
    });
}

pub fn close(s: &mut App, key: &str, tx: &mut Tx) {
    let Some(group) = groups_for(s).into_iter().flatten().find(|g| g.key == key) else { return };
    let uids: Vec<String> = match group.manual_id() {
        Some(id) => s.tabs.iter()
            .filter(|t| s.tab_visible(t) && state(s).doc.manual_assignments.get(&tab_key(t)).map(String::as_str) == Some(id))
            .map(Tab::uid).collect(),
        None => group.all.iter().filter_map(|&i| s.tabs.get(i).map(Tab::uid)).collect(),
    };
    s.close_tabs_bulk(&uids, tx);
}

pub fn set_mode(s: &mut App, mode: Mode) {
    if state(s).doc.mode != mode { history::clear_redo(s); }
    update(s, |d| d.mode = mode);
    if mode == Mode::None { canonicalize_now(s); } else { remember_auto(s); }
}

pub fn drag_step(s: &mut App, event: drag::Event, tx: &mut Tx) {
    match drag::step(&mut state_mut(s).drag, event) {
        drag::Effect::None | drag::Effect::Click | drag::Effect::SwallowClick => {}
        drag::Effect::Redraw { wake_after } => {
            tx.animated();
            if let Some(d) = wake_after { tx.wake_after(d); }
        }
        drag::Effect::Commit { blocks, intent } => {
            tx.animated();
            let all = tab_keys(s);
            let reveal_key: Option<&str> = match &intent {
                drag::Intent::JoinGroup { tab_key, .. } => Some(tab_key.as_str()),
                drag::Intent::CombineTabs { source_tab, .. } => Some(source_tab.as_str()),
                drag::Intent::PlaceTab { tab_key, target_manual_id: Some(mid), .. }
                    if state(s).doc.manual_assignments.get(tab_key).map(String::as_str) != Some(mid.as_str()) =>
                {
                    Some(tab_key.as_str())
                }
                _ => None,
            };
            let c = drag::commit(&all, &state(s).doc, &blocks, &intent, &crate::windows::store::new_id, &unnamed);
            let doc = &state(s).doc;
            let changed = c.manual_groups != doc.manual_groups || c.manual_assignments != doc.manual_assignments
                || c.group_order != doc.group_order || c.collapsed != doc.collapsed || c.tabs != all;
            if changed {
                if effective_mode(s) == Mode::None || c.mode == Mode::None {
                    let created = c.manual_groups.len() > state(s).doc.manual_groups.len();
                    push_undo(s, created);
                } else {
                    history::clear_redo(s);
                }
            }
            update(s, |d| {
                (d.mode, d.group_order, d.collapsed, d.manual_groups, d.manual_assignments) =
                    (c.mode, c.group_order, c.collapsed, c.manual_groups, c.manual_assignments);
                history::prune_manual_meta(d);
            });
            reorder(s, &c.tabs);
            state_mut(s).seen_tabs = tab_keys(s);
            if changed
                && let Some(key) = reveal_key
                && let Some(uid) = s.tabs.iter().find(|t| tab_key(t) == key).map(Tab::uid)
            {
                reveal_tab(s, &uid, tx);
            }
        }
    }
}

/// Handles horizontal tear-out during a grouped tab drag so tearing a tab out of a grouped
/// sidebar works identically to an ungrouped vertical strip (`TEAR_DX = 48 pt`).
pub fn handle_tab_tear(s: &mut App, uid: &str, tab_index: usize, d: &rune::Drag, tx: &mut Tx) -> bool {
    if !s.can_tear() {
        return false;
    }
    let was_tearing = torn_out(s);
    let now_tearing = d.dx.abs() >= TEAR_DX;
    match d.phase {
        rune::Phase::Down if was_tearing => {
            cancel_tab_tear(s);
            false
        }
        rune::Phase::Move if now_tearing || was_tearing => {
            if now_tearing && !was_tearing { state_mut(s).drag = drag::State::Idle; }
            layout(s).tearing.set(now_tearing);
            let mv = TabTearMove { id: uid.to_owned(), index: tab_index, torn: now_tearing, grab: [16.0, 14.0], window_point: d.window_point(), screen_point: d.screen_point() };
            s.tear_move(mv, tx);
            true
        }
        rune::Phase::Up if was_tearing => {
            layout(s).tearing.set(false);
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

pub fn header_press(s: &mut App, key: &str, tx: &mut Tx) {
    tx.instant();
    if drag::step(&mut state_mut(s).drag, drag::Event::Press(None)) == drag::Effect::Click {
        toggle_collapsed(s, key);
    }
}

pub fn tab_press(s: &mut App, uid: &str, tx: &mut Tx) {
    let effect = if matches!(untracked(s).drag, drag::State::Idle) {
        drag::Effect::Click
    } else {
        drag::step(&mut state_mut(s).drag, drag::Event::Press(Some(uid.to_owned())))
    };
    if effect == drag::Effect::Click {
        s.select_tab(uid, tx);
    }
}

pub fn rename_step(s: &mut App, event: RenameEvent<'_>, tx: &mut Tx) {
    if let RenameEvent::Start { group, .. } = &event {
        layout(s).rename_arm_deadline.set(None);
        if !matches!(state(s).rename, Rename::Idle) { history::drop_noop_undo(s); }
        record_group_edit(s, group);
    }
    let was_editing = !matches!(state(s).rename, Rename::Idle);
    match state_mut(s).rename.step(event) {
        RenameEffect::None => {
            if was_editing && !matches!(state(s).rename, Rename::Arming { .. }) {
                layout(s).rename_arm_deadline.set(None);
            }
            if was_editing && matches!(state(s).rename, Rename::Idle) {
                history::drop_noop_undo(s);
            }
        }
        RenameEffect::Focus => tx.focus_when_shown("tab-group-name", false),
        RenameEffect::Rename { group, name } => rename(s, &group, name),
    }
}

pub fn tab_menu(s: &App, uid: &str) -> Vec<crate::session_menu::Line> {
    use crate::popup::{Item, Menu};
    use crate::session_menu::Line;
    if !on(s) || effective_mode(s) != Mode::None {
        return Vec::new();
    }
    let doc = &state(s).doc;
    let new = Item::new("tab-group:new", opencode_i18n::t!("tabs.groups.new"));
    if doc.manual_groups.is_empty() {
        return vec![Line::Extra(new)];
    }
    let assigned = s.tab(uid).and_then(|t| doc.manual_assignments.get(&tab_key(t)));
    let mut menu = Menu::new(opencode_i18n::t!("tabs.groups.addToGroup"))
        .min_width(164.0)
        .item(new.icon(&rune_theme_opencode::icons::PLUS))
        .separator();
    for g in &doc.manual_groups {
        menu = menu.item(Item::new(format!("tab-group:in:{}", g.id), g.name.clone()).checked(assigned == Some(&g.id)));
    }
    if assigned.is_some() {
        menu = menu.separator().item(Item::new("tab-group:out", opencode_i18n::t!("tabs.groups.removeFromGroup")));
    }
    vec![Line::Sub { id: "tab-group:add".into(), title: opencode_i18n::t!("tabs.groups.addToGroup").into(), menu }]
}

pub fn reveal_tab(s: &App, uid: &str, tx: &mut Tx) {
    if s.nav_surface() == crate::tabs::actions::NavSurface::TabGroups
        && let Some(t) = s.tab(uid)
    {
        if let Some(gid) = state(s).doc.manual_assignments.get(&tab_key(t)) {
            tx.scroll_into_view_in("tab-groups-scroll", format!("tg-head-manual:{gid}"));
        }
        tx.scroll_into_view_in("tab-groups-scroll", format!("tg-tab-{}", t.uid()));
    }
}

pub fn run_tab_menu(s: &mut App, uid: &str, id: &str, tx: &mut Tx) -> bool {
    let Some(rest) = id.strip_prefix("tab-group:") else { return false };
    match rest {
        "new" => {
            if let Some(uid) = create(s, Some(uid)) {
                reveal_tab(s, &uid, tx);
            }
        }
        "out" => assign(s, uid, None),
        _ => match rest.strip_prefix("in:") {
            Some(g) => {
                let current = s.tab(uid).and_then(|t| state(s).doc.manual_assignments.get(&tab_key(t)).cloned());
                let next = (current.as_deref() != Some(g)).then_some(g);
                assign(s, uid, next);
                if next.is_some() {
                    reveal_tab(s, uid, tx);
                }
            }
            None => return false,
        },
    }
    true
}
