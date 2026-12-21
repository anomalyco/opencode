//! The search dialog's type tabs: each one a mode, searching the query already typed.

use opencode_i18n::t;
use rune::{Direction, Key, KeyEvent, Mods, Tx};

use crate::{SwitcherHost, SwitcherMode, open_file_search, open_with_tx, scope, ui_direction};

/// The modes, in the order their tabs show.
pub(crate) const MODES: [SwitcherMode; 3] = [SwitcherMode::All, SwitcherMode::Sessions, SwitcherMode::Commands];

pub(crate) fn label(mode: SwitcherMode) -> &'static str {
    match mode {
        SwitcherMode::All => t!("navigation.setting.show.all"),
        SwitcherMode::Sessions => t!("home.sessions.search.sessions"),
        SwitcherMode::QuickOpen => t!("palette.group.projects"),
        SwitcherMode::Commands => t!("palette.group.commands"),
        SwitcherMode::Archived => t!("sidebar.inbox.section.archived"),
    }
}

/// Shows `mode`'s results for the query already typed. The field keeps the keys.
pub(crate) fn switch(host: &mut dyn SwitcherHost, mode: SwitcherMode, tx: &mut Tx) {
    match mode {
        // Search everything lists the open session's folder (`file.open`).
        SwitcherMode::All => open_file_search(host, tx),
        _ => {
            tx.instant();
            open_with_tx(host, mode, tx);
        }
    }
    tx.focus("switcher-input", false);
}

fn cycle(host: &mut dyn SwitcherHost, forward: bool, wrap: bool, tx: &mut Tx) {
    let last = MODES.len() - 1;
    let next = match (forward, MODES.iter().position(|mode| *mode == host.switcher().mode)) {
        (true, None) => Some(0),
        (false, None) => Some(last),
        (true, Some(at)) if at == last => wrap.then_some(0),
        (true, Some(at)) => Some(at + 1),
        (false, Some(0)) => wrap.then_some(last),
        (false, Some(at)) => Some(at - 1),
    };
    if let Some(next) = next {
        switch(host, MODES[next], tx);
    }
}

/// Tab / Shift+Tab cycle tabs without leaving the field (even mid-query). A plain Left or Right
/// with nowhere left to take the caret also changes the tab, as Claude's palette does: nothing is
/// selected, the caret is at the end the arrow points to, and the query reads the way the window
/// does (in mixed text the caret's next stop isn't the text's end). A held arrow changes it only
/// over an empty field, and stops at the last tab where a press goes round.
pub(crate) fn key(host: &mut dyn SwitcherHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !host.unified_search() || scope::picking(host) {
        return false;
    }
    if ev.key == Key::Tab && !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo) {
        cycle(host, !ev.mods.shift, true, tx);
        return true;
    }
    let rtl = ui_direction() == Direction::Rtl;
    let forward = match ev.key {
        Key::Right => !rtl,
        Key::Left => rtl,
        _ => return false,
    };
    let edit = &host.switcher().search;
    let held = tx.key_repeat();
    let end = if forward { edit.text.len() } else { 0 };
    let one_way = edit.text.chars().all(|c| !c.is_alphabetic() || is_rtl(c) == rtl);
    if ev.mods != Mods::NONE || edit.anchor != edit.focus || edit.focus != end || !one_way || (held && !edit.text.is_empty()) {
        return false;
    }
    cycle(host, forward, !held, tx);
    true
}

/// A letter of a right-to-left script: Hebrew, Arabic and their neighbours and presentation forms.
fn is_rtl(c: char) -> bool {
    matches!(c, '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}' | '\u{10800}'..='\u{10FFF}' | '\u{1E800}'..='\u{1EFFF}')
}
