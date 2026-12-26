//! Runtime transitions for an open popup menu: opening (native or drawn), dismissing,
//! searching, hovering, picking, submenu navigation, and native repost-window polling.

pub(super) mod ops;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::palette::Pal;
use rune::{El, PopupAnchor, TextEdit, Tx};
use rune_knobs::Knobs;

use self::ops::{apply_refreshed_menu, native_menu_closed, native_open_swallowed};
use super::menu::Menu;
use super::{Live, PopupHost, Search, Shown, focus, native, submenu};

type PickFn<S> = Box<dyn FnOnce(&mut S, Option<&str>, &mut Tx)>;

impl<S: PopupHost + 'static> ops::PopupOps for S {
    fn knobs(&self) -> &Knobs {
        PopupHost::knobs(self)
    }

    fn clock(&self) -> f64 {
        PopupHost::clock(self)
    }

    fn on_focus_taken(&mut self) {
        PopupHost::on_focus_taken(self);
    }

    fn is_open(&self) -> bool {
        PopupHost::popup(self).is_open()
    }

    fn shown(&self) -> Option<ops::ShownRef<'_>> {
        let m = PopupHost::popup(self).shown.as_ref()?;
        Some(ops::ShownRef {
            menu: &m.menu,
            active: m.active,
            subs: &m.subs,
            holds_focus: m.holds_focus(),
            has_search: m.search.is_some(),
            has_field: m.search.as_ref().is_some_and(|x| x.field.is_some()),
        })
    }

    fn shown_mut(&mut self) -> Option<ops::ShownMut<'_>> {
        let m = PopupHost::popup_mut(self).shown.as_mut()?;
        Some(ops::ShownMut {
            menu: &m.menu,
            active: &mut m.active,
            subs: &mut m.subs,
        })
    }

    fn menu_at(&self, level: usize) -> Option<&Menu> {
        PopupHost::popup(self).shown.as_ref()?.menu_at(level)
    }

    fn active_at(&self, level: usize) -> Option<usize> {
        PopupHost::popup(self).shown.as_ref()?.active_at(level)
    }

    fn key_level(&self) -> usize {
        PopupHost::popup(self)
            .shown
            .as_ref()
            .map_or(0, Shown::key_level)
    }

    fn set_active_and_prune_sub(&mut self, level: usize, n: usize) -> bool {
        let Some(shown) = PopupHost::popup_mut(self).shown.as_mut() else {
            return false;
        };
        shown.set_active(level, n);
        // The keys leave a submenu the pointer opened as they move off its row.
        if shown.subs.get(level).is_some_and(|o| o.at != n) {
            shown.subs.truncate(level);
            true
        } else {
            false
        }
    }

    fn query_focused(&self) -> bool {
        PopupHost::popup(self).query.focused
    }

    fn is_composing(&self) -> bool {
        PopupHost::popup(self).query.is_composing()
    }

    fn clear_query_focus(&mut self) {
        PopupHost::popup_mut(self).query.focused = false;
    }

    fn init_open_fields(&mut self, field_takes_keys: bool, remembered: Option<String>) {
        let popup = PopupHost::popup_mut(self);
        popup.query = TextEdit::new("");
        popup.query.focused = field_takes_keys;
        popup.remembered = remembered;
        popup.restore_remembered_on_key_close = false;
    }

    fn native_state(&self) -> &native::State {
        &PopupHost::popup(self).native
    }

    fn native_state_mut(&mut self) -> &mut native::State {
        &mut PopupHost::popup_mut(self).native
    }

    fn hit_test_row(&self, at: [f32; 2]) -> Option<String> {
        ops::hit_test_row(&PopupHost::popup(self).rows.borrow(), at)
    }

    fn targets_cell(&self) -> &RefCell<Vec<submenu::Target>> {
        &PopupHost::popup(self).targets
    }

    fn pointer_cell(&self) -> &Cell<[[f32; 2]; 2]> {
        &PopupHost::popup(self).pointer
    }

    fn submenu_cell(&self) -> &Cell<submenu::State> {
        &PopupHost::popup(self).submenu
    }

    fn refresh(&mut self) {
        refresh(self);
    }

    fn notify_highlight(&mut self, id: &str) {
        let cb = PopupHost::popup(self)
            .shown
            .as_ref()
            .and_then(|m| m.highlight.as_ref().map(Rc::clone));
        if let Some(cb) = cb {
            cb(self, id);
        }
    }

    fn close(&mut self, picked: Option<&str>, reason: focus::Reason, tx: &mut Tx) {
        close(self, picked, reason, tx);
    }

    fn try_pick_radio(&mut self, id: &str, tx: &mut Tx) -> bool {
        let Some(radio) = PopupHost::popup(self)
            .shown
            .as_ref()
            .and_then(|m| m.search.as_ref()?.field.as_ref())
            .map(|f| Rc::clone(&f.radio))
        else {
            return false;
        };
        radio(self, id, tx);
        true
    }

    fn pick_kept(&mut self, id: &str, tx: &mut Tx) -> bool {
        pick_kept(self, id, tx)
    }
}

