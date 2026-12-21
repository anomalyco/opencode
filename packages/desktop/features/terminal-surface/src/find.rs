//! Finding text in a terminal's screen and scrollback: Ctrl+F (⌘F), or Ctrl+Shift+F while a
//! program runs full screen (it keeps Ctrl+F: vim and less page with it). The bar shares
//! [`opencode_ui::find_bar`] chrome and sits at the pane's top right; the worker runs
//! libghostty-vt's own search (`crates/terminal/src/find.rs`), so it follows output as it arrives.
//! Enter / ⌘G goes to the next older match, Shift+Enter / ⇧⌘G to the newer one, Escape closes.

use opencode_ui::find_bar::{chrome, close_button_shell, input_base, step_button_shell};
use opencode_ui::keymap::{Bind, is_bare_escape};
use opencode_ui::palette::Pal;
use rune::{El, Key, KeyEvent, TextEdit, Tx};
use terminal::TerminalSnapshot;

use crate::{TerminalSurfaceHost, TerminalTab, ops};

/// Opens terminal `tid`'s find bar with the keyboard in it, holding the selection as its query
/// when there's a short one.
pub fn open(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::find_open(host, wk, tid);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        open_impl(host, wk, tid);
    }
}

pub(crate) fn open_impl(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    let Some(t) = ops::terminal_tab_mut(host, wk, tid) else { return };
    let mut field = t.find.take().unwrap_or_default();
    if let Some(sel) = t.session.selected_text().filter(|s| !s.contains('\n') && s.len() <= 200) {
        field = TextEdit::new(sel);
        t.session.find(Some(field.text.clone()));
    }
    field.focused = true;
    t.find = Some(field);
}

fn close(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, tx: &mut Tx) {
    tx.instant();
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        t.find = None;
        t.session.find(None);
    }
    ops::focus_terminal_surface(host);
}

fn step(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, older: bool, tx: &mut Tx) {
    tx.instant();
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        if let Some(field) = t.find.as_mut() {
            field.focused = true;
        }
        t.session.find_step(older);
    }
    tx.focus("terminal-find-input", false);
}

fn on_change(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, tx: &mut Tx) {
    tx.instant();
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        let needle = t.find.as_ref().map(|f| f.text.clone());
        t.session.find(needle);
    }
}

fn key(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(t) = ops::terminal_tab_mut(host, wk, tid) else { return false };
    if t.find.as_ref().is_some_and(TextEdit::is_composing) {
        return false;
    }
    if is_bare_escape(ev, tx) {
        close(host, wk, tid, tx);
        return true;
    }
    if Bind::FindNext.matches_tx(ev, tx) {
        tx.instant();
        t.session.find_step(true);
        return true;
    }
    if Bind::FindPrev.matches_tx(ev, tx) {
        tx.instant();
        t.session.find_step(false);
        return true;
    }
    let m = ev.mods;
    match ev.key {
        Key::Escape => {
            close(host, wk, tid, tx);
            true
        }
        Key::Enter | Key::Down | Key::Up if !m.alt && !m.cmd && !m.ctrl => {
            tx.instant();
            // Older output is up the screen: Enter and Down go there, as from a prompt.
            t.session.find_step(!(m.shift || ev.key == Key::Up));
            true
        }
        _ => false,
    }
}

/// The bar over terminal `tab`, while it's open.
pub fn bar<H: TerminalSurfaceHost + 'static>(
    p: &Pal,
    wk: &str,
    tab: &TerminalTab,
    snap: &TerminalSnapshot,
) -> Option<El> {
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::find_bar::<H>(p, wk, tab, snap)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        bar_impl::<H>(p, wk, tab, snap)
    }
}

pub(crate) fn bar_impl<H: TerminalSurfaceHost + 'static>(
    p: &Pal,
    wk: &str,
    tab: &TerminalTab,
    snap: &TerminalSnapshot,
) -> Option<El> {
    let field = tab.find.as_ref()?;
    let view = snap.find.as_ref();
    let total = view.map_or(0, |v| v.total);
    let count = (!field.text.is_empty()).then(|| {
        let shown = view.and_then(|v| v.selected).map_or(0, |i| i + 1);
        format!("{shown}/{total}")
    });
    let (wk_edit, tid_edit) = (wk.to_owned(), tab.id.clone());
    let (wk_change, tid_change) = (wk.to_owned(), tab.id.clone());
    let (wk_key, tid_key) = (wk.to_owned(), tab.id.clone());
    let (wk_prev, tid_prev) = (wk.to_owned(), tab.id.clone());
    let (wk_next, tid_next) = (wk.to_owned(), tab.id.clone());
    let (wk_close, tid_close) = (wk.to_owned(), tab.id.clone());
    let input = input_base(p, "terminal-find", field, opencode_i18n::t!("rune.terminal.find"), false)
        .on_edit(move |s: &mut H| s.terminal_mut().find_field_mut(&wk_edit, &tid_edit))
        .on_input_change(move |s: &mut H, tx: &mut Tx| on_change(s, &wk_change, &tid_change, tx))
        .on_input_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| key(s, &wk_key, &tid_key, ev, tx));
    let enabled = total > 0;
    let prev_btn = {
        let b = step_button_shell(p, "terminal-find", true, enabled);
        if enabled {
            b.on_press(move |s: &mut H, tx: &mut Tx| step(s, &wk_prev, &tid_prev, false, tx))
        } else {
            b
        }
    };
    let next_btn = {
        let b = step_button_shell(p, "terminal-find", false, enabled);
        if enabled {
            b.on_press(move |s: &mut H, tx: &mut Tx| step(s, &wk_next, &tid_next, true, tx))
        } else {
            b
        }
    };
    let close_btn = close_button_shell(p, "terminal-find")
        .on_press(move |s: &mut H, tx: &mut Tx| close(s, &wk_close, &tid_close, tx));
    Some(chrome(p, "terminal-find", "terminal-find", Some(8.0), field.focused, count, input, [prev_btn, next_btn], close_btn))
}
