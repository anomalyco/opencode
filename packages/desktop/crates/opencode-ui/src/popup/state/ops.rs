//! Non-generic popup menu transition helpers compiled once inside `opencode-ui`.

use std::cell::Cell;

use rune::{PopupAnchor, TextEdit, Tx};

use super::super::menu::{Entry, Look, Menu, key_at, row_key};
use super::super::{SURFACE, SubOpen, focus, native, submenu};

#[inline(never)]
pub(super) fn menu_at_ref<'a>(root: &'a Menu, subs: &[SubOpen], level: usize) -> Option<&'a Menu> {
    subs.get(..level)?
        .iter()
        .try_fold(root, |m, o| m.sub_at(o.at))
}

fn set_active_at(root_active: &mut Option<usize>, subs: &mut [SubOpen], level: usize, n: usize) {
    if level == 0 {
        *root_active = Some(n);
    } else if let Some(o) = subs.get_mut(level - 1) {
        o.active = Some(n);
    }
}

#[inline(never)]
pub(super) fn focus_lit_key(
    root: &Menu,
    subs: &[SubOpen],
    active: Option<usize>,
    level: usize,
    ring: bool,
    tx: &mut Tx,
) {
    let row = if level == 0 {
        active
    } else {
        subs.get(level - 1).and_then(|o| o.active)
    };
    let key = row.and_then(|n| key_at(menu_at_ref(root, subs, level)?, n));
    if let Some(key) = key {
        tx.focus(key, ring);
    }
}

#[inline(never)]
pub(super) fn step_submenu_cell(
    cell: &Cell<submenu::State>,
    event: submenu::Event,
) -> submenu::Effect {
    let mut state = cell.get();
    let effect = submenu::step(&mut state, event);
    cell.set(state);
    effect
}

#[inline(never)]
pub(super) fn poll_native_state(state: &mut native::State, now: f64, tx: &mut Tx) {
    if let native::Effect::WakeAfter(d) = native::step(state, native::Event::Tick { now }) {
        tx.wake_after(d);
    }
}

pub(super) struct OpenDrawnPlan {
    pub menu: Menu,
    pub active: Option<usize>,
    pub opened: focus::Opened,
    pub remembered: Option<String>,
    pub focus_target: Option<(String, bool)>,
}

#[inline(never)]
pub(super) fn prepare_open_drawn(
    menu: Menu,
    has_search: bool,
    field_takes_keys: bool,
    anchor: &PopupAnchor,
    tx: &mut Tx,
) -> OpenDrawnPlan {
    // A menu's max-content width comes from its rows, not the width left on its anchor's
    // end side. Measure once at open; placement can then shift the whole menu on screen.
    let menu = if menu.width.is_none() && menu.look == Look::Menu && !has_search {
        menu.hug()
    } else {
        menu
    };
    let origin = match anchor {
        PopupAnchor::Key(key) => focus::Origin::Trigger(key.clone()),
        PopupAnchor::Point(..) => focus::Origin::Point {
            focused: tx
                .focused()
                .filter(|k| !k.starts_with('#'))
                .map(str::to_owned),
        },
    };
    // A menu opened while the keyboard drives (Return or Space on its trigger) lights its first
    // row and hands focus back with the ring.
    let modality = if tx.by_keys() {
        focus::Modality::Keyboard
    } else {
        focus::Modality::Pointer
    };
    let opened = focus::Opened { modality, origin };
    let selected = menu.selected.as_deref().and_then(|id| {
        menu.entries
            .iter()
            .position(|e| matches!(e, Entry::Item(i) if i.id == id))
    });
    let first = menu.offered().first().copied();
    let active = selected.or(first.filter(|_| modality == focus::Modality::Keyboard));
    if let Some(id) = menu.selected.clone() {
        tx.scroll_into_view(row_key(&id));
    }
    let remembered = menu
        .remembers_focus
        .then(|| {
            tx.focused()
                .filter(|k| !k.starts_with('#'))
                .map(str::to_owned)
        })
        .flatten();
    let focus_target = (!field_takes_keys).then(|| {
        let lit = active
            .filter(|_| modality == focus::Modality::Keyboard)
            .and_then(|n| key_at(&menu, n));
        focus::opening(&opened, SURFACE, lit)
    });
    OpenDrawnPlan {
        menu,
        active,
        opened,
        remembered,
        focus_target,
    }
}

