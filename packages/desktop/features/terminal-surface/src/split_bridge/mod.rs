//! Thin `wasm32` forwarders for terminal overlay, find, menu, narrow, touch-key, quote, and link
//! helpers after `terminal_overlays` folded into the `terminal_surface` chunk.
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-terminal-surface`
//! has no `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_for`] inside `register_global_hooks` (before Frame 0 on
//! unsplit web builds, and inside `load_terminal_surface_module` before returning
//! `TerminalSurfaceModule` on split builds) to register the five erased [`TerminalSurfaceHost`]
//! callbacks, while the remaining helpers forward directly to their crate-local implementations.

#![forbid(unsafe_code)]

pub(crate) mod core_ops;

pub use self::core_ops::install_for;

use opencode_kit::persistent_pty::PersistentPtyInfo;
use opencode_ui::palette::Pal;
use rune::machine::Attempt;
use rune::{Cx, El, PointerPress, Tx};
use terminal::TerminalSnapshot;

use crate::grid::QuoteSource;
use crate::grid::quote;
use crate::{TerminalSurfaceHost, TerminalTab, find, links, menu, narrow, osc8, paste, rename, touch_keys};

/// Constant overlay generation (always `0` now that overlays load with `terminal_surface`).
#[inline]
pub fn version() -> u64 {
    0
}

#[inline]
pub(crate) fn cancel_pending_ephemeral(_host: &mut dyn TerminalSurfaceHost, _tx: &mut Tx) -> bool {
    false
}

#[inline]
pub(crate) fn cancel_on_tab_change(_ws_key: &str) {}

#[inline]
pub(crate) fn cancel_for_tab(_ws_key: &str, _tab_id: &str) {}

#[inline]
pub(crate) fn request_overlay() {}

#[inline]
pub(crate) fn find_open(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    find::open_impl(host, wk, tid);
}

#[inline]
pub(crate) fn find_bar<H: TerminalSurfaceHost + 'static>(
    p: &Pal,
    wk: &str,
    tab: &TerminalTab,
    snap: &TerminalSnapshot,
) -> Option<El> {
    find::bar_impl::<H>(p, wk, tab, snap)
}

#[inline]
pub(crate) fn menu_open(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    press: PointerPress,
    selecting_word: bool,
    tx: &mut Tx,
) {
    menu::open_impl(host, wk, tid, press, selecting_word, tx);
}

#[inline]
pub(crate) fn osc8_dialog<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    osc8::dialog_any(s, p, cx)
}

#[inline]
pub(crate) fn osc8_answer(host: &mut dyn TerminalSurfaceHost, open: bool, tx: &mut Tx) {
    if open {
        osc8::answer_impl(host, true, tx);
    } else {
        osc8::dismiss_unloaded(host, tx);
    }
}

#[inline]
pub(crate) fn paste_dialog<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    cx: &Cx<H>,
    _raw: &str,
) -> Vec<El> {
    paste::dialog_any(s, p, cx)
}

#[inline]
pub(crate) fn paste_answer(host: &mut dyn TerminalSurfaceHost, send: bool, tx: &mut Tx) {
    if send {
        paste::answer_paste_impl(host, true, tx);
    } else {
        paste::dismiss_unloaded(host, tx);
    }
}

#[inline]
pub(crate) fn touch_keys_bar<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    wk: &str,
    tab_id: &str,
) -> El {
    touch_keys::bar_any::<H>(s, p, wk, tab_id)
}

#[inline]
pub(crate) fn narrow_view<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, sid: &str) -> El {
    narrow::view_any::<H>(s, p, sid)
}

#[inline]
pub(crate) fn quote_bar(p: &Pal, ws_key: &str, tab_id: &str, cell: (f32, f32)) -> Option<El> {
    core_ops::quote_bar(p, ws_key, tab_id, cell)
}

#[inline]
pub(crate) fn quote_origin(
    snap: &TerminalSnapshot,
    source: QuoteSource,
    cell_h: f32,
    row_offset: u16,
) -> Option<El> {
    quote::origin_impl(snap, source, cell_h, row_offset)
}

#[inline]
pub(crate) fn links_follow(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    pos: (u16, u16),
    flags: (bool, bool),
    tx: &mut Tx,
) {
    links::follow_with_flags(host, wk, tid, pos, flags, tx);
}

#[inline]
pub(crate) fn rename_field<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    id: &str,
) -> Option<El> {
    rename::field(s, p, id)
}

#[inline]
pub(crate) fn rename_menu(
    host: &mut dyn TerminalSurfaceHost,
    id: &str,
    press: PointerPress,
    tx: &mut Tx,
) {
    rename::menu(host, id, press, tx);
}

#[inline]
pub(crate) fn rename_start(
    host: &mut dyn TerminalSurfaceHost,
    id: &str,
    source: rename::Source,
    tx: &mut Tx,
) {
    rename::start(host, id, source, tx);
}

#[inline]
pub(crate) fn rename_poll(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    rename::poll(host, tx)
}

#[inline]
pub(crate) fn apply_rename_reply(
    host: &mut dyn TerminalSurfaceHost,
    ws: &str,
    id: &str,
    attempt: Attempt,
    answer: Result<PersistentPtyInfo, String>,
    tx: &mut Tx,
) {
    rename::apply_rename_reply(host, ws, id, attempt, answer, tx);
}
