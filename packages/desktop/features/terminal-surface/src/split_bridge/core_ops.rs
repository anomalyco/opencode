//! Erased five-callback [`TerminalSurfaceHost`] adapter and direct `wasm32` forwarders used by
//! `terminal_surface`-resident overlay, find, menu, narrow, touch-key, quote, and link helpers.
//!
//! Compiled strictly under `target_arch = "wasm32"` via `super::split_bridge`. Only
//! [`install_for`] populates the zero-initialized thread-local table; every reader returns a safe
//! no-op, `None`, or empty element without panicking if called before install.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;

use opencode_ui::palette::Pal;
use rune::{El, Tx, el};
use terminal::KeyInput;

use crate::grid::QuotePlace;
use crate::grid::quote::{self, QuoteSourceMode};
use crate::links::{self, ResolvedLink};
use crate::menu::{self, MenuCoreAction, MenuSelection};
use crate::narrow::{self, NarrowState};
use crate::{CtrlLatch, TerminalSurfaceHost, find, ops, paste, side_ops, touch_keys};

type AsHostFn = fn(&dyn Any) -> Option<&dyn TerminalSurfaceHost>;
type AsHostMutFn = fn(&mut dyn Any) -> Option<&mut dyn TerminalSurfaceHost>;
type WireFindEditFn = fn(El, String, String) -> El;
type RenderNarrowPaneFn = fn(&dyn Any, &Pal, &str, &str, (f32, f32), bool) -> El;
type QuoteBarFn = fn(&Pal, &str, &str, (f32, f32)) -> El;

#[derive(Clone, Copy)]
struct HostOps {
    as_host: AsHostFn,
    as_host_mut: AsHostMutFn,
    wire_find_edit: WireFindEditFn,
    render_narrow_pane: RenderNarrowPaneFn,
    quote_bar: QuoteBarFn,
}

thread_local! {
    static HOST_OPS: Cell<Option<HostOps>> = const { Cell::new(None) };
}

fn as_host_impl<H: TerminalSurfaceHost + 'static>(
    host: &dyn Any,
) -> Option<&dyn TerminalSurfaceHost> {
    host.downcast_ref::<H>().map(|s| s as &dyn TerminalSurfaceHost)
}

fn as_host_mut_impl<H: TerminalSurfaceHost + 'static>(
    host: &mut dyn Any,
) -> Option<&mut dyn TerminalSurfaceHost> {
    host.downcast_mut::<H>().map(|s| s as &mut dyn TerminalSurfaceHost)
}

fn render_narrow_pane_impl<H: TerminalSurfaceHost + 'static>(
    host: &dyn Any,
    p: &Pal,
    wk: &str,
    id: &str,
    size: (f32, f32),
    wake: bool,
) -> El {
    let Some(s) = host.downcast_ref::<H>() else {
        return el();
    };
    narrow::render_pane_core(s, p, wk, id, size, wake)
}

/// Installs the erased [`TerminalSurfaceHost`] callbacks used by terminal overlays on `wasm32`
/// (idempotent; first install wins).
///
/// Must run before Frame 0 on unsplit `wasm32` builds and inside `terminal_surface` initialization
/// before returning `TerminalSurfaceModule` on split `wasm32` builds.
#[inline(never)]
pub fn install_for<H: TerminalSurfaceHost + 'static>() {
    if HOST_OPS.get().is_none() {
        HOST_OPS.set(Some(HostOps {
            as_host: as_host_impl::<H>,
            as_host_mut: as_host_mut_impl::<H>,
            wire_find_edit: find::wire_edit_core::<H>,
            render_narrow_pane: render_narrow_pane_impl::<H>,
            quote_bar: quote::render_bar_impl::<H>,
        }));
    }
}

#[inline]
pub(super) fn quote_bar(p: &Pal, ws_key: &str, tab_id: &str, cell: (f32, f32)) -> Option<El> {
    HOST_OPS.get().map(|h| (h.quote_bar)(p, ws_key, tab_id, cell))
}

#[inline]
pub(crate) fn as_host(host: &dyn Any) -> Option<&dyn TerminalSurfaceHost> {
    HOST_OPS.get().and_then(|h| (h.as_host)(host))
}

