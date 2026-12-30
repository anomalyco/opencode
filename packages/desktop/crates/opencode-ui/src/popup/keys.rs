//! A drawn menu's keys, as Kobalte's menus take them from the item that holds focus.

use rune::{Key, KeyEvent, Tx};

use super::menu::{Menu, key_at};
use super::state::ops::{PopupOps, choose_at, focus_lit, open_sub_at};
use super::{PopupHost, focus};

/// The drawn menu's keys: Up/Down/Home/End light a row, a letter lights the next one it starts,
/// Right or Enter opens a submenu and Left closes it, Enter or Space picks, Esc and Tab dismiss.
/// It takes every key while it's open.
pub fn key<S: PopupHost + 'static>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    key_ops(s, ev, tx)
}

#[inline(never)]
fn key_ops(s: &mut dyn PopupOps, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // While `popup_menus` is still downloading, allow only Escape or Tab to cancel the pending
    // menu (matching the loaded handler) and swallow other keys without navigating or choosing in
    // an invisible list (or leaking beneath the loading scrim).
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !super::split::is_ready() {
        if !s.is_open() {
            return false;
        }
        if matches!(ev.key, Key::Escape | Key::Tab) {
            s.close(None, focus::Reason::Keys, tx);
        }
        return true;
    }
    // A search field takes the keys while the menu is open; an editing field only while it has focus.
    let (has_search, has_field) = s.shown().map_or((false, false), |m| (m.has_search, m.has_field));
    let nav_step = crate::popover::nav_step_tx(ev, false, tx);
    if has_search && (!has_field || s.query_focused()) {
        if s.is_composing() {
            return false;
        }
        s.refresh();
        // Typing and moving in the search field are the field's; the rest move in the menu.
        // An editing field keeps Return, which a search field gives to the lit row.
        let editing = s.shown().is_some_and(|m| m.has_field);
        let field = nav_step.is_none()
            && (!matches!(ev.key, Key::Escape | Key::Tab | Key::PageUp | Key::PageDown | Key::Enter)
                || (editing && ev.key == Key::Enter));
        if field {
            return false;
        }
    }
    if !s.is_open() {
        return false;
    }
    // A touch field menu leaves focus in the active field; dismiss it on typing so the key passes
    // through to the editor instead of being swallowed by menu navigation.
    if s.shown().is_some_and(|m| m.menu.keep_focus) && !matches!(ev.key, Key::Escape | Key::Tab) {
        s.close(None, focus::Reason::Outside, tx);
        return false;
    }
    // The keys move in the deepest open menu with a lit row.
    let level = s.key_level();
    let lit = s.active_at(level);
    let opens_lit = lit.is_some_and(|n| s.menu_at(level).is_some_and(|m| m.sub_at(n).is_some()));
    // Submenus open toward the end of the line: to the left in a right-to-left window, where Left
    // opens one and Right goes back.
    const LEFT: Key = Key::Left;
    const RIGHT: Key = Key::Right;
    let key = match (&ev.key, opencode_i18n::direction() == opencode_i18n::Direction::Rtl) {
        (Key::Left, true) => &RIGHT,
        (Key::Right, true) => &LEFT,
        (k, _) => k,
    };
    match key {
        Key::Escape | Key::Tab => {
            s.close(None, focus::Reason::Keys, tx);
            return true;
        }
        Key::Left if level > 0 => {
            if s.is_open()
                && let Some(shown) = s.shown_mut()
            {
                shown.subs.truncate(level - 1);
            }
            s.submenu_cell().set(super::submenu::State::Steady);
            tx.instant();
            focus_lit(s, level - 1, true, tx);
            return true;
        }
        Key::Right => {
            if let Some(n) = lit.filter(|_| opens_lit) {
                open_sub_at(s, level, n, true, tx);
                tx.instant();
                focus_lit(s, level + 1, true, tx);
            }
            return true;
        }
        Key::Enter | Key::Text(_) if is_space_or_enter(&ev.key) => {
            match lit {
                Some(n) if opens_lit => {
                    open_sub_at(s, level, n, true, tx);
                    tx.instant();
                    focus_lit(s, level + 1, true, tx);
                }
                Some(n) => choose_at(s, level, n, tx),
                None => {}
            }
            return true;
        }
        _ => {}
    }
    let next_move = s.menu_at(level).and_then(|menu| {
        let next = step(menu, lit, ev, nav_step)?;
        let id = menu.item_at(next).map(|i| i.id.clone());
        let key = key_at(menu, next);
        Some((next, id, key))
    });
    let Some((next, id, key)) = next_move else { return true };
    if s.is_open() && s.set_active_and_prune_sub(level, next) {
        s.submenu_cell().set(super::submenu::State::Steady);
    }
    if let Some(id) = id
        && level == 0
        && lit != Some(next)
    {
        s.notify_highlight(&id);
    }
    if let Some(key) = key {
        tx.scroll_into_view(key);
    }
    tx.instant();
    focus_lit(s, level, true, tx);
    true
}

/// The row `key` lights in `menu`, from row `active`: arrows step and wrap, Home and End go to
/// the ends, a letter goes to the next row it starts. None for any other key.
fn step(menu: &Menu, active: Option<usize>, ev: &KeyEvent, nav_step: Option<i64>) -> Option<usize> {
    let offered = menu.offered();
    let at = active.and_then(|a| offered.iter().position(|&n| n == a));
    let last = offered.len().saturating_sub(1);
    let i = if let Some(dir) = nav_step {
        if dir > 0 {
            at.map_or(0, |i| if i >= last { 0 } else { i + 1 })
        } else {
            at.map_or(last, |i| if i == 0 { last } else { i - 1 })
        }
    } else {
        match &ev.key {
            Key::Home | Key::PageUp => 0,
            Key::End | Key::PageDown => last,
            Key::Text(t) if !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt => {
                let ch = t.chars().next()?;
                let starts = |&&n: &&usize| {
                    menu.title_at(n).is_some_and(|title| {
                        let mut tc = title.chars().flat_map(char::to_lowercase);
                        ch.to_lowercase().all(|lc| tc.next() == Some(lc))
                    })
                };
                let after = at.map_or(0, |i| i + 1);
                let n = offered.iter().skip(after).find(starts).or_else(|| offered.iter().find(starts))?;
                offered.iter().position(|o| o == n)?
            }
            _ => return None,
        }
    };
    offered.get(i).copied()
}

fn is_space_or_enter(key: &Key) -> bool {
    matches!(key, Key::Enter) || matches!(key, Key::Text(t) if t == " ")
}
