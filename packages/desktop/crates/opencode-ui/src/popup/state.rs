//! Runtime transitions for an open popup menu: opening (native or drawn), dismissing,
//! searching, hovering, picking, submenu navigation, and native repost-window polling.

mod ops;

use std::rc::Rc;

use crate::palette::Pal;
use crate::popover;
use rune::{El, PopupAnchor, TextEdit, Tx};

use self::ops::{
    apply_light, apply_open_sub, apply_refreshed_menu, clear_active_on_leave, finish_close_focus,
    focus_lit_key, hit_test_row, hover_crossed_effect, leave_row_impl, native_menu_closed,
    native_open_swallowed, pickable_root_item, pickable_sub_item, poll_native_state,
    prepare_close_focus, prepare_open_drawn, reset_active_to_first, should_poll_native,
    should_poll_submenu, step_moved, step_submenu_cell, wake_at_secs,
};
use super::menu::Menu;
use super::{MultiPick, Pick, PopupHost, Search, Shown, focus, submenu};

/// Moves focus onto the lit row of the menu `level` deep, as Kobalte's items take focus; a
/// searchable menu keeps it in its field.
#[inline(never)]
pub(super) fn focus_lit<S: PopupHost + 'static>(s: &S, level: usize, ring: bool, tx: &mut Tx) {
    let Some(shown) = &s.popup().shown else {
        return;
    };
    if !shown.holds_focus() {
        return;
    }
    focus_lit_key(&shown.menu, &shown.subs, shown.active, level, ring, tx);
}

/// Settles [`super::Popup`]'s submenu grace/leave timers and native AppKit repost window.
/// Returns `true` when a timer changed the drawn menu so the host commits the updated view.
#[inline(never)]
pub fn poll<S: PopupHost + 'static>(s: &mut S, tx: &mut Tx) -> bool {
    let mut changed = false;
    // A submenu kept past the pointer crossing its menu closes, or the row it waited over lights.
    if should_poll_submenu(&s.popup().submenu) {
        let now = s.clock();
        let effect = step_submenu_cell(&s.popup().submenu, submenu::Event::Tick { now });
        changed |= apply(s, effect, tx);
    }
    if should_poll_native(&s.popup().native) {
        let now = s.clock();
        poll_native_state(&mut s.popup_mut().native, now, tx);
    }
    changed
}

/// Opens `menu` at `anchor`, an element's key or a point in window points. `pick` runs once it
/// closes, with the picked item's id or `None`.
pub fn open<S: PopupHost + 'static>(
    s: &mut S,
    menu: Menu,
    anchor: impl Into<PopupAnchor>,
    tx: &mut Tx,
    pick: impl FnOnce(&mut S, Option<&str>, &mut Tx) + 'static,
) {
    open_boxed(s, menu, anchor.into(), tx, Box::new(pick));
}

#[inline(never)]
fn open_boxed<S: PopupHost + 'static>(
    s: &mut S,
    menu: Menu,
    anchor: PopupAnchor,
    tx: &mut Tx,
    pick: Pick<S>,
) {
    if s.native_menus() {
        let by_keys = tx.by_keys();
        if native_open_swallowed(&mut s.popup_mut().native, &anchor, by_keys) {
            pick(s, None, tx);
        } else {
            tx.popup_menu(
                menu.native(),
                anchor,
                move |s: &mut S, picked: Option<&str>, tx: &mut Tx| {
                    native_menu_closed(&mut s.popup_mut().native, picked.is_some(), tx);
                    pick(s, picked, tx);
                },
            );
        }
        return;
    }
    open_drawn_inner(s, menu, None, anchor, tx, pick);
}

/// [`open`], drawn in the window on every platform.
pub fn open_drawn<S: PopupHost + 'static>(
    s: &mut S,
    menu: Menu,
    anchor: impl Into<PopupAnchor>,
    tx: &mut Tx,
    pick: impl FnOnce(&mut S, Option<&str>, &mut Tx) + 'static,
) {
    open_drawn_inner(s, menu, None, anchor.into(), tx, Box::new(pick));
}