#[inline]
pub(crate) fn with_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn TerminalSurfaceHost)) {
    if let Some(h) = HOST_OPS.get().and_then(|ops| (ops.as_host_mut)(host)) {
        f(h);
    }
}

#[inline]
pub(crate) fn with_host_mut_or<R>(
    host: &mut dyn Any,
    default: R,
    f: impl FnOnce(&mut dyn TerminalSurfaceHost) -> R,
) -> R {
    match HOST_OPS.get().and_then(|ops| (ops.as_host_mut)(host)) {
        Some(h) => f(h),
        None => default,
    }
}

#[inline]
pub(crate) fn wire_find_edit(input_el: El, wk: String, tid: String) -> El {
    match HOST_OPS.get() {
        Some(h) => (h.wire_find_edit)(input_el, wk, tid),
        None => input_el,
    }
}

#[inline]
pub(crate) fn render_narrow_pane(
    host: &dyn Any,
    p: &Pal,
    wk: &str,
    id: &str,
    size: (f32, f32),
    wake: bool,
) -> El {
    HOST_OPS.get().map_or_else(el, |h| (h.render_narrow_pane)(host, p, wk, id, size, wake))
}

#[inline]
pub(crate) fn ctrl_latch(host: &dyn Any) -> CtrlLatch {
    as_host(host).map_or(CtrlLatch::Off, |s| s.terminal().ctrl_latch)
}

#[inline]
pub(crate) fn narrow_state(host: &dyn Any, sid: &str, dark: bool) -> Option<NarrowState> {
    Some(narrow::capture_state(as_host(host)?, sid, dark))
}

#[inline]
pub(crate) fn is_routed_server(host: &dyn TerminalSurfaceHost, ws: &str) -> bool {
    paste::matches_routed_server(host, ws)
}

#[inline]
pub(crate) fn find_open(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    find::open_core(host, wk, tid);
}

#[inline]
pub(crate) fn find_close(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    find::close_core(host, wk, tid);
}

#[inline]
pub(crate) fn find_step(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    focus_field: bool,
    older: bool,
) {
    find::step_core(host, wk, tid, focus_field, older);
}

#[inline]
pub(crate) fn find_sync_query(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    find::sync_query_core(host, wk, tid);
}

#[inline]
pub(crate) fn find_is_composing(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
) -> Option<bool> {
    find::is_composing_core(host, wk, tid)
}

#[inline]
pub(crate) fn menu_selection(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
) -> Option<MenuSelection> {
    menu::selection_core(host, wk, tid)
}

#[inline]
pub(crate) fn menu_action(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    action: MenuCoreAction,
    tx: &mut Tx,
) {
    menu::action_core(host, wk, tid, action, tx);
}

#[inline]
pub(crate) fn take_selection_quote(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    mode: QuoteSourceMode,
) -> Option<(String, Option<QuotePlace>)> {
    quote::take_selection(host, wk, tid, mode)
}

#[inline]
pub(crate) fn send_paste(host: &mut dyn TerminalSurfaceHost, ws: &str, tab: &str, text: &str) {
    paste::send_paste_core(host, ws, tab, text);
}

#[inline]
pub(crate) fn touch_send_key(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tab_id: &str,
    key: KeyInput,
) -> Option<bool> {
    touch_keys::send_key_core(host, wk, tab_id, key)
}

#[inline]
pub(crate) fn wake_terminal(host: &dyn TerminalSurfaceHost) {
    ops::terminal_waker(host)();
}

#[inline]
pub(crate) fn narrow_pick_tab(host: &mut dyn TerminalSurfaceHost, wk: &str, id: &str) {
    narrow::pick_tab_core(host, wk, id);
}

#[inline]
pub(crate) fn narrow_close_tab(host: &mut dyn TerminalSurfaceHost, wk: &str, id: &str, tx: &mut Tx) {
    ops::close_terminal_tab(host, wk, id, tx);
}

#[inline]
pub(crate) fn narrow_create_tab(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) {
    side_ops::create_terminal_tab(host, None, tx);
}

#[inline]
pub(crate) fn resolve_link(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    col: u16,
    row: u16,
) -> Option<ResolvedLink> {
    links::resolve_at(host, wk, tid, col, row)
}
