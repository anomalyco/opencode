//! Session header Find bar (`TimelineSearchBar`) and native Edit menu items.

use opencode_ui::find_bar::{chrome, close_button_shell, input_base, step_button_shell};
use opencode_ui::keymap::Bind;
use rune::{El, MenuItem, Tx};
use session_view::palette::Pal;

use crate::FindHost;

/// The session header's Find bar (`TimelineSearchBar`).
pub fn bar<H: FindHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    let find = s.find();
    if !find.is_open() {
        return None;
    }
    let total = find.count();
    let count = (!find.input.text.is_empty()).then(|| {
        let shown = if total > 0 { find.active_index() + 1 } else { 0 };
        // Until the worker has matched the rows off screen, the total isn't known.
        if find.counting() { format!("{shown}/…") } else { format!("{shown}/{total}") }
    });
    let input = input_base(p, "find", &find.input, opencode_i18n::t!("session.search.placeholder"), s.spellcheck())
        .on_edit(|s: &mut H| &mut s.find_mut().input)
        .on_input_change(|s: &mut H, tx: &mut Tx| crate::typed(s, tx))
        .on_input_key(|s: &mut H, ev, tx| crate::input_key(s, ev, tx));
    let close = close_button_shell(p, "find").on_press_tx(|s: &mut H, tx: &mut Tx| crate::close(s, tx));
    let enabled = total > 0;
    let step = |up: bool| {
        let b = step_button_shell(p, "find", up, enabled);
        if enabled {
            b.on_press_tx(move |s: &mut H, tx: &mut Tx| {
                // Keep focus in the Find field when stepping by pointer (`onMouseDown -> preventDefault`).
                s.find_mut().input.focused = true;
                tx.focus("find-input", false);
                crate::step(s, if up { -1 } else { 1 }, tx);
            })
        } else {
            b
        }
    };
    Some(chrome(p, "find-bar", "find", None, find.input.focused, count, input, [step(true), step(false)], close))
}

fn keyed<H: 'static>(item: MenuItem<H>, bind: Bind) -> MenuItem<H> {
    match bind.shortcut() {
        Some(keys) => item.key_equivalent(keys),
        None => item,
    }
}

/// Native macOS Edit menu items (`keys_first` so focused fields and `on_key` see them first),
/// with the keys their commands have now: a group after Select All, ahead of the items AppKit
/// adds to the menu's end (AutoFill, Dictation, Emoji & Symbols).
pub fn menu_items<H: FindHost + 'static>() -> Vec<MenuItem<H>> {
    let item = |title, id, key: Bind, f: fn(&mut H, &mut Tx)| {
        keyed(MenuItem::new(title, f).id(id).menu("Edit").after("selectAll:"), key).keys_first()
    };
    [
        MenuItem::separator().menu("Edit").after("selectAll:"),
        item(opencode_i18n::t!("rune.menu.edit.find"), "Edit/Find", Bind::Find, |s, tx| crate::open_from_menu(s, tx)),
        item(opencode_i18n::t!("rune.menu.edit.findNext"), "Edit/FindNext", Bind::FindNext, |s, tx| crate::step(s, 1, tx)),
        item(opencode_i18n::t!("rune.menu.edit.findPrevious"), "Edit/FindPrevious", Bind::FindPrev, |s, tx| crate::step(s, -1, tx)),
    ]
    .into()
}