/// A drawn menu whose repeatable picks refresh the rows in place. Return the new menu
/// and its final callback together so captured action targets match the displayed rows.
/// Return None for a final pick, which closes the menu before invoking that callback.
/// Keep the open submenu path and picked row stable across updates.
pub fn open_multi<S: PopupHost + 'static>(
    s: &mut S,
    (menu, pick): (Menu, Pick<S>),
    anchor: impl Into<PopupAnchor>,
    tx: &mut Tx,
    update: MultiPick<S>,
) {
    open_drawn_inner(s, menu, None, anchor.into(), tx, pick);
    if let Some(shown) = s.popup_mut().shown.as_mut() {
        shown.update = Some(update);
    }
}

/// Opens a drawn menu with a live search field focused above its rows: `rows` rebuilds the menu
/// from the current query text on open and on each keystroke.
pub fn open_searchable<S: PopupHost + 'static>(
    s: &mut S,
    placeholder: impl Into<String>,
    rows: impl Fn(&S, &str) -> Menu + 'static,
    anchor: impl Into<PopupAnchor>,
    tx: &mut Tx,
    pick: impl FnOnce(&mut S, Option<&str>, &mut Tx) + 'static,
) {
    let initial = rows(s, "");
    let search = Search {
        placeholder: placeholder.into(),
        rows: Rc::new(rows),
        field: None,
    };
    open_drawn_inner(s, initial, Some(search), anchor.into(), tx, Box::new(pick));
}

/// A drawn menu under a field that edits a value as it's typed rather than filtering its rows,
/// as Desktop's group menu edits the group's name over its colours (`pinned-area.tsx`'s
/// `GroupEditor`). `value` fills the field, which takes the keys as the menu opens; `lead`
/// draws before its text and `changed` runs on every edit. `label` names it. The menu takes focus
/// as any menu does (a press on the field moves it there); in the field, Up and Down light the
/// rows, Escape closes, Return stays in it. Choosing a `Item::radio` row runs `radio` with its id
/// and leaves the menu open, its rows built again (the check moves).
#[allow(clippy::too_many_arguments)]
pub fn open_with_field<S: PopupHost + 'static>(
    s: &mut S,
    label: impl Into<String>,
    value: &str,
    lead: impl Fn(&S, &Pal) -> El + 'static,
    changed: impl Fn(&mut S, &str, &mut Tx) + 'static,
    radio: impl Fn(&mut S, &str, &mut Tx) + 'static,
    rows: impl Fn(&S) -> Menu + 'static,
    anchor: impl Into<PopupAnchor>,
    tx: &mut Tx,
    pick: impl FnOnce(&mut S, Option<&str>, &mut Tx) + 'static,
) {
    let initial = rows(s);
    let field = super::Field {
        lead: Rc::new(lead),
        changed: Rc::new(changed),
        radio: Rc::new(radio),
    };
    let search = Search {
        placeholder: label.into(),
        rows: Rc::new(move |s: &S, _: &str| rows(s)),
        field: Some(field),
    };
    open_with_field_boxed(s, initial, search, value, anchor.into(), tx, Box::new(pick));
}

#[inline(never)]
fn open_with_field_boxed<S: PopupHost + 'static>(
    s: &mut S,
    initial: Menu,
    search: Search<S>,
    value: &str,
    anchor: PopupAnchor,
    tx: &mut Tx,
    pick: Pick<S>,
) {
    open_drawn_inner(s, initial, Some(search), anchor, tx, pick);
    s.popup_mut().query = TextEdit::new(value);
}

#[inline(never)]
fn open_drawn_inner<S: PopupHost + 'static>(
    s: &mut S,
    menu: Menu,
    search: Option<Search<S>>,
    anchor: PopupAnchor,
    tx: &mut Tx,
    pick: Pick<S>,
) {
    close(s, None, focus::Reason::Outside, tx);
    let has_search = search.is_some();
    // An editing field leaves focus to the menu, as Kobalte's menu takes it when it opens.
    let field_takes_keys = search.as_ref().is_some_and(|x| x.field.is_none());
    let plan = prepare_open_drawn(menu, has_search, field_takes_keys, &anchor, tx);
    // The search field takes the keys while it's open, as Desktop's does once it opens; any
    // other menu takes focus itself.
    {
        let popup = s.popup_mut();
        popup.query = TextEdit::new("");
        popup.query.focused = field_takes_keys;
        popup.remembered = plan.remembered;
    }
    s.on_focus_taken();
    if let Some((key, ring)) = plan.focus_target {
        tx.focus(key, ring);
    }
    s.popup_mut().shown = Some(Shown {
        menu: plan.menu,
        anchor,
        active: plan.active,
        subs: Vec::new(),
        opened: plan.opened,
        search,
        highlight: None,
        update: None,
        pick,
    });
    s.popup().submenu.set(submenu::State::Steady);
    refresh(s);
    popover::motion::opening(s.knobs(), tx);
}

