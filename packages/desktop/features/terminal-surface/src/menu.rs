//! The terminal's context menu (right-click on its output, when the program doesn't read the
//! mouse): copy, paste, select all, find, quote into the composer, clear the screen. Desktop's
//! terminal has none; every native terminal does.

use opencode_i18n::t;
use rune::{PointerPress, Tx};
#[cfg(not(target_arch = "wasm32"))]
use terminal::SelectionOp;

#[cfg(target_arch = "wasm32")]
use crate::split_bridge::core_ops::{self, MenuCoreAction, QuoteSourceMode};
#[cfg(not(target_arch = "wasm32"))]
use crate::{input, ops};
use crate::{ContextMenuEntry, ContextMenuSpec, TerminalSurfaceHost, find};

pub fn open(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, press: PointerPress, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::menu_open(host, wk, tid, press, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        open_impl(host, wk, tid, press, tx);
    }
}

pub(crate) fn open_impl(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, press: PointerPress, tx: &mut Tx) {
    tx.instant();
    #[cfg(target_arch = "wasm32")]
    let Some(state) = core_ops::menu_selection(host, wk, tid) else {
        return;
    };
    #[cfg(target_arch = "wasm32")]
    let (selected, alt_screen) = (state.selected, state.alt_screen);
    #[cfg(not(target_arch = "wasm32"))]
    let Some((selected, alt_screen)) = ops::terminal_tab_mut(host, wk, tid)
        .map(|t| (t.session.selected_text(), t.session.peek().alt_screen))
    else {
        return;
    };
    let quotable = match selected.as_deref() {
        Some(s) => host.can_quote_terminal_selection(s),
        None => false,
    };
    let spec = ContextMenuSpec {
        label: t!("plugin.terminal.tab.title"),
        entries: vec![
            ContextMenuEntry::Item { id: "copy", label: t!("desktop.menu.copy"), enabled: selected.is_some() },
            ContextMenuEntry::Item { id: "paste", label: t!("desktop.menu.paste"), enabled: true },
            ContextMenuEntry::Item { id: "select-all", label: t!("desktop.menu.selectAll"), enabled: true },
            ContextMenuEntry::Separator,
            ContextMenuEntry::Item { id: "find", label: t!("rune.terminal.find"), enabled: true },
            ContextMenuEntry::Item { id: "quote", label: t!("plugin.terminal.quote.add"), enabled: quotable },
            ContextMenuEntry::Separator,
            ContextMenuEntry::Item { id: "clear", label: t!("common.clear"), enabled: !alt_screen },
        ],
    };
    let (wk, tid) = (wk.to_owned(), tid.to_owned());
    host.open_context_menu(
        spec,
        press,
        tx,
        Box::new(move |host, pick, tx| match pick {
            Some("copy") => {
                #[cfg(target_arch = "wasm32")]
                core_ops::menu_action(host, &wk, &tid, MenuCoreAction::Copy, tx);
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(t) = ops::terminal_tab_mut(host, &wk, &tid) {
                    input::copy_selection(&t.session, tx);
                }
            }
            Some("paste") => host.read_clipboard_for_paste(wk, tid, tx),
            Some("select-all") => {
                #[cfg(target_arch = "wasm32")]
                core_ops::menu_action(host, &wk, &tid, MenuCoreAction::SelectAll, tx);
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(t) = ops::terminal_tab_mut(host, &wk, &tid) {
                    t.session.select(SelectionOp::All);
                }
            }
            Some("find") => find::open_impl(host, &wk, &tid),
            Some("quote") => {
                #[cfg(target_arch = "wasm32")]
                let text = core_ops::take_selection_quote(host, &wk, &tid, QuoteSourceMode::Preserve)
                    .map(|(text, _)| text);
                #[cfg(not(target_arch = "wasm32"))]
                let text = ops::terminal_tab_mut(host, &wk, &tid).and_then(|t| {
                    let text = t.session.selected_text()?;
                    t.session.select(SelectionOp::Clear);
                    Some(text)
                });
                if let Some(text) = text {
                    host.quote_terminal_selection(&text, None, tx);
                }
            }
            // Clear the visible primary screen (keeping the active prompt row) and scrollback;
            // disabled and ignored on the alternate screen so full-screen programs stay intact.
            Some("clear") => {
                #[cfg(target_arch = "wasm32")]
                core_ops::menu_action(host, &wk, &tid, MenuCoreAction::ClearScreen, tx);
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(t) = ops::terminal_tab_mut(host, &wk, &tid) {
                    t.session.clear_screen();
                }
            }
            _ => {}
        }),
    );
}
