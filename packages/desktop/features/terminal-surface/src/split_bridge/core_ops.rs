//! Safe `Copy` function-pointer table registered by the `terminal_surface` WebAssembly chunk so the
//! lazy `terminal_overlays` chunk never holds direct call edges into PTY, session, grid, or
//! `TerminalSurfaceHost` vtable items (keeping them out of `shared.wasm`).
//!
//! Compiled strictly under `target_arch = "wasm32"` via `super::split_bridge`. Only
//! [`install_core_for`] references [`build`]; every reader loads the zero-initialized thread-local
//! `Cell` and returns a safe no-op / `None` / default without panicking if called before install.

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
type ReplayPendingFn = fn(&mut dyn Any, bool, &mut Tx);
type IsRoutedServerFn = fn(&dyn TerminalSurfaceHost, &str) -> bool;
type TabActionFn = fn(&mut dyn TerminalSurfaceHost, &str, &str);
type FindStepFn = fn(&mut dyn TerminalSurfaceHost, &str, &str, bool, bool);
type FindIsComposingFn = fn(&mut dyn TerminalSurfaceHost, &str, &str) -> Option<bool>;
type WireFindEditFn = fn(El, String, String) -> El;
type MenuSelectionFn = fn(&mut dyn TerminalSurfaceHost, &str, &str) -> Option<MenuSelection>;
type MenuActionFn = fn(&mut dyn TerminalSurfaceHost, &str, &str, MenuCoreAction, &mut Tx);
type TakeSelectionQuoteFn =
    fn(&mut dyn TerminalSurfaceHost, &str, &str, QuoteSourceMode) -> Option<(String, Option<QuotePlace>)>;
type SendPasteFn = fn(&mut dyn TerminalSurfaceHost, &str, &str, &str);
type CtrlLatchFn = fn(&dyn Any) -> CtrlLatch;
type TouchSendKeyFn = fn(&mut dyn TerminalSurfaceHost, &str, &str, KeyInput) -> Option<bool>;
type WakeTerminalFn = fn(&dyn TerminalSurfaceHost);
type NarrowStateFn = fn(&dyn Any, &str, bool) -> Option<NarrowState>;
type NarrowCloseTabFn = fn(&mut dyn TerminalSurfaceHost, &str, &str, &mut Tx);
type NarrowCreateTabFn = fn(&mut dyn TerminalSurfaceHost, &mut Tx);
type RenderNarrowPaneFn = fn(&dyn Any, &Pal, &str, &str, (f32, f32), bool) -> El;
type ResolveLinkFn = fn(&mut dyn TerminalSurfaceHost, &str, &str, u16, u16) -> Option<ResolvedLink>;

/// `Copy` table of `terminal_surface`-owned core helpers invoked indirectly by `terminal_overlays`.
#[derive(Clone, Copy)]
pub struct TerminalCoreOps {
    as_host: AsHostFn,
    as_host_mut: AsHostMutFn,
    replay_pending: ReplayPendingFn,
    is_routed_server: IsRoutedServerFn,
    find_open: TabActionFn,
    find_close: TabActionFn,
    find_step: FindStepFn,
    find_sync_query: TabActionFn,
    find_is_composing: FindIsComposingFn,
    wire_find_edit: WireFindEditFn,
    menu_selection: MenuSelectionFn,
    menu_action: MenuActionFn,
    take_selection_quote: TakeSelectionQuoteFn,
    send_paste: SendPasteFn,
    ctrl_latch: CtrlLatchFn,
    touch_send_key: TouchSendKeyFn,
    wake_terminal: WakeTerminalFn,
    narrow_state: NarrowStateFn,
    narrow_pick_tab: TabActionFn,
    narrow_close_tab: NarrowCloseTabFn,
    narrow_create_tab: NarrowCreateTabFn,
    render_narrow_pane: RenderNarrowPaneFn,
    resolve_link: ResolveLinkFn,
}

thread_local! {
    static CORE_OPS: Cell<Option<TerminalCoreOps>> = const { Cell::new(None) };
}