/// Attaches a callback invoked whenever a root item of the currently open drawn menu becomes
/// highlighted by pointer hover or keyboard navigation (e.g. live sound previews in Settings).
pub fn set_highlight<S: PopupHost + 'static>(s: &mut S, cb: impl Fn(&mut S, &str) + 'static) {
    set_highlight_rc(s, Rc::new(cb));
}

#[inline(never)]
fn set_highlight_rc<S: PopupHost + 'static>(s: &mut S, cb: Rc<dyn Fn(&mut S, &str)>) {
    if let Some(shown) = s.popup_mut().shown.as_mut() {
        shown.highlight = Some(cb);
    }
}

#[inline(never)]
pub(super) fn notify_highlight<S: PopupHost + 'static>(s: &mut S, id: &str) {
    let cb = s
        .popup()
        .shown
        .as_ref()
        .and_then(|m| m.highlight.as_ref().map(Rc::clone));
    if let Some(cb) = cb {
        cb(s, id);
    }
}

/// Closes the drawn menu as a press outside it would. Nothing when none is open.
pub fn dismiss<S: PopupHost + 'static>(s: &mut S, tx: &mut Tx) {
    close(s, None, focus::Reason::Outside, tx);
}

/// A searchable menu's rows for what's typed now; when they changed, the first one it lists
/// lights (`list-machine.ts`: each result set opens on its first row).
#[inline(never)]
pub(super) fn refresh<S: PopupHost + 'static>(s: &mut S) {
    let Some(search) = s.popup().shown.as_ref().and_then(|m| m.search.clone()) else {
        return;
    };
    let query = s.popup().query.text.clone();
    let menu = (search.rows)(s, &query);
    if s.popup().shown.is_none() {
        return;
    }
    let Some(shown) = s.popup_mut().shown.as_mut() else {
        return;
    };
    apply_refreshed_menu(&mut shown.menu, &mut shown.active, menu);
}

/// The search field's text changed: its rows for the new query, the first lit
/// (`search-list.tsx:261-265`).
#[inline(never)]
pub(super) fn query_changed<S: PopupHost + 'static>(s: &mut S) {
    refresh(s);
    if s.popup().shown.is_some()
        && let Some(shown) = s.popup_mut().shown.as_mut()
    {
        reset_active_to_first(&shown.menu, &mut shown.active);
    }
}

/// Applies a repeatable pick in place or closes the drawn menu. Focus goes where the menu machine
/// says ([`focus`]). Nothing when none is open.
#[inline(never)]
pub(super) fn close<S: PopupHost + 'static>(
    s: &mut S,
    picked: Option<&str>,
    reason: focus::Reason,
    tx: &mut Tx,
) {
    // Called with nothing shown too (every key): the popup is written only when one closes.
    if s.popup().shown.is_none() {
        return;
    }
    if let Some(id) = picked
        && let Some(update) = s.popup().shown.as_ref().and_then(|m| m.update)
        && let Some((menu, pick)) = update(s, id, tx)
    {
        // Keep the original trigger and submenu stack. Drag releases can select a row
        // before hover lights it, so locate the picked id in the refreshed menu.
        let Some(shown) = s.popup_mut().shown.as_mut() else { return };
        shown.menu = menu.hug();
        shown.pick = pick;
        let level = shown.subs.len();
        if let Some(menu) = shown.menu_at(level)
            && let Some(n) = (0..menu.entries.len()).find(|&n| menu.item_at(n).is_some_and(|item| item.id() == id))
        {
            shown.set_active(level, n);
        }
        s.popup().submenu.set(submenu::State::Steady);
        focus_lit(s, level, tx.by_keys(), tx);
        tx.instant();
        return;
    }
    let Some(shown) = s.popup_mut().shown.take() else {
        return;
    };
    let holds_focus = shown.holds_focus();
    let effect = {
        let popup = s.popup_mut();
        prepare_close_focus(
            &popup.submenu,
            &mut popup.query,
            holds_focus,
            shown.opened,
            reason,
            tx.by_keys(),
        )
    };
    popover::motion::closing(s.knobs(), tx);
    (shown.pick)(s, picked, tx);
    // A pick that opened another menu has focus where that put it, as Kobalte's restore finds
    // focus outside the menu and leaves it (menu.tsx:349-352); a field it focused through its
    // model wins over this anyway. A dialog it opened keeps focus too, and hands it back as a
    // web dialog opened from a menu item does (`Tx::return_focus`).
    if s.popup().shown.is_some() {
        return;
    }
    finish_close_focus(effect, tx);
}