/// Settles [`super::Popup`]'s submenu grace/leave timers and native AppKit repost window.
/// Returns `true` when a timer changed the drawn menu so the host commits the updated view.
pub fn poll<S: PopupHost + 'static>(s: &mut S, tx: &mut Tx) -> bool {
    ops::poll(s, tx)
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
    pick: PickFn<S>,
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
    open_drawn_inner(s, menu, None, anchor, tx, pick, true);
}

/// [`open`], drawn in the window on every platform.
pub fn open_drawn<S: PopupHost + 'static>(
    s: &mut S,
    menu: Menu,
    anchor: impl Into<PopupAnchor>,
    tx: &mut Tx,
    pick: impl FnOnce(&mut S, Option<&str>, &mut Tx) + 'static,
) {
    open_drawn_inner(s, menu, None, anchor.into(), tx, Box::new(pick), true);
}

/// [`open_drawn`] without taking keyboard focus: the host's active field keeps focus and, on
/// touch, the soft keyboard and its selection stay alive while the menu is open. Used for touch
/// text-field menus, whose picks still reach the field because it was never blurred.
pub fn open_drawn_passive<S: PopupHost + 'static>(
    s: &mut S,
    menu: Menu,
    anchor: impl Into<PopupAnchor>,
    tx: &mut Tx,
    pick: impl FnOnce(&mut S, Option<&str>, &mut Tx) + 'static,
) {
    open_drawn_inner(s, menu, None, anchor.into(), tx, Box::new(pick), false);
}

/// [`open_drawn`] with rows `rows` builds: picking an `Item::keep_open` row runs `toggle` with
/// its id and leaves the menu open, its rows built again (the check flips); any other pick
/// closes it and runs `pick`.
pub fn open_drawn_live<S: PopupHost + 'static>(
    s: &mut S,
    rows: impl Fn(&S) -> Menu + 'static,
    anchor: impl Into<PopupAnchor>,
    tx: &mut Tx,
    toggle: impl Fn(&mut S, &str, &mut Tx) + 'static,
    pick: impl FnOnce(&mut S, Option<&str>, &mut Tx) + 'static,
) {
    let initial = rows(s);
    open_drawn_inner(s, initial, None, anchor.into(), tx, Box::new(pick), true);
    if let Some(shown) = s.popup_mut().shown.as_mut() {
        shown.live = Some(Live { rows: Rc::new(rows), toggle: Rc::new(toggle) });
    }
}

/// Picks `id` without closing when it's an `Item::keep_open` row of a live menu.
fn pick_kept<S: PopupHost + 'static>(s: &mut S, id: &str, tx: &mut Tx) -> bool {
    let Some(live) = s.popup().shown.as_ref().filter(|m| m.menu.keeps_open(id)).and_then(|m| m.live.clone()) else {
        return false;
    };
    (live.toggle)(s, id, tx);
    let menu = (live.rows)(s);
    if let Some(shown) = s.popup_mut().shown.as_mut() {
        shown.menu = menu;
    }
    true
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
    open_drawn_inner(s, initial, Some(search), anchor.into(), tx, Box::new(pick), true);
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
    pick: PickFn<S>,
) {
    open_drawn_inner(s, initial, Some(search), anchor, tx, pick, true);
    s.popup_mut().query = TextEdit::new(value);
}

#[inline(never)]
fn open_drawn_inner<S: PopupHost + 'static>(
    s: &mut S,
    menu: Menu,
    search: Option<Search<S>>,
    anchor: PopupAnchor,
    tx: &mut Tx,
    pick: PickFn<S>,
    takes_focus: bool,
) {
    let has_search = search.is_some();
    // An editing field leaves focus to the menu, as Kobalte's menu takes it when it opens.
    let field_takes_keys = search.as_ref().is_some_and(|x| x.field.is_none());
    let plan = ops::begin_open_drawn(s, menu, has_search, field_takes_keys, takes_focus, &anchor, tx);
    s.popup_mut().shown = Some(Shown {
        menu: plan.menu,
        anchor,
        active: plan.active,
        subs: Vec::new(),
        takes_focus,
        opened: plan.opened,
        search,
        highlight: None,
        live: None,
        pick,
    });
    ops::finish_open_drawn(s, tx);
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

/// Closes the drawn menu as a press outside it would. Nothing when none is open.
pub fn dismiss<S: PopupHost + 'static>(s: &mut S, tx: &mut Tx) {
    close(s, None, focus::Reason::Outside, tx);
}