/// Registers the `terminal_surface` core helper table (idempotent) for host `H`.
///
/// Must run before Frame 0 on unsplit `wasm32` builds and synchronously inside `terminal_surface`
/// initialization before `terminal_overlays` can be requested on split `wasm32` builds.
#[inline(never)]
pub fn install_core_for<H: TerminalSurfaceHost + 'static>() {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(build::<H>()));
    }
}

/// Replays any deferred overlay action for `host` through the `terminal_surface`-registered table,
/// clearing buffered actions without panicking if core ops are unavailable.
pub fn replay_pending_host(host: &mut dyn Any, narrow_layout: bool, tx: &mut Tx) {
    let Some(core) = CORE_OPS.get() else {
        let _had = super::clear_ephemeral();
        return;
    };
    (core.replay_pending)(host, narrow_layout, tx);
}

#[inline]
pub(crate) fn as_host(host: &dyn Any) -> Option<&dyn TerminalSurfaceHost> {
    CORE_OPS.get().and_then(|core| (core.as_host)(host))
}

#[inline]
pub(crate) fn with_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn TerminalSurfaceHost)) {
    if let Some(h) = CORE_OPS.get().and_then(|core| (core.as_host_mut)(host)) {
        f(h);
    }
}

#[inline]
pub(crate) fn with_host_mut_or<R>(
    host: &mut dyn Any,
    default: R,
    f: impl FnOnce(&mut dyn TerminalSurfaceHost) -> R,
) -> R {
    match CORE_OPS.get().and_then(|core| (core.as_host_mut)(host)) {
        Some(h) => f(h),
        None => default,
    }
}

#[inline]
pub(crate) fn is_routed_server(host: &dyn TerminalSurfaceHost, ws: &str) -> bool {
    CORE_OPS.get().is_some_and(|core| (core.is_routed_server)(host, ws))
}

#[inline]
pub(crate) fn find_open(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    if let Some(core) = CORE_OPS.get() {
        (core.find_open)(host, wk, tid);
    }
}

#[inline]
pub(crate) fn find_close(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    if let Some(core) = CORE_OPS.get() {
        (core.find_close)(host, wk, tid);
    }
}

#[inline]
pub(crate) fn find_step(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    focus_field: bool,
    older: bool,
) {
    if let Some(core) = CORE_OPS.get() {
        (core.find_step)(host, wk, tid, focus_field, older);
    }
}

#[inline]
pub(crate) fn find_sync_query(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    if let Some(core) = CORE_OPS.get() {
        (core.find_sync_query)(host, wk, tid);
    }
}

#[inline]
pub(crate) fn find_is_composing(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
) -> Option<bool> {
    CORE_OPS.get().and_then(|core| (core.find_is_composing)(host, wk, tid))
}

#[inline]
pub(crate) fn wire_find_edit(input_el: El, wk: String, tid: String) -> El {
    match CORE_OPS.get() {
        Some(core) => (core.wire_find_edit)(input_el, wk, tid),
        None => input_el,
    }
}

#[inline]
pub(crate) fn menu_selection(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
) -> Option<MenuSelection> {
    CORE_OPS.get().and_then(|core| (core.menu_selection)(host, wk, tid))
}

#[inline]
pub(crate) fn menu_action(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    action: MenuCoreAction,
    tx: &mut Tx,
) {
    if let Some(core) = CORE_OPS.get() {
        (core.menu_action)(host, wk, tid, action, tx);
    }
}

#[inline]
pub(crate) fn take_selection_quote(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    mode: QuoteSourceMode,
) -> Option<(String, Option<QuotePlace>)> {
    CORE_OPS.get().and_then(|core| (core.take_selection_quote)(host, wk, tid, mode))
}

#[inline]
pub(crate) fn send_paste(host: &mut dyn TerminalSurfaceHost, ws: &str, tab: &str, text: &str) {
    if let Some(core) = CORE_OPS.get() {
        (core.send_paste)(host, ws, tab, text);
    }
}

#[inline]
pub(crate) fn ctrl_latch(host: &dyn Any) -> CtrlLatch {
    CORE_OPS.get().map_or(CtrlLatch::Off, |core| (core.ctrl_latch)(host))
}