/// Picks row `n`, if it's offered.
#[inline(never)]
pub(super) fn choose<S: PopupHost + 'static>(s: &mut S, n: usize, tx: &mut Tx) {
    refresh(s);
    let Some((id, is_radio)) = s
        .popup()
        .shown
        .as_ref()
        .and_then(|m| pickable_root_item(&m.menu, n))
    else {
        return;
    };
    // A radio row under an editing field sets its value and leaves the menu open (`Menu.RadioItem`).
    let radio = s
        .popup()
        .shown
        .as_ref()
        .and_then(|m| m.search.as_ref()?.field.as_ref())
        .filter(|_| is_radio)
        .map(|f| Rc::clone(&f.radio));
    if let Some(radio) = radio {
        let lit = s.popup().shown.as_ref().and_then(|m| m.active);
        radio(s, &id, tx);
        // Its rows change (the check moves); the lit row stays as the pointer or keys left it.
        refresh(s);
        if let Some(shown) = s.popup_mut().shown.as_mut() {
            shown.active = lit;
        }
        return;
    }
    close(s, Some(&id), focus::Reason::Picked, tx);
}

/// Picks row `m` of the first open submenu, if it's offered.
pub(super) fn choose_sub<S: PopupHost + 'static>(s: &mut S, m: usize, tx: &mut Tx) {
    choose_at(s, 1, m, tx);
}

/// Picks row `m` of the menu `level` deep, if it's offered.
#[inline(never)]
pub(super) fn choose_at<S: PopupHost + 'static>(s: &mut S, level: usize, m: usize, tx: &mut Tx) {
    if level == 0 {
        return choose(s, m, tx);
    }
    let Some(id) = s
        .popup()
        .shown
        .as_ref()
        .and_then(|shown| pickable_sub_item(&shown.menu, &shown.subs, level, m))
    else {
        return;
    };
    close(s, Some(&id), focus::Reason::Picked, tx);
}

/// Opens the root's row `n`'s submenu, lighting its first row when the keys opened it.
pub(super) fn open_sub<S: PopupHost + 'static>(s: &mut S, n: usize, keys: bool, tx: &mut Tx) {
    open_sub_at(s, 0, n, keys, tx);
}

/// Opens row `n`'s submenu of the menu `level` deep, closing any open from its other rows.
#[inline(never)]
pub(super) fn open_sub_at<S: PopupHost + 'static>(
    s: &mut S,
    level: usize,
    n: usize,
    keys: bool,
    tx: &mut Tx,
) {
    if s.popup().shown.is_none() {
        return;
    }
    let opened = {
        let Some(shown) = s.popup_mut().shown.as_mut() else {
            return;
        };
        apply_open_sub(
            &shown.menu,
            &mut shown.subs,
            &mut shown.active,
            level,
            n,
            keys,
        )
    };
    if opened {
        s.popup().submenu.set(submenu::State::Steady);
        popover::motion::opening(s.knobs(), tx);
    }
}

/// Chooses the offered item drawn under window point `at` (a press that dragged from its menu
/// button and let go here, as Kobalte's items select on a release from any press origin).
/// False when no item is there.
#[inline(never)]
pub(super) fn pick_at<S: PopupHost + 'static>(s: &mut S, at: [f32; 2], tx: &mut Tx) -> bool {
    if s.popup().shown.is_none() {
        return false;
    }
    let Some(id) = hit_test_row(&s.popup().rows.borrow(), at) else {
        return false;
    };
    close(s, Some(&id), focus::Reason::Picked, tx);
    true
}

