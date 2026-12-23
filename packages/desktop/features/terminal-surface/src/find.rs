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

pub(crate) fn open_core(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    let Some(t) = ops::terminal_tab_mut(host, wk, tid) else { return };
    let mut field = t.find.take().unwrap_or_default();
    if let Some(sel) = t.session.selected_text().filter(|s| !s.contains('\n') && s.len() <= 200) {
        field = TextEdit::new(sel);
        t.session.find(Some(field.text.clone()));
    }
    field.focused = true;
    t.find = Some(field);
}

pub(crate) fn close_core(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        t.find = None;
        t.session.find(None);
    }
    ops::focus_terminal_surface(host);
}

pub(crate) fn step_core(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, focus_field: bool, older: bool) {
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        if focus_field && let Some(field) = t.find.as_mut() {
            field.focused = true;
        }
        t.session.find_step(older);
    }
}

pub(crate) fn sync_query_core(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        let needle = t.find.as_ref().map(|f| f.text.clone());
        t.session.find(needle);
    }
}

pub(crate) fn is_composing_core(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) -> Option<bool> {
    let t = ops::terminal_tab_mut(host, wk, tid)?;
    Some(t.find.as_ref().is_some_and(TextEdit::is_composing))
}

pub(crate) fn wire_edit_core<H: TerminalSurfaceHost + 'static>(input: El, wk: String, tid: String) -> El {
    input.on_edit(move |s: &mut H| s.terminal_mut().find_field_mut(&wk, &tid))
}

pub(crate) fn open_impl(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    #[cfg(target_arch = "wasm32")]
    crate::split_bridge::core_ops::find_open(host, wk, tid);
    #[cfg(not(target_arch = "wasm32"))]
    open_core(host, wk, tid);
}

fn close(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, tx: &mut Tx) {
    tx.instant();
    #[cfg(target_arch = "wasm32")]
    crate::split_bridge::core_ops::find_close(host, wk, tid);
    #[cfg(not(target_arch = "wasm32"))]
    close_core(host, wk, tid);
}

fn step_only(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, focus_field: bool, older: bool) {
    #[cfg(target_arch = "wasm32")]
    crate::split_bridge::core_ops::find_step(host, wk, tid, focus_field, older);
    #[cfg(not(target_arch = "wasm32"))]
    step_core(host, wk, tid, focus_field, older);
}

fn step(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, older: bool, tx: &mut Tx) {
    tx.instant();
    step_only(host, wk, tid, true, older);
    tx.focus("terminal-find-input", false);
}

fn on_change(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, tx: &mut Tx) {
    tx.instant();
    #[cfg(target_arch = "wasm32")]
    crate::split_bridge::core_ops::find_sync_query(host, wk, tid);
    #[cfg(not(target_arch = "wasm32"))]
    sync_query_core(host, wk, tid);
}

fn is_composing(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) -> Option<bool> {
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::core_ops::find_is_composing(host, wk, tid)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        is_composing_core(host, wk, tid)
    }
}

fn key(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(composing) = is_composing(host, wk, tid) else { return false };
    if composing {
        return false;
    }
    if is_bare_escape(ev, tx) {
        close(host, wk, tid, tx);
        return true;
    }
    if Bind::FindNext.matches_tx(ev, tx) {
        tx.instant();
        step_only(host, wk, tid, false, true);
        return true;
    }
    if Bind::FindPrev.matches_tx(ev, tx) {
        tx.instant();
        step_only(host, wk, tid, false, false);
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
            step_only(host, wk, tid, false, !(m.shift || ev.key == Key::Up));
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

trait FindHost: 'static {
    fn wire_edit(input: El, wk: String, tid: String) -> El;
    fn run(&mut self, f: impl FnOnce(&mut dyn TerminalSurfaceHost));
    fn run_key(&mut self, f: impl FnOnce(&mut dyn TerminalSurfaceHost) -> bool) -> bool;
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> FindHost for H {
    fn wire_edit(input: El, wk: String, tid: String) -> El {
        crate::split_bridge::core_ops::wire_find_edit(input, wk, tid)
    }

    fn run(&mut self, f: impl FnOnce(&mut dyn TerminalSurfaceHost)) {
        crate::split_bridge::core_ops::with_host_mut(self, f);
    }

    fn run_key(&mut self, f: impl FnOnce(&mut dyn TerminalSurfaceHost) -> bool) -> bool {
        crate::split_bridge::core_ops::with_host_mut_or(self, false, f)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<H: TerminalSurfaceHost + 'static> FindHost for H {
    fn wire_edit(input: El, wk: String, tid: String) -> El {
        wire_edit_core::<H>(input, wk, tid)
    }

    fn run(&mut self, f: impl FnOnce(&mut dyn TerminalSurfaceHost)) {
        f(self);
    }

    fn run_key(&mut self, f: impl FnOnce(&mut dyn TerminalSurfaceHost) -> bool) -> bool {
        f(self)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn bar_impl<H: 'static>(
    p: &Pal,
    wk: &str,
    tab: &TerminalTab,
    snap: &TerminalSnapshot,
) -> Option<El> {
    bar_inner::<H>(p, wk, tab, snap)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn bar_impl<H: TerminalSurfaceHost + 'static>(
    p: &Pal,
    wk: &str,
    tab: &TerminalTab,
    snap: &TerminalSnapshot,
) -> Option<El> {
    bar_inner::<H>(p, wk, tab, snap)
}

fn bar_inner<H: FindHost>(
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
    let input = H::wire_edit(
        input_base(p, "terminal-find", field, opencode_i18n::t!("rune.terminal.find"), false),
        wk_edit,
        tid_edit,
    )
    .on_input_change(move |s: &mut H, tx: &mut Tx| s.run(|h| on_change(h, &wk_change, &tid_change, tx)))
    .on_input_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| s.run_key(|h| key(h, &wk_key, &tid_key, ev, tx)));
    let enabled = total > 0;
    let prev_btn = {
        let b = step_button_shell(p, "terminal-find", true, enabled);
        if enabled {
            b.on_press(move |s: &mut H, tx: &mut Tx| s.run(|h| step(h, &wk_prev, &tid_prev, false, tx)))
        } else {
            b
        }
    };
    let next_btn = {
        let b = step_button_shell(p, "terminal-find", false, enabled);
        if enabled {
            b.on_press(move |s: &mut H, tx: &mut Tx| s.run(|h| step(h, &wk_next, &tid_next, true, tx)))
        } else {
            b
        }
    };
    let close_btn = close_button_shell(p, "terminal-find")
        .on_press(move |s: &mut H, tx: &mut Tx| s.run(|h| close(h, &wk_close, &tid_close, tx)));
    Some(chrome(p, "terminal-find", "terminal-find", Some(8.0), field.focused, count, input, [prev_btn, next_btn], close_btn))
}