/// Closes the drawn menu as `Escape` or `Tab` would. Nothing when none is open.
pub fn dismiss_by_keys<S: PopupHost + 'static>(s: &mut S, tx: &mut Tx) {
    close(s, None, focus::Reason::Keys, tx);
}

/// A searchable menu's rows for what's typed now; when they changed, the first one it lists
/// lights (`list-machine.ts`: each result set opens on its first row).
#[inline(never)]
pub(super) fn refresh<S: PopupHost + 'static>(s: &mut S) {
    let Some(search) = s.popup().shown.as_ref().and_then(|m| m.search.clone()) else {
        return;
    };
    let s_ref: &S = s;
    let menu = (search.rows)(s_ref, &s_ref.popup().query.text);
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
pub(super) fn query_changed<S: PopupHost + 'static>(s: &mut S) {
    ops::query_changed(s);
}

/// Closes the drawn menu, answering `picked`, for `reason`; focus goes where the menu machine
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
    let Some(shown) = s.popup_mut().shown.take() else {
        return;
    };
    let holds_focus = shown.holds_focus();
    let restore_remembered = std::mem::take(&mut s.popup_mut().restore_remembered_on_key_close);
    let mut opened = shown.opened;
    if restore_remembered
        && reason == focus::Reason::Keys
        && matches!(opened.origin, focus::Origin::Trigger(_))
        && let Some(remembered) = s.popup().remembered.clone()
    {
        opened.origin = focus::Origin::Trigger(remembered);
    }
    let effect = ops::begin_close(s, holds_focus, opened, reason, tx);
    (shown.pick)(s, picked, tx);
    // A pick that opened another menu has focus where that put it, as Kobalte's restore finds
    // focus outside the menu and leaves it (menu.tsx:349-352); a field it focused through its
    // model wins over this anyway. A dialog it opened keeps focus too, and hands it back as a
    // web dialog opened from a menu item does (`Tx::return_focus`).
    ops::end_close(s, effect, tx);
}

/// Picks row `n`, if it's offered.
pub(super) fn choose<S: PopupHost + 'static>(s: &mut S, n: usize, tx: &mut Tx) {
    ops::choose(s, n, tx);
}

/// Picks row `m` of the first open submenu, if it's offered.
pub(super) fn choose_sub<S: PopupHost + 'static>(s: &mut S, m: usize, tx: &mut Tx) {
    ops::choose_at(s, 1, m, tx);
}

/// Picks row `m` of the menu `level` deep, if it's offered.
pub(super) fn choose_at<S: PopupHost + 'static>(s: &mut S, level: usize, m: usize, tx: &mut Tx) {
    ops::choose_at(s, level, m, tx);
}

/// Opens the root's row `n`'s submenu, lighting its first row when the keys opened it.
pub(super) fn open_sub<S: PopupHost + 'static>(s: &mut S, n: usize, keys: bool, tx: &mut Tx) {
    ops::open_sub_at(s, 0, n, keys, tx);
}

/// Opens row `n`'s submenu of the menu `level` deep, closing any open from its other rows.
pub(super) fn open_sub_at<S: PopupHost + 'static>(
    s: &mut S,
    level: usize,
    n: usize,
    keys: bool,
    tx: &mut Tx,
) {
    ops::open_sub_at(s, level, n, keys, tx);
}

/// Chooses the offered item drawn under window point `at` (a press that dragged from its menu
/// button and let go here, as Kobalte's items select on a release from any press origin).
/// False when no item is there.
pub(super) fn pick_at<S: PopupHost + 'static>(s: &mut S, at: [f32; 2], tx: &mut Tx) -> bool {
    ops::pick_at(s, at, tx)
}

/// The pointer entered or left row `n` of the menu `level` deep. Entering lights the row (or
/// defers while aiming at an open submenu) and focuses it without a ring, as Kobalte's menu items
/// do; leaving notifies the submenu aim machine without redrawing.
pub(super) fn hover_row<S: PopupHost + 'static>(
    s: &mut S,
    level: usize,
    n: usize,
    inside: bool,
    tx: &mut Tx,
) {
    ops::hover_row(s, level, n, inside, tx);
}

/// The pointer left a menu under an editing field: the row it lit goes dark, as a Kobalte item's
/// `onPointerLeave` does. A submenu open from it keeps its row.
pub(super) fn left<S: PopupHost + 'static>(s: &mut S, tx: &mut Tx) {
    ops::left(s, tx);
}

/// The pointer moved over the drawn menu, to `at` in window points. Only a pointer on its way into
/// a submenu acts on it; otherwise nothing redraws.
pub(super) fn moved<S: PopupHost + 'static>(s: &mut S, at: [f32; 2], tx: &mut Tx) {
    ops::moved(s, at, tx);
}
