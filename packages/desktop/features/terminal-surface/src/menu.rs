//! The terminal's context menu (right-click on its output, when the program doesn't read the
//! mouse): copy, paste, select all, find, quote into the composer, clear the screen. Desktop's
//! terminal has none; every native terminal does.

use opencode_i18n::t;
use rune::{PointerPress, Tx};
use terminal::SelectionOp;

use crate::grid::quote::QuoteSourceMode;
#[cfg(target_arch = "wasm32")]
use crate::split_bridge::core_ops;
use crate::{ContextMenuEntry, ContextMenuSpec, TerminalSurfaceHost, find, input, ops};

/// Selection / screen action applied to a terminal tab by `menu::open_impl`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuCoreAction {
    Copy,
    SelectAll,
    ClearScreen,
}

/// Selection text and alt-screen flag read when building the terminal viewport context menu.
pub(crate) struct MenuSelection {
    pub(crate) selected: Option<String>,
    pub(crate) alt_screen: bool,
}

pub(crate) fn selection_core(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) -> Option<MenuSelection> {
    ops::terminal_tab_mut(host, wk, tid).map(|t| MenuSelection {
        selected: t.session.selected_text(),
        alt_screen: t.session.peek().alt_screen,
    })
}

pub(crate) fn action_core(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    action: MenuCoreAction,
    tx: &mut Tx,
) {
    let Some(t) = ops::terminal_tab_mut(host, wk, tid) else { return };
    match action {
        MenuCoreAction::Copy => input::copy_selection(&t.session, tx),
        MenuCoreAction::SelectAll => t.session.select(SelectionOp::All),
        MenuCoreAction::ClearScreen => t.session.clear_screen(),
    }
}

fn dispatch_action(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, action: MenuCoreAction, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    core_ops::menu_action(host, wk, tid, action, tx);
    #[cfg(not(target_arch = "wasm32"))]
    action_core(host, wk, tid, action, tx);
}

pub fn open(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, press: PointerPress, selecting_word: bool, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::menu_open(host, wk, tid, press, selecting_word, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        open_impl(host, wk, tid, press, selecting_word, tx);
    }
}

pub(crate) fn open_impl(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, press: PointerPress, selecting_word: bool, tx: &mut Tx) {
    tx.instant();
    #[cfg(target_arch = "wasm32")]
    let Some(state) = core_ops::menu_selection(host, wk, tid) else {
        return;
    };
    #[cfg(not(target_arch = "wasm32"))]
    let Some(state) = selection_core(host, wk, tid) else {
        return;
    };
    let (selected, alt_screen) = (state.selected, state.alt_screen);
    let quotable = match selected.as_deref() {
        Some(s) => host.can_quote_terminal_selection(s),
        None => false,
    };
    let spec = ContextMenuSpec {
        label: t!("plugin.terminal.tab.title"),
        entries: vec![
            // The worker applies a long press's word selection asynchronously. Copy reads it at pick time.
            ContextMenuEntry::Item { id: "copy", label: t!("desktop.menu.copy"), enabled: selecting_word || selected.is_some() },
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
        Box::new(move |host, pick, tx| {
            // A click in the viewport padding has the side panel as its focus target.
            // Return terminal actions and Escape to the screen, leaving outside clicks alone.
            if matches!(pick, Some("copy" | "paste" | "select-all" | "clear")) || (pick.is_none() && tx.by_keys()) {
                tx.focus(crate::grid::SCREEN_KEY, tx.by_keys());
            }
            match pick {
                Some("copy") => dispatch_action(host, &wk, &tid, MenuCoreAction::Copy, tx),
                Some("paste") => host.read_clipboard_for_paste(wk, tid, tx),
                Some("select-all") => dispatch_action(host, &wk, &tid, MenuCoreAction::SelectAll, tx),
                Some("find") => find::open_impl(host, &wk, &tid),
                Some("quote") => {
                    #[cfg(target_arch = "wasm32")]
                    let taken = core_ops::take_selection_quote(host, &wk, &tid, QuoteSourceMode::Preserve);
                    #[cfg(not(target_arch = "wasm32"))]
                    let taken = crate::grid::quote::take_selection(host, &wk, &tid, QuoteSourceMode::Preserve);
                    if let Some((text, _)) = taken {
                        host.quote_terminal_selection(&text, None, tx);
                    }
                }
                // Clear the visible primary screen (keeping the active prompt row) and scrollback;
                // disabled and ignored on the alternate screen so full-screen programs stay intact.
                Some("clear") => dispatch_action(host, &wk, &tid, MenuCoreAction::ClearScreen, tx),
                _ => {}
            }
        }),
    );
}
