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
use rune::{El, TextEdit, Tx, el};
use terminal::{KeyInput, SelectionOp};

use crate::grid::{QuotePlace, quote};
use crate::narrow::{self, NarrowState};
use crate::links::{self, ResolvedLink};
use crate::{CtrlLatch, TerminalSurfaceHost, grid, input, ops, paste, side_ops};

/// Selection / screen action forwarded from `menu::open_impl` into `terminal_surface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuCoreAction {
    Copy,
    SelectAll,
    ClearScreen,
}

/// How [`take_selection_quote`] updates `TerminalTab::quote_source` when consuming a selection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum QuoteSourceMode {
    /// Context-menu quote: leave `quote_source` untouched.
    Preserve,
    /// Alt-click toolbar quote: clear `quote_source` without capturing an anchor.
    Clear,
    /// Toolbar quote: capture an anchor at `(cell_w, cell_h)` and store it in `quote_source`.
    Capture(f32, f32),
}

/// Selection text and alt-screen flag read when building the terminal viewport context menu.
pub(crate) struct MenuSelection {
    pub(crate) selected: Option<String>,
    pub(crate) alt_screen: bool,
}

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
        is_routed_server: is_routed_server_impl,
        find_open: find_open_impl,
        find_close: find_close_impl,
        find_step: find_step_impl,
        find_sync_query: find_sync_query_impl,
        find_is_composing: find_is_composing_impl,
        wire_find_edit: wire_find_edit_impl::<H>,
        menu_selection: menu_selection_impl,
        menu_action: menu_action_impl,
        take_selection_quote: take_selection_quote_impl,
        send_paste: send_paste_impl,
        ctrl_latch: ctrl_latch_impl::<H>,
        touch_send_key: touch_send_key_impl,
        wake_terminal: wake_terminal_impl,
        narrow_state: narrow_state_impl::<H>,
        narrow_pick_tab: narrow_pick_tab_impl,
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

fn is_routed_server_impl(host: &dyn TerminalSurfaceHost, ws: &str) -> bool {
    host.is_story_stage()
        || (host.is_checked_out_server_routed()
            && ws.split_once('\0').is_some_and(|(srv, _)| srv == ops::server_id_str(host)))
}

fn find_open_impl(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    let Some(t) = ops::terminal_tab_mut(host, wk, tid) else { return };
    let mut field = t.find.take().unwrap_or_default();
    if let Some(sel) = t.session.selected_text().filter(|s| !s.contains('\n') && s.len() <= 200) {
        field = TextEdit::new(sel);
        t.session.find(Some(field.text.clone()));
    }
    field.focused = true;
    t.find = Some(field);
}

fn find_close_impl(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        t.find = None;
        t.session.find(None);
    }
    ops::focus_terminal_surface(host);
}

fn find_step_impl(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    focus_field: bool,
    older: bool,
) {
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        if focus_field && let Some(field) = t.find.as_mut() {
            field.focused = true;
        }
        t.session.find_step(older);
    }
}

fn find_sync_query_impl(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        let needle = t.find.as_ref().map(|f| f.text.clone());
        t.session.find(needle);
    }
}

fn find_is_composing_impl(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
) -> Option<bool> {
    let t = ops::terminal_tab_mut(host, wk, tid)?;
    Some(t.find.as_ref().is_some_and(TextEdit::is_composing))
}

fn wire_find_edit_impl<H: TerminalSurfaceHost + 'static>(
    input_el: El,
    wk: String,
    tid: String,
) -> El {
    input_el.on_edit(move |s: &mut H| s.terminal_mut().find_field_mut(&wk, &tid))
}

fn menu_selection_impl(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
) -> Option<MenuSelection> {
    ops::terminal_tab_mut(host, wk, tid).map(|t| MenuSelection {
        selected: t.session.selected_text(),
        alt_screen: t.session.peek().alt_screen,
    })
}

fn menu_action_impl(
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

fn take_selection_quote_impl(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    mode: QuoteSourceMode,
) -> Option<(String, Option<QuotePlace>)> {
    let t = ops::terminal_tab_mut(host, wk, tid)?;
    let text = t.session.selected_text()?;
    let placed = match mode {
        QuoteSourceMode::Preserve => None,
        QuoteSourceMode::Clear => {
            t.quote_source.set(None);
            None
        }
        QuoteSourceMode::Capture(cw, ch) => {
            let found = quote::place(&t.session.snapshot(), cw, ch);
            t.quote_source.set(found.as_ref().map(|(source, _)| *source));
            found.map(|(_, place)| place)
        }
    };
    t.session.select(SelectionOp::Clear);
    Some((text, placed))
}

fn send_paste_impl(host: &mut dyn TerminalSurfaceHost, ws: &str, tab: &str, text: &str) {
    if let Some(t) = ops::terminal_tab_mut(host, ws, tab) {
        let body = paste::without_last_break(text);
        t.session.paste(body.to_owned());
        if let Some(st) = t.backend.fixture_stream() {
            st.feed(body.as_bytes());
        }
        let now = host.clock();
        host.terminal_mut().reset_blink(now);
    }
}

fn ctrl_latch_impl<H: TerminalSurfaceHost + 'static>(host: &dyn Any) -> CtrlLatch {
    host.downcast_ref::<H>().map_or(CtrlLatch::Off, |s| s.terminal().ctrl_latch)
}

fn touch_send_key_impl(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tab_id: &str,
    key: KeyInput,
) -> Option<bool> {
    let echo = key.text.clone();
    let tab = ops::terminal_tab_untracked(host, wk, tab_id)?;
    tab.session.interact();
    input::reset_view(&tab.session);
    tab.session.send_key(key);
    if let Some(txt) = echo.as_deref()
        && let Some(st) = tab.backend.fixture_stream()
    {
        st.feed(txt.as_bytes());
    }
    Some(!tab.session.is_attached() || tab.session.wants_reattach())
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

fn narrow_pick_tab_impl(host: &mut dyn TerminalSurfaceHost, wk: &str, id: &str) {
    if let Some(tab) = ops::terminal_tab_mut(host, wk, id) {
        tab.session.request_reattach();
    }
    ops::select_terminal_tab(host, wk, id);
    ops::focus_terminal_surface(host);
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
    let pane = grid::render_narrow_terminal_pane(
        s,
        p,
        wk,
        Some(id),
        size,
        opencode_ui::scroller::device_scale(),
        !s.is_composer_focused(),
        true,
    );
    grid::mark_tab_narrow_shown(id);
    if wake {
        ops::terminal_waker(s)();
    }
    pane
}
