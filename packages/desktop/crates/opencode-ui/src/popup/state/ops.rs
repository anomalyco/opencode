//! Non-generic popup menu transition helpers compiled once inside `opencode-ui`.

use std::cell::{Cell, RefCell};

use crate::popover;
use rune::{PopupAnchor, Tx, WakeKey};
use rune_knobs::Knobs;

use super::super::menu::{Entry, Look, Menu, key_at, row_key};
use super::super::{SURFACE, SubOpen, focus, native, submenu};

/// Keyed wake for drawn submenu grace/leave timers (`0x0700_0500_0000_0000`, even, disjoint).
const SUBMENU_WAKE_KEY: WakeKey = WakeKey::new(0x0700_0500_0000_0000);
/// Keyed wake for native menu repost-suppression timers (`0x0700_0500_0000_0002`, even, disjoint).
const NATIVE_WAKE_KEY: WakeKey = WakeKey::new(0x0700_0500_0000_0002);

fn clear_submenu(cell: &Cell<submenu::State>, tx: &mut Tx) {
    if should_poll_submenu(cell) {
        tx.cancel_wake(SUBMENU_WAKE_KEY);
    }
    cell.set(submenu::State::Steady);
}

fn apply_native_effect(was_waiting: bool, state: &native::State, effect: native::Effect, tx: &mut Tx) {
    match effect {
        native::Effect::WakeAfter(d) => tx.wake_after_key(NATIVE_WAKE_KEY, d),
        _ if was_waiting && !should_poll_native(state) => tx.cancel_wake(NATIVE_WAKE_KEY),
        _ => {}
    }
}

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
    let was_waiting = should_poll_native(state);
    let effect = native::step(state, native::Event::Tick { now });
    apply_native_effect(was_waiting, state, effect, tx);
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
    takes_focus: bool,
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
    if let Some(id) = menu.selected.as_deref() {
        tx.scroll_into_view(row_key(id));
    }
    let remembered = (takes_focus && menu.remembers_focus)
        .then(|| {
            tx.focused()
                .filter(|k| !k.starts_with('#'))
                .map(str::to_owned)
        })
        .flatten();
    let focus_target = (takes_focus && !field_takes_keys).then(|| {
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
    holds_focus: bool,
    opened: focus::Opened,
    reason: focus::Reason,
    by_keys: bool,
) -> Option<focus::Effect> {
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
fn wake_at_secs(at: f64, tx: &mut Tx) {
    if at.is_finite() { tx.wake_at_key(SUBMENU_WAKE_KEY, at); } else { tx.cancel_wake(SUBMENU_WAKE_KEY); }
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
    let was_waiting = should_poll_native(state);
    let effect = native::step(state, native::Event::MenuClosed { picked });
    apply_native_effect(was_waiting, state, effect, tx);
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

/// Non-generic borrowed view of an open [`super::super::Shown`].
pub(in crate::popup) struct ShownRef<'a> {
    pub menu: &'a Menu,
    pub active: Option<usize>,
    pub subs: &'a [SubOpen],
    pub holds_focus: bool,
    pub has_search: bool,
    pub has_field: bool,
}

/// Non-generic mutable view of an open [`super::super::Shown`]'s layout state.
pub(in crate::popup) struct ShownMut<'a> {
    pub menu: &'a Menu,
    pub active: &'a mut Option<usize>,
    pub subs: &'a mut Vec<SubOpen>,
}

/// Non-generic host operations for popup transitions compiled once inside `opencode-ui`.
///
/// Read-only methods inspect `PopupHost::popup` without calling `PopupHost::popup_mut` so
/// `Tracked`-backed hosts stay clean until state actually mutates.
pub(in crate::popup) trait PopupOps {
    fn knobs(&self) -> &Knobs;
    fn clock(&self) -> f64;
    fn on_focus_taken(&mut self);
    fn is_open(&self) -> bool;
    fn shown(&self) -> Option<ShownRef<'_>>;
    fn shown_mut(&mut self) -> Option<ShownMut<'_>>;
    fn menu_at(&self, level: usize) -> Option<&Menu>;
    fn active_at(&self, level: usize) -> Option<usize>;
    fn key_level(&self) -> usize;
    fn set_active_and_prune_sub(&mut self, level: usize, n: usize) -> bool;
    fn query_focused(&self) -> bool;
    fn is_composing(&self) -> bool { false }
    fn clear_query_focus(&mut self);
    fn init_open_fields(&mut self, field_takes_keys: bool, remembered: Option<String>);
    fn native_state(&self) -> &native::State;
    fn native_state_mut(&mut self) -> &mut native::State;
    fn hit_test_row(&self, at: [f32; 2]) -> Option<String>;
    fn targets_cell(&self) -> &RefCell<Vec<submenu::Target>>;
    fn pointer_cell(&self) -> &Cell<[[f32; 2]; 2]>;
    fn submenu_cell(&self) -> &Cell<submenu::State>;
    fn refresh(&mut self);
    fn notify_highlight(&mut self, id: &str);
    fn close(&mut self, picked: Option<&str>, reason: focus::Reason, tx: &mut Tx);
    fn try_pick_radio(&mut self, id: &str, tx: &mut Tx) -> bool;
    fn pick_kept(&mut self, id: &str, tx: &mut Tx) -> bool;
}

/// Moves focus onto the lit row of the menu `level` deep, as Kobalte's items take focus; a
/// searchable menu keeps it in its field.
#[inline(never)]
pub(in crate::popup) fn focus_lit(s: &dyn PopupOps, level: usize, ring: bool, tx: &mut Tx) {
    let Some(shown) = s.shown() else {
        return;
    };
    if !shown.holds_focus {
        return;
    }
    focus_lit_key(shown.menu, shown.subs, shown.active, level, ring, tx);
}

#[inline(never)]
pub(super) fn poll(s: &mut dyn PopupOps, tx: &mut Tx) -> bool {
    let mut changed = false;
    // A submenu kept past the pointer crossing its menu closes, or the row it waited over lights.
    if should_poll_submenu(s.submenu_cell()) {
        let now = s.clock();
        let effect = step_submenu_cell(s.submenu_cell(), submenu::Event::Tick { now });
        changed |= apply(s, effect, tx);
    }
    if should_poll_native(s.native_state()) {
        let now = s.clock();
        poll_native_state(s.native_state_mut(), now, tx);
    }
    changed
}

#[inline(never)]
pub(super) fn begin_open_drawn(
    s: &mut dyn PopupOps,
    menu: Menu,
    has_search: bool,
    field_takes_keys: bool,
    takes_focus: bool,
    anchor: &PopupAnchor,
    tx: &mut Tx,
) -> OpenDrawnPlan {
    s.close(None, focus::Reason::Outside, tx);
    let mut plan = prepare_open_drawn(menu, has_search, field_takes_keys, takes_focus, anchor, tx);
    // The search field takes the keys while it's open, as Desktop's does once it opens; any
    // other menu takes focus itself. A passive touch field menu keeps the field's focus.
    s.init_open_fields(field_takes_keys, plan.remembered.take());
    if takes_focus {
        s.on_focus_taken();
    }
    if let Some((key, ring)) = plan.focus_target.take() {
        tx.focus(key, ring);
    }
    plan
}

#[inline(never)]
pub(super) fn finish_open_drawn(s: &mut dyn PopupOps, tx: &mut Tx) {
    clear_submenu(s.submenu_cell(), tx);
    s.refresh();
    popover::motion::opening(s.knobs(), tx);
}

#[inline(never)]
pub(super) fn query_changed(s: &mut dyn PopupOps) {
    s.refresh();
    if s.is_open()
        && let Some(shown) = s.shown_mut()
    {
        reset_active_to_first(shown.menu, shown.active);
    }
}

#[inline(never)]
pub(super) fn begin_close(
    s: &mut dyn PopupOps,
    holds_focus: bool,
    opened: focus::Opened,
    reason: focus::Reason,
    tx: &mut Tx,
) -> Option<focus::Effect> {
    clear_submenu(s.submenu_cell(), tx);
    s.clear_query_focus();
    let effect = prepare_close_focus(holds_focus, opened, reason, tx.by_keys());
    popover::motion::closing(s.knobs(), tx);
    effect
}

#[inline(never)]
pub(super) fn end_close(s: &dyn PopupOps, effect: Option<focus::Effect>, tx: &mut Tx) {
    if !s.is_open() {
        finish_close_focus(effect, tx);
    }
}

fn finish_pick(s: &mut dyn PopupOps, id: &str, tx: &mut Tx) {
    if !s.pick_kept(id, tx) {
        s.close(Some(id), focus::Reason::Picked, tx);
    }
}

#[inline(never)]
pub(super) fn choose(s: &mut dyn PopupOps, n: usize, tx: &mut Tx) {
    s.refresh();
    let Some((id, is_radio)) = s.shown().and_then(|m| pickable_root_item(m.menu, n)) else {
        return;
    };
    // A radio row under an editing field sets its value and leaves the menu open (`Menu.RadioItem`).
    if is_radio {
        let lit = s.shown().and_then(|m| m.active);
        if s.try_pick_radio(&id, tx) {
            // Its rows change (the check moves); the lit row stays as the pointer or keys left it.
            s.refresh();
            if s.is_open()
                && let Some(shown) = s.shown_mut()
            {
                *shown.active = lit;
            }
            return;
        }
    }
    finish_pick(s, &id, tx);
}

#[inline(never)]
pub(in crate::popup) fn choose_at(s: &mut dyn PopupOps, level: usize, m: usize, tx: &mut Tx) {
    if level == 0 {
        return choose(s, m, tx);
    }
    let Some(id) = s
        .shown()
        .and_then(|shown| pickable_sub_item(shown.menu, shown.subs, level, m))
    else {
        return;
    };
    finish_pick(s, &id, tx);
}

#[inline(never)]
pub(in crate::popup) fn open_sub_at(
    s: &mut dyn PopupOps,
    level: usize,
    n: usize,
    keys: bool,
    tx: &mut Tx,
) {
    if !s.is_open() {
        return;
    }
    let opened = {
        let Some(shown) = s.shown_mut() else {
            return;
        };
        apply_open_sub(shown.menu, shown.subs, shown.active, level, n, keys)
    };
    if opened {
        clear_submenu(s.submenu_cell(), tx);
        popover::motion::opening(s.knobs(), tx);
    }
}

#[inline(never)]
pub(super) fn pick_at(s: &mut dyn PopupOps, at: [f32; 2], tx: &mut Tx) -> bool {
    if !s.is_open() {
        return false;
    }
    let Some(id) = s.hit_test_row(at) else {
        return false;
    };
    finish_pick(s, &id, tx);
    true
}

#[inline(never)]
pub(super) fn hover_row(s: &mut dyn PopupOps, level: usize, n: usize, inside: bool, tx: &mut Tx) {
    if !inside {
        leave_row(s, level, n, tx);
        return;
    }
    tx.instant();
    if level == 0 {
        s.refresh();
    }
    if hover_at(s, level, n, tx) {
        focus_lit(s, level, false, tx);
    } else {
        tx.live_only();
    }
}

/// The pointer left row `n` of the menu `level` deep (into a separator, another row, or out of
/// the menu). Records where it left an open submenu's trigger and clears any pending aim target
/// on `n` so the row never lights after the pointer leaves it.
#[inline(never)]
fn leave_row(s: &dyn PopupOps, level: usize, n: usize, tx: &mut Tx) {
    tx.live_only();
    let Some(shown) = s.shown() else {
        return;
    };
    let was_waiting = should_poll_submenu(s.submenu_cell());
    leave_row_impl(
        s.submenu_cell(),
        s.pointer_cell(),
        shown.subs.len(),
        shown.subs.get(level).map(|o| o.at),
        s.active_at(level),
        level,
        n,
        s.clock(),
    );
    if was_waiting && !should_poll_submenu(s.submenu_cell()) {
        tx.cancel_wake(SUBMENU_WAKE_KEY);
    }
}

/// The pointer over row `n` of the menu `level` deep. Back on the open submenu's row or inside
/// the submenu, nothing waits any more. Over another row while a submenu is open, the
/// [`submenu`] machine decides whether the row lights yet (the pointer may be on its way into the
/// submenu) and keeps the submenu a moment after it does.
#[inline(never)]
fn hover_at(s: &mut dyn PopupOps, level: usize, n: usize, tx: &mut Tx) -> bool {
    let Some((subs_len, open)) = s
        .shown()
        .map(|shown| (shown.subs.len(), shown.subs.get(level).map(|o| o.at)))
    else {
        return false;
    };
    if level > subs_len {
        return false;
    }
    let active = s.active_at(level);
    match open {
        Some(o) if o != n => {
            let effect = hover_crossed_effect(
                s.submenu_cell(),
                s.pointer_cell(),
                &s.targets_cell().borrow(),
                level,
                n,
                o,
                active,
                s.clock(),
            );
            apply(s, effect, tx)
        }
        _ => {
            if s.submenu_cell().get() != submenu::State::Steady {
                let was_waiting = should_poll_submenu(s.submenu_cell());
                let _ = step_submenu_cell(s.submenu_cell(), submenu::Event::Returned);
                if was_waiting { tx.cancel_wake(SUBMENU_WAKE_KEY); }
            }
            light(s, level, n);
            true
        }
    }
}

/// Row `n` of the menu `level` deep lights, opening its submenu in place of the open one; a row
/// without one leaves the open submenu to the machine's delay.
#[inline(never)]
fn light(s: &mut dyn PopupOps, level: usize, n: usize) {
    if !s.is_open() {
        return;
    }
    let (opens, highlight_id) = {
        let Some(shown) = s.shown_mut() else {
            return;
        };
        apply_light(shown.menu, shown.subs, shown.active, level, n)
    };
    if opens {
        let _ = step_submenu_cell(s.submenu_cell(), submenu::Event::Returned);
    }
    if let Some(id) = highlight_id {
        s.notify_highlight(&id);
    }
}

#[inline(never)]
fn apply(s: &mut dyn PopupOps, effect: submenu::Effect, tx: &mut Tx) -> bool {
    use submenu::Effect;
    match effect {
        Effect::None => false,
        Effect::WakeAt(at) => {
            wake_at_secs(at, tx);
            false
        }
        Effect::Light { level, row, wake } => {
            tx.instant();
            light(s, level, row);
            focus_lit(s, level, false, tx);
            if s.submenu_cell().get() != submenu::State::Steady {
                wake_at_secs(wake, tx);
            } else {
                tx.cancel_wake(SUBMENU_WAKE_KEY);
            }
            true
        }
        Effect::Close(level) => {
            tx.cancel_wake(SUBMENU_WAKE_KEY);
            popover::motion::closing(s.knobs(), tx);
            if s.is_open()
                && let Some(shown) = s.shown_mut()
            {
                shown.subs.truncate(level);
            }
            true
        }
    }
}

#[inline(never)]
pub(super) fn left(s: &mut dyn PopupOps, tx: &mut Tx) {
    if s.shown()
        .is_some_and(|m| m.subs.is_empty() && m.active.is_some())
        && let Some(shown) = s.shown_mut()
    {
        tx.instant();
        *shown.active = None;
    }
}

#[inline(never)]
pub(super) fn moved(s: &mut dyn PopupOps, at: [f32; 2], tx: &mut Tx) {
    let was_waiting = should_poll_submenu(s.submenu_cell());
    let Some(effect) = step_moved(
        s.submenu_cell(),
        s.pointer_cell(),
        &s.targets_cell().borrow(),
        at,
        s.clock(),
    ) else {
        tx.live_only();
        return;
    };
    if was_waiting && matches!(effect, submenu::Effect::None) && !should_poll_submenu(s.submenu_cell()) {
        tx.cancel_wake(SUBMENU_WAKE_KEY);
    }
    if !apply(s, effect, tx) {
        tx.live_only();
    }
}