#[inline]
pub(crate) fn touch_send_key(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tab_id: &str,
    key: KeyInput,
) -> Option<bool> {
    CORE_OPS.get().and_then(|core| (core.touch_send_key)(host, wk, tab_id, key))
}

#[inline]
pub(crate) fn wake_terminal(host: &dyn TerminalSurfaceHost) {
    if let Some(core) = CORE_OPS.get() {
        (core.wake_terminal)(host);
    }
}

#[inline]
pub(crate) fn narrow_state(host: &dyn Any, sid: &str, dark: bool) -> Option<NarrowState> {
    CORE_OPS.get().and_then(|core| (core.narrow_state)(host, sid, dark))
}

#[inline]
pub(crate) fn narrow_pick_tab(host: &mut dyn TerminalSurfaceHost, wk: &str, id: &str) {
    if let Some(core) = CORE_OPS.get() {
        (core.narrow_pick_tab)(host, wk, id);
    }
}

#[inline]
pub(crate) fn narrow_close_tab(host: &mut dyn TerminalSurfaceHost, wk: &str, id: &str, tx: &mut Tx) {
    if let Some(core) = CORE_OPS.get() {
        (core.narrow_close_tab)(host, wk, id, tx);
    }
}

#[inline]
pub(crate) fn narrow_create_tab(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) {
    if let Some(core) = CORE_OPS.get() {
        (core.narrow_create_tab)(host, tx);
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
    CORE_OPS.get().map_or_else(el, |core| (core.render_narrow_pane)(host, p, wk, id, size, wake))
}

#[inline]
pub(crate) fn resolve_link(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    col: u16,
    row: u16,
) -> Option<ResolvedLink> {
    CORE_OPS.get().and_then(|core| (core.resolve_link)(host, wk, tid, col, row))
}

fn build<H: TerminalSurfaceHost + 'static>() -> TerminalCoreOps {
    TerminalCoreOps {
        as_host: as_host_impl::<H>,
        as_host_mut: as_host_mut_impl::<H>,
        replay_pending: replay_pending_impl::<H>,
        is_routed_server: paste::matches_routed_server,
        find_open: find::open_core,
        find_close: find::close_core,
        find_step: find::step_core,
        find_sync_query: find::sync_query_core,
        find_is_composing: find::is_composing_core,
        wire_find_edit: find::wire_edit_core::<H>,
        menu_selection: menu::selection_core,
        menu_action: menu::action_core,
        take_selection_quote: quote::take_selection,
        send_paste: paste::send_paste_core,
        ctrl_latch: ctrl_latch_impl::<H>,
        touch_send_key: touch_keys::send_key_core,
        wake_terminal: wake_terminal_impl,
        narrow_state: narrow_state_impl::<H>,
        narrow_pick_tab: narrow::pick_tab_core,
        narrow_close_tab: ops::close_terminal_tab,
        narrow_create_tab: narrow_create_tab_impl,
        render_narrow_pane: render_narrow_pane_impl::<H>,
        resolve_link: links::resolve_at,
    }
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

fn replay_pending_impl<H: TerminalSurfaceHost + 'static>(
    host: &mut dyn Any,
    narrow_layout: bool,
    tx: &mut Tx,
) {
    if let Some(s) = host.downcast_mut::<H>() {
        super::replay_pending(s, narrow_layout, tx);
    } else {
        let _had = super::clear_ephemeral();
    }
}

fn ctrl_latch_impl<H: TerminalSurfaceHost + 'static>(host: &dyn Any) -> CtrlLatch {
    host.downcast_ref::<H>().map_or(CtrlLatch::Off, |s| s.terminal().ctrl_latch)
}

fn wake_terminal_impl(host: &dyn TerminalSurfaceHost) {
    ops::terminal_waker(host)();
}

fn narrow_state_impl<H: TerminalSurfaceHost + 'static>(
    host: &dyn Any,
    sid: &str,
    dark: bool,
) -> Option<NarrowState> {
    let s = host.downcast_ref::<H>()?;
    Some(narrow::capture_state(s, sid, dark))
}

fn narrow_create_tab_impl(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) {
    side_ops::create_terminal_tab(host, None, tx);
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