/// The pointer entered or left row `n` of the menu `level` deep. Entering lights the row (or
/// defers while aiming at an open submenu) and focuses it without a ring, as Kobalte's menu items
/// do; leaving notifies the submenu aim machine without redrawing.
#[inline(never)]
pub(super) fn hover_row<S: PopupHost + 'static>(
    s: &mut S,
    level: usize,
    n: usize,
    inside: bool,
    tx: &mut Tx,
) {
    if !inside {
        leave_row(s, level, n, tx);
        return;
    }
    tx.instant();
    if level == 0 {
        refresh(s);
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
fn leave_row<S: PopupHost + 'static>(s: &S, level: usize, n: usize, tx: &mut Tx) {
    tx.live_only();
    let Some(shown) = s.popup().shown.as_ref() else {
        return;
    };
    let popup = s.popup();
    leave_row_impl(
        &popup.submenu,
        &popup.pointer,
        shown.subs.len(),
        shown.subs.get(level).map(|o| o.at),
        shown.active_at(level),
        level,
        n,
        s.clock(),
    );
}

/// The pointer over row `n` of the menu `level` deep. Back on the open submenu's row or inside
/// the submenu, nothing waits any more. Over another row while a submenu is open, the
/// [`submenu`](super::submenu) machine decides whether the row lights yet (the pointer may be on
/// its way into the submenu) and keeps the submenu a moment after it does.
#[inline(never)]
fn hover_at<S: PopupHost + 'static>(s: &mut S, level: usize, n: usize, tx: &mut Tx) -> bool {
    let Some(shown) = s.popup().shown.as_ref() else {
        return false;
    };
    if level > shown.subs.len() {
        return false;
    }
    let open = shown.subs.get(level).map(|o| o.at);
    let active = shown.active_at(level);
    match open {
        Some(o) if o != n => {
            let popup = s.popup();
            let effect = hover_crossed_effect(
                &popup.submenu,
                &popup.pointer,
                &popup.targets.borrow(),
                level,
                n,
                o,
                active,
                s.clock(),
            );
            apply(s, effect, tx)
        }
        _ => {
            if s.popup().submenu.get() != submenu::State::Steady {
                let _ = step_submenu_cell(&s.popup().submenu, submenu::Event::Returned);
            }
            light(s, level, n);
            true
        }
    }
}

/// Row `n` of the menu `level` deep lights, opening its submenu in place of the open one; a row
/// without one leaves the open submenu to the machine's delay.
#[inline(never)]
fn light<S: PopupHost + 'static>(s: &mut S, level: usize, n: usize) {
    let (opens, highlight_id) = {
        let Some(shown) = s.popup_mut().shown.as_mut() else {
            return;
        };
        apply_light(&shown.menu, &mut shown.subs, &mut shown.active, level, n)
    };
    if opens {
        let _ = step_submenu_cell(&s.popup().submenu, submenu::Event::Returned);
    }
    if let Some(id) = highlight_id {
        notify_highlight(s, &id);
    }
}

#[inline(never)]
fn apply<S: PopupHost + 'static>(s: &mut S, effect: submenu::Effect, tx: &mut Tx) -> bool {
    use submenu::Effect;
    match effect {
        Effect::None => false,
        Effect::WakeAt(at) => {
            wake_at_secs(at, s.clock(), tx);
            false
        }
        Effect::Light { level, row, wake } => {
            tx.instant();
            light(s, level, row);
            focus_lit(s, level, false, tx);
            if s.popup().submenu.get() != submenu::State::Steady {
                wake_at_secs(wake, s.clock(), tx);
            }
            true
        }
        Effect::Close(level) => {
            popover::motion::closing(s.knobs(), tx);
            if let Some(shown) = s.popup_mut().shown.as_mut() {
                shown.subs.truncate(level);
            }
            true
        }
    }
}

/// The pointer left a menu under an editing field: the row it lit goes dark, as a Kobalte item's
/// `onPointerLeave` does. A submenu open from it keeps its row.
#[inline(never)]
pub(super) fn left<S: PopupHost + 'static>(s: &mut S, tx: &mut Tx) {
    if let Some(shown) = s.popup_mut().shown.as_mut() {
        clear_active_on_leave(&mut shown.active, &shown.subs, tx);
    }
}

/// The pointer moved over the drawn menu, to `at` in window points. Only a pointer on its way into
/// a submenu acts on it; otherwise nothing redraws.
#[inline(never)]
pub(super) fn moved<S: PopupHost + 'static>(s: &mut S, at: [f32; 2], tx: &mut Tx) {
    let popup = s.popup();
    let Some(effect) = step_moved(
        &popup.submenu,
        &popup.pointer,
        &popup.targets.borrow(),
        at,
        s.clock(),
    ) else {
        tx.live_only();
        return;
    };
    if !apply(s, effect, tx) {
        tx.live_only();
    }
}