#[inline(never)]
pub(super) fn apply_refreshed_menu(
    dst_menu: &mut Menu,
    dst_active: &mut Option<usize>,
    menu: Menu,
) {
    let changed = dst_menu.entries != menu.entries;
    *dst_menu = menu;
    if changed {
        *dst_active = dst_menu.offered().first().copied();
    }
}

#[inline(never)]
pub(super) fn prepare_close_focus(
    submenu_cell: &Cell<submenu::State>,
    query: &mut TextEdit,
    holds_focus: bool,
    opened: focus::Opened,
    reason: focus::Reason,
    by_keys: bool,
) -> Option<focus::Effect> {
    submenu_cell.set(submenu::State::Steady);
    query.focused = false;
    // A menu that never took focus leaves it where it is, but the keys still hand it to the trigger.
    let trigger = matches!(opened.origin, focus::Origin::Trigger(_));
    match (holds_focus, reason, trigger) {
        (true, ..) | (false, focus::Reason::Keys, true) => focus::closing(opened, reason, by_keys),
        _ => None,
    }
}

#[inline(never)]
pub(super) fn finish_close_focus(effect: Option<focus::Effect>, tx: &mut Tx) {
    match effect {
        Some(focus::Effect::Focus { key, ring }) => tx.return_focus(key, ring),
        Some(focus::Effect::Blur) => tx.blur(),
        None => {}
    }
}

#[inline(never)]
pub(super) fn apply_open_sub(
    root: &Menu,
    subs: &mut Vec<SubOpen>,
    root_active: &mut Option<usize>,
    level: usize,
    n: usize,
    keys: bool,
) -> bool {
    let Some(sub) = menu_at_ref(root, subs, level).and_then(|m| m.sub_at(n)) else {
        return false;
    };
    let active = keys.then(|| sub.offered().first().copied()).flatten();
    set_active_at(root_active, subs, level, n);
    if subs.get(level).is_none_or(|o| o.at != n) || keys {
        subs.truncate(level);
        subs.push(SubOpen { at: n, active });
        true
    } else {
        false
    }
}

#[inline(never)]
pub(super) fn hit_test_row(rows: &[(String, [f32; 4])], at: [f32; 2]) -> Option<String> {
    let inside = |r: &[f32; 4]| {
        at[0] >= r[0] && at[0] <= r[0] + r[2] && at[1] >= r[1] && at[1] <= r[1] + r[3]
    };
    rows.iter()
        .rev()
        .find(|(_, r)| inside(r))
        .map(|(id, _)| id.clone())
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn leave_row_impl(
    submenu_cell: &Cell<submenu::State>,
    pointer: &Cell<[[f32; 2]; 2]>,
    subs_len: usize,
    open: Option<usize>,
    active: Option<usize>,
    level: usize,
    n: usize,
    now: f64,
) {
    if level > subs_len {
        return;
    }
    if open == Some(n) && active == Some(n) {
        let at = pointer.get()[0];
        let _ = step_submenu_cell(submenu_cell, submenu::Event::TriggerLeft { level, at, now });
        return;
    }
    if matches!(submenu_cell.get(), submenu::State::Aiming { level: l, row: Some(r), .. } if l == level && r == n)
    {
        let _ = step_submenu_cell(submenu_cell, submenu::Event::RowLeft { level, row: n });
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn hover_crossed_effect(
    submenu_cell: &Cell<submenu::State>,
    pointer: &Cell<[[f32; 2]; 2]>,
    targets: &[submenu::Target],
    level: usize,
    n: usize,
    open: usize,
    active: Option<usize>,
    now: f64,
) -> submenu::Effect {
    // The pointer only just left the submenu's row when that row is still the lit one.
    let left = (active == Some(open)).then(|| pointer.get()[0]);
    let event = submenu::Event::Crossed {
        level,
        row: n,
        at: pointer.get()[1],
        left,
        target: targets.get(level).copied(),
        now,
    };
    step_submenu_cell(submenu_cell, event)
}

#[inline(never)]
pub(super) fn apply_light(
    root: &Menu,
    subs: &mut Vec<SubOpen>,
    root_active: &mut Option<usize>,
    level: usize,
    n: usize,
) -> (bool, Option<String>) {
    let changed = level == 0 && *root_active != Some(n);
    set_active_at(root_active, subs, level, n);
    let opens = menu_at_ref(root, subs, level).is_some_and(|m| m.sub_at(n).is_some());
    match subs.get(level) {
        Some(o) if o.at == n => {}
        Some(_) if !opens => {}
        _ => {
            subs.truncate(level);
            if opens {
                subs.push(SubOpen {
                    at: n,
                    active: None,
                });
            }
        }
    }
    let id = changed
        .then(|| root.item_at(n).filter(|i| i.enabled).map(|i| i.id.clone()))
        .flatten();
    (opens, id)
}

#[inline(never)]
pub(super) fn wake_at_secs(at: f64, now: f64, tx: &mut Tx) {
    tx.wake_after(std::time::Duration::from_secs_f64((at - now).max(0.0)));
}

#[inline(never)]
pub(super) fn step_moved(
    submenu_cell: &Cell<submenu::State>,
    pointer: &Cell<[[f32; 2]; 2]>,
    targets: &[submenu::Target],
    at: [f32; 2],
    now: f64,
) -> Option<submenu::Effect> {
    let [_, last] = pointer.get();
    pointer.set([last, at]);
    let submenu::State::Aiming { level, .. } = submenu_cell.get() else {
        return None;
    };
    let target = targets.get(level).copied();
    Some(step_submenu_cell(
        submenu_cell,
        submenu::Event::Moved { at, target, now },
    ))
}

#[inline(never)]
pub(super) fn should_poll_submenu(cell: &Cell<submenu::State>) -> bool {
    matches!(
        cell.get(),
        submenu::State::Aiming { .. } | submenu::State::Leaving { .. }
    )
}

#[inline(never)]
pub(super) fn should_poll_native(state: &native::State) -> bool {
    matches!(
        state,
        native::State::JustClosed { .. } | native::State::Dismissing { .. }
    )
}

#[inline(never)]
pub(super) fn native_open_swallowed(
    state: &mut native::State,
    anchor: &PopupAnchor,
    by_keys: bool,
) -> bool {
    let keyed = match anchor {
        PopupAnchor::Key(k) => Some(k.as_str()),
        PopupAnchor::Point(..) => None,
    };
    matches!(
        native::step(
            state,
            native::Event::OpenRequested {
                anchor: keyed,
                by_keys,
            },
        ),
        native::Effect::SwallowReposted
    )
}

#[inline(never)]
pub(super) fn native_menu_closed(state: &mut native::State, picked: bool, tx: &mut Tx) {
    if let native::Effect::WakeAfter(d) = native::step(state, native::Event::MenuClosed { picked })
    {
        tx.wake_after(d);
    }
}

#[inline(never)]
pub(super) fn reset_active_to_first(menu: &Menu, active: &mut Option<usize>) {
    *active = menu.offered().first().copied();
}

#[inline(never)]
pub(super) fn pickable_root_item(menu: &Menu, n: usize) -> Option<(String, bool)> {
    menu.item_at(n)
        .filter(|i| i.enabled)
        .map(|i| (i.id.clone(), i.radio))
}

#[inline(never)]
pub(super) fn pickable_sub_item(
    root: &Menu,
    subs: &[SubOpen],
    level: usize,
    m: usize,
) -> Option<String> {
    menu_at_ref(root, subs, level)?
        .item_at(m)
        .filter(|i| i.enabled)
        .map(|i| i.id.clone())
}

#[inline(never)]
pub(super) fn clear_active_on_leave(active: &mut Option<usize>, subs: &[SubOpen], tx: &mut Tx) {
    if subs.is_empty() && active.is_some() {
        tx.instant();
        *active = None;
    }
}
