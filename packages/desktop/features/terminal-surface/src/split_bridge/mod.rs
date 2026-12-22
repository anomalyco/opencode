//! Safe function-pointer hook table, load-state tracking, and unloaded fallbacks for the lazy
//! `terminal_overlays` WebAssembly chunk (`find`, `menu`, `osc8`, `paste` dialog, `touch_keys` UI,
//! `narrow`, `grid::quote` toolbar/origin, and `links::follow` + `browser_policy::osc8_display`).
//! Inline tab `rename` stays directly in the lazy `terminal_surface` chunk so `rename.rs` stays
//! untouched and `terminal_overlays` never pins `TerminalSurfaceHost` or `ops::close_terminal_tab`
//! into `shared.wasm`.
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-terminal-surface`
//! has no `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_core_for`] before Frame 0 on unsplit web builds and from its
//! `terminal_surface` split loader before enabling `terminal_overlays`, and calls [`install_for`]
//! before Frame 0 on unsplit builds and from its `terminal_overlays` split loader on split builds.

#![forbid(unsafe_code)]

mod cold;
pub(crate) mod core_ops;
mod fallback;
mod pending;

pub use self::core_ops::{TerminalCoreOps, install_core_for, replay_pending_host};

use std::any::Any;
use std::cell::{Cell, RefCell};

use opencode_kit::async_task::BoxFuture;
use opencode_kit::client::Server;
use opencode_kit::persistent_pty::{PersistentPtyInfo, TerminalCreate};
use serde_json::Value;
use opencode_ui::palette::Pal;
use rune::machine::Attempt;
use rune::{Cx, El, PointerPress, Tracked, Tx};
use terminal::TerminalSnapshot;

use crate::grid::QuoteSource;
use self::pending::{
    PendingAction, capture_link_token, capture_workspace_active, tab_is_active_routed,
    tab_is_visible_routed,
};
use crate::{TerminalReply, TerminalSurfaceHost, TerminalTab, calls, grid, idle_detach, persist, rename, side_ops};

/// Load lifecycle mirrored from `opencode-desktop`'s `terminal_overlays` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type FindOpenHook = fn(&mut dyn TerminalSurfaceHost, &str, &str);
type FindBarHook = fn(&Pal, &str, &TerminalTab, &TerminalSnapshot) -> Option<El>;
type MenuOpenHook = fn(&mut dyn TerminalSurfaceHost, &str, &str, PointerPress, &mut Tx);
type OverlayDialogHook = fn(&dyn Any, &Pal, &dyn Any) -> Vec<El>;
type OverlayAnswerHook = fn(&mut dyn TerminalSurfaceHost, bool, &mut Tx);
type TouchKeysBarHook = fn(&dyn Any, &Pal, &str, &str) -> El;
type NarrowViewHook = fn(&dyn Any, &Pal, &str) -> El;
type QuoteBarHook = fn(&Pal, &str, &str, (f32, f32)) -> El;
type QuoteOriginHook = fn(&TerminalSnapshot, QuoteSource, f32, u16) -> Option<El>;
type LinksFollowHook = fn(&mut dyn TerminalSurfaceHost, &str, &str, (u16, u16), (bool, bool), &mut Tx);
type ReloadHook = fn(&mut dyn Any);
type CancelHook = fn(&mut dyn Any, &mut Tx);

#[derive(Clone, Copy)]
pub(super) struct OverlayHooks {
    pub(super) find_open: FindOpenHook,
    pub(super) find_bar: FindBarHook,
    pub(super) menu_open: MenuOpenHook,
    pub(super) osc8_dialog: OverlayDialogHook,
    pub(super) osc8_answer: OverlayAnswerHook,
    pub(super) paste_dialog: OverlayDialogHook,
    pub(super) paste_answer: OverlayAnswerHook,
    pub(super) touch_keys_bar: TouchKeysBarHook,
    pub(super) narrow_view: NarrowViewHook,
    pub(super) quote_bar: QuoteBarHook,
    pub(super) quote_origin: QuoteOriginHook,
    pub(super) links_follow: LinksFollowHook,
}

thread_local! {
    static HOOKS: Cell<Option<OverlayHooks>> = const { Cell::new(None) };
    static PTY_HOOKS: Cell<Option<PtyHooks>> = const { Cell::new(None) };
    static SURFACE_HOOKS: Cell<Option<SurfaceHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static VERSION: Cell<u64> = const { Cell::new(0) };
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadHook>> = const { Cell::new(None) };
    static HOST_CANCEL: Cell<Option<CancelHook>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
    static NEEDS_SYNC: Cell<bool> = const { Cell::new(false) };
    static WANTS_NARROW: Cell<bool> = const { Cell::new(false) };
    static WANTS_QUOTE: Cell<bool> = const { Cell::new(false) };
    static WANTS_FIND: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<Option<PendingAction>> = const { RefCell::new(None) };
}

#[inline]
fn touch_ready() {
    VERSION.set(VERSION.get().wrapping_add(1));
    READY_GEN.with(Tracked::touch);
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
}

fn wake_host() {
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn wake_or_request_reset() {
    NEEDS_SYNC.set(true);
    wake_host();
}

/// Registers host callbacks used to schedule chunk loads, reload after a stale build, or reset the
/// split driver when an unloaded fallback overlay or find bar is dismissed.
pub fn register_host(wake: fn(), reload: ReloadHook, cancel: CancelHook) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
    HOST_CANCEL.set(Some(cancel));
}

/// Monotonic generation bumped only on unloaded/ready overlay transitions (`0` while idle).
#[inline]
pub fn version() -> u64 {
    VERSION.get()
}

/// Updates the mirrored loader phase and invalidates subscribed views on change.
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur == next || cur == LoadState::Ready {
        return;
    }
    LOAD_STATE.set(next);
    touch_ready();
}

#[inline]
pub fn load_state() -> LoadState {
    LOAD_STATE.get()
}

#[inline]
pub fn is_ready() -> bool {
    HOOKS.get().is_some()
}

#[inline]
pub fn has_request() -> bool {
    LOAD_REQ.get() || RETRY_REQ.get()
}

/// Drains both initial-load and retry request flags unconditionally.
pub fn take_requests() -> (bool, bool) {
    let load = LOAD_REQ.replace(false);
    let retry = RETRY_REQ.replace(false);
    (load, retry)
}

pub fn take_driver_reset() -> bool {
    NEEDS_DRIVER_RESET.replace(false)
}

#[inline]
pub fn needs_sync() -> bool {
    NEEDS_SYNC.get() || NEEDS_DRIVER_RESET.get()
}

#[inline]
pub fn take_sync() -> bool {
    NEEDS_SYNC.replace(false)
}

/// Returns `true` when an unloaded, Escape-cancellable ephemeral action is pending (always `false`
/// once ready, when empty, or for non-visual actions after terminal stale-build failure).
pub(crate) fn has_pending_ephemeral() -> bool {
    if is_ready() {
        return false;
    }
    let stale = matches!(LOAD_STATE.get(), LoadState::Failed { stale: true });
    PENDING.with(|cell| cell.borrow().as_ref().is_some_and(|act| act.is_visual() || !stale))
}

#[inline]
pub fn has_pending_action() -> bool {
    PENDING.with(|cell| cell.borrow().is_some())
}

#[inline]
pub fn wants_narrow() -> bool {
    WANTS_NARROW.get()
}

#[inline]
pub fn wants_quote() -> bool {
    WANTS_QUOTE.get()
}

#[inline]
pub fn wants_find() -> bool {
    WANTS_FIND.get()
}

/// Drops pending ephemeral actions without a visible inline retry surface (menus, rename, link
/// follow) after a load failure so a later unrelated load never replays them.
pub fn clear_non_visual_pending() {
    let cleared = PENDING.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|act| !act.is_visual()) {
            slot.take().is_some()
        } else {
            false
        }
    });
    if cleared {
        touch_ready();
    }
}

/// Clears only an Escape-cancellable buffered action (`PENDING`), leaving narrow/quote render
/// demand intact. Returns `true` when an action was dropped.
pub fn clear_pending_only() -> bool {
    if !has_pending_ephemeral() {
        return false;
    }
    let cleared = PENDING.with(|cell| cell.borrow_mut().take().is_some());
    if cleared {
        touch_ready();
    }
    cleared
}

/// Cancels a pending ephemeral overlay/find action on bare Escape from a focused terminal.
pub(crate) fn cancel_pending_ephemeral(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    if !clear_pending_only() {
        return false;
    }
    tx.instant();
    let _touched = host.terminal_mut();
    wake_or_request_reset();
    true
}

/// Clears pending ephemeral actions and quote/find render demand in `ws_key` when the active
/// terminal tab changes (`prev != next`), preserving narrow-view render demand.
pub(crate) fn cancel_on_tab_change(ws_key: &str) {
    if is_ready() {
        return;
    }
    let cleared_action = PENDING.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|act| act.matches_workspace(ws_key)) {
            slot.take().is_some()
        } else {
            false
        }
    });
    let cleared_quote = WANTS_QUOTE.replace(false);
    let cleared_find = WANTS_FIND.replace(false);
    if cleared_action || cleared_quote || cleared_find {
        touch_ready();
        wake_or_request_reset();
    }
}

/// Clears buffered ephemeral actions and render-demand flags. Returns `true` when an explicit
/// pending action (find, menu, rename, or link follow) was dropped.
pub fn clear_ephemeral() -> bool {
    let had_action = PENDING.with(|cell| cell.borrow_mut().take().is_some());
    let had_narrow = WANTS_NARROW.replace(false);
    let had_quote = WANTS_QUOTE.replace(false);
    let had_find = WANTS_FIND.replace(false);
    if had_action || had_narrow || had_quote || had_find {
        touch_ready();
    }
    had_action
}

/// Drops any pending action targeting a different server than `server_base`.
pub fn cancel_if_server_differs(server_base: &str) -> bool {
    let cleared = PENDING.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|act| !act.matches_server(server_base)) {
            slot.take().is_some()
        } else {
            false
        }
    });
    if cleared {
        touch_ready();
    }
    cleared
}

/// Drops any pending action targeting a closing terminal tab.
pub(crate) fn cancel_for_tab(ws_key: &str, tab_id: &str) {
    if is_ready() {
        return;
    }
    let cleared = PENDING.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|act| act.matches_tab(ws_key, tab_id)) {
            slot.take().is_some()
        } else {
            false
        }
    });
    if cleared {
        touch_ready();
        wake_or_request_reset();
    }
}

pub(super) fn cancel_find_for(wk: &str, tid: &str) {
    WANTS_FIND.set(false);
    let cleared = PENDING.with(|cell| {
        let mut slot = cell.borrow_mut();
        if matches!(slot.as_ref(), Some(PendingAction::Find { wk: w, tid: t }) if w == wk && t == tid) {
            slot.take().is_some()
        } else {
            false
        }
    });
    if cleared {
        touch_ready();
    }
}

pub(super) fn invoke_reload(host: &mut dyn Any) {
    if let Some(reload) = HOST_RELOAD.get() {
        reload(host);
    }
}

pub(super) fn invoke_cancel(host: &mut dyn Any, tx: &mut Tx) {
    if HOOKS.get().is_none()
        && let Some(cancel) = HOST_CANCEL.get()
    {
        cancel(host, tx);
    }
}

/// Clears request flags and rolls non-terminal loader state back to `Idle` so the next open starts
/// with a fresh `SplitSlot` deadline (preserving `Ready` and stale-build failure state).
pub fn reset_unsettled_load() {
    let cleared_load = LOAD_REQ.replace(false);
    let cleared_retry = RETRY_REQ.replace(false);
    let cleared_req = cleared_load || cleared_retry;
    let cur = LOAD_STATE.get();
    if matches!(cur, LoadState::Loading | LoadState::Failed { stale: false })
        || (cleared_req && cur == LoadState::Idle)
    {
        LOAD_STATE.set(LoadState::Idle);
        NEEDS_DRIVER_RESET.set(true);
        touch_ready();
    }
}

/// Clears ephemeral pending state and unsettled load state when the driver closes before settling.
pub fn reset_on_close() {
    let _had = clear_ephemeral();
    reset_unsettled_load();
}

/// Installs the live `OverlayHooks` table (idempotent) for host `H`.
#[inline(never)]
pub fn install_for<H: TerminalSurfaceHost + 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
    let _load = LOAD_REQ.replace(false);
    let _retry = RETRY_REQ.replace(false);
    NEEDS_DRIVER_RESET.set(false);
    NEEDS_SYNC.set(false);
    WANTS_NARROW.set(false);
    WANTS_QUOTE.set(false);
    WANTS_FIND.set(false);
    set_state(LoadState::Ready);
}

/// Replays the buffered overlay action if its originating tab and snapshot are still current.
pub fn replay_pending(host: &mut dyn TerminalSurfaceHost, narrow_layout: bool, tx: &mut Tx) {
    let pending = PENDING.with(|cell| cell.borrow_mut().take());
    WANTS_NARROW.set(false);
    WANTS_QUOTE.set(false);
    WANTS_FIND.set(false);
    touch_ready();
    let (Some(action), Some(hooks)) = (pending, HOOKS.get()) else {
        return;
    };
    match action {
        PendingAction::Find { wk, tid } if tab_is_active_routed(host, &wk, &tid, narrow_layout) => {
            (hooks.find_open)(host, &wk, &tid);
        }
        PendingAction::Menu { wk, tid, origin_active, press }
            if tab_is_visible_routed(host, &wk, &tid, origin_active.as_deref(), narrow_layout) =>
        {
            (hooks.menu_open)(host, &wk, &tid, press, tx);
        }
        PendingAction::FollowLink { wk, tid, origin_active, pos, flags, snap }
            if tab_is_visible_routed(host, &wk, &tid, origin_active.as_deref(), narrow_layout)
                && capture_link_token(host, &wk, &tid, pos.1) == Some(snap) =>
        {
            (hooks.links_follow)(host, &wk, &tid, pos, flags, tx);
        }
        _ => {}
    }
}

pub(super) fn request_retry() {
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) {
        return;
    }
    let prev_retry = RETRY_REQ.replace(true);
    let prev_load = LOAD_REQ.replace(true);
    if !prev_retry || !prev_load {
        wake_host();
    }
}

fn request_load_from_action() {
    match LOAD_STATE.get() {
        LoadState::Idle => {
            if !LOAD_REQ.replace(true) {
                wake_host();
            }
        }
        LoadState::Failed { stale: false } => request_retry(),
        LoadState::Loading | LoadState::Failed { stale: true } | LoadState::Ready => {}
    }
}

fn request_load_from_render() {
    if LOAD_STATE.get() == LoadState::Idle && !LOAD_REQ.replace(true) {
        wake_host();
    }
}

fn queue_action(action: PendingAction) {
    if !action.is_visual() && matches!(LOAD_STATE.get(), LoadState::Failed { stale: true }) {
        return;
    }
    PENDING.with(|cell| *cell.borrow_mut() = Some(action));
    request_load_from_action();
    touch_ready();
}

/// Requests `terminal_overlays` for an active Paste or OSC 8 confirmation modal while clearing any
/// superseded ephemeral action so focus cannot jump behind the confirmation dialog on load.
pub(crate) fn request_overlay() {
    if is_ready() {
        return;
    }
    PENDING.with(|cell| *cell.borrow_mut() = None);
    request_load_from_action();
    touch_ready();
}

pub(crate) fn find_open(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.find_open)(host, wk, tid);
        return;
    }
    queue_action(PendingAction::Find { wk: wk.to_owned(), tid: tid.to_owned() });
    let _touched = host.terminal_mut();
}

pub(crate) fn find_bar<H: TerminalSurfaceHost + 'static>(
    p: &Pal,
    wk: &str,
    tab: &TerminalTab,
    snap: &TerminalSnapshot,
) -> Option<El> {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.find_bar)(p, wk, tab, snap);
    }
    let pending_here = PENDING.with(|cell| {
        matches!(
            cell.borrow().as_ref(),
            Some(PendingAction::Find { wk: w, tid }) if w == wk && tid == &tab.id
        )
    });
    let has_field = tab.find.is_some();
    if !pending_here && !has_field {
        return None;
    }
    subscribe_ready();
    if has_field {
        WANTS_FIND.set(true);
    }
    request_load_from_render();
    Some(fallback::find_bar::<H>(p, wk, &tab.id, LOAD_STATE.get()))
}

pub(crate) fn menu_open(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    press: PointerPress,
    tx: &mut Tx,
) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.menu_open)(host, wk, tid, press, tx);
        return;
    }
    let origin_active = capture_workspace_active(host, wk);
    queue_action(PendingAction::Menu { wk: wk.to_owned(), tid: tid.to_owned(), origin_active, press });
}

pub(crate) fn osc8_dialog<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.osc8_dialog)(s, p, cx);
    }
    subscribe_ready();
    request_load_from_render();
    fallback::osc8_modal(s, p, cx)
}

pub(crate) fn osc8_answer(host: &mut dyn TerminalSurfaceHost, open: bool, tx: &mut Tx) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.osc8_answer)(host, open, tx);
        return;
    }
    if !open {
        crate::osc8::dismiss_unloaded(host, tx);
        return;
    }
    request_overlay();
}

pub(crate) fn paste_dialog<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    cx: &Cx<H>,
    raw: &str,
) -> Vec<El> {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.paste_dialog)(s, p, cx);
    }
    subscribe_ready();
    request_load_from_render();
    fallback::paste_modal(s, p, cx, raw)
}

pub(crate) fn paste_answer(host: &mut dyn TerminalSurfaceHost, send: bool, tx: &mut Tx) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.paste_answer)(host, send, tx);
        return;
    }
    if !send {
        crate::paste::dismiss_unloaded(host, tx);
        return;
    }
    request_overlay();
}

pub(crate) fn touch_keys_bar<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    wk: &str,
    tab_id: &str,
) -> El {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.touch_keys_bar)(s, p, wk, tab_id);
    }
    subscribe_ready();
    WANTS_NARROW.set(true);
    request_load_from_render();
    fallback::touch_keys(p)
}

pub(crate) fn narrow_view<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, sid: &str) -> El {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.narrow_view)(s, p, sid);
    }
    subscribe_ready();
    WANTS_NARROW.set(true);
    request_load_from_render();
    fallback::narrow::<H>(p, LOAD_STATE.get())
}

pub(crate) fn quote_bar(p: &Pal, ws_key: &str, tab_id: &str, cell: (f32, f32)) -> Option<El> {
    if let Some(hooks) = HOOKS.get() {
        return Some((hooks.quote_bar)(p, ws_key, tab_id, cell));
    }
    subscribe_ready();
    WANTS_QUOTE.set(true);
    request_load_from_render();
    None
}

pub(crate) fn quote_origin(
    snap: &TerminalSnapshot,
    source: QuoteSource,
    cell_h: f32,
    row_offset: u16,
) -> Option<El> {
    HOOKS.get().and_then(|hooks| (hooks.quote_origin)(snap, source, cell_h, row_offset))
}

pub(crate) fn links_follow(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tid: &str,
    pos: (u16, u16),
    flags: (bool, bool),
    tx: &mut Tx,
) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.links_follow)(host, wk, tid, pos, flags, tx);
        return;
    }
    let Some(snap) = capture_link_token(host, wk, tid, pos.1) else {
        return;
    };
    let origin_active = capture_workspace_active(host, wk);
    queue_action(PendingAction::FollowLink {
        wk: wk.to_owned(),
        tid: tid.to_owned(),
        origin_active,
        pos,
        flags,
        snap,
    });
}

pub(crate) fn rename_field<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    id: &str,
) -> Option<El> {
    rename::field(s, p, id)
}

/// Drops any single-slot buffered overlay action superseded by an immediate tab menu or inline
/// rename (matching the previous latest-wins `PendingAction` overwrite semantics).
fn clear_superseded_pending() {
    if !is_ready() && PENDING.with(|cell| cell.borrow_mut().take().is_some()) {
        touch_ready();
        wake_or_request_reset();
    }
}

pub(crate) fn rename_menu(
    host: &mut dyn TerminalSurfaceHost,
    id: &str,
    press: PointerPress,
    tx: &mut Tx,
) {
    clear_superseded_pending();
    rename::menu(host, id, press, tx);
}

pub(crate) fn rename_start(
    host: &mut dyn TerminalSurfaceHost,
    id: &str,
    source: rename::Source,
    tx: &mut Tx,
) {
    clear_superseded_pending();
    rename::start(host, id, source, tx);
}

pub(crate) fn rename_poll(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    rename::poll(host, tx)
}

pub(crate) fn apply_rename_reply(
    host: &mut dyn TerminalSurfaceHost, ws: &str, id: &str, attempt: Attempt,
    answer: Result<PersistentPtyInfo, String>, tx: &mut Tx,
) {
    if let Some(h) = SURFACE_HOOKS.get() { (h.apply_rename_reply)(host, ws, id, attempt, answer, tx); }
}

type PtyListNowFn = for<'a> fn(&'a Server, String, &'a str, Vec<String>, Option<String>) -> BoxFuture<'a, TerminalReply>;
type PtyCreateNowFn = for<'a> fn(&'a Server, String, &'a str, TerminalCreate, &'a calls::Launch, calls::After) -> BoxFuture<'a, TerminalReply>;
type PtyListedFn = fn(&mut dyn TerminalSurfaceHost, &str, &[String], Option<String>, Result<Vec<PersistentPtyInfo>, String>, &mut Tx);
type PtyCreatedFn = fn(&mut dyn TerminalSurfaceHost, &str, bool, Option<Option<String>>, calls::After, Result<PersistentPtyInfo, String>, &mut Tx);
type RenameReplyFn = fn(&mut dyn TerminalSurfaceHost, &str, &str, Attempt, Result<PersistentPtyInfo, String>, &mut Tx);

#[derive(Clone, Copy)]
struct PtyHooks {
    invalidate_shell: fn(&dyn TerminalSurfaceHost, Option<&str>),
    create: fn(&mut dyn TerminalSurfaceHost, &Server, &str, String, TerminalCreate, calls::After),
    retry: fn(&mut dyn TerminalSurfaceHost, &str, &mut Tx),
    list_now: PtyListNowFn,
    create_now: PtyCreateNowFn,
    listed: PtyListedFn,
    created: PtyCreatedFn,
    cache_bytes: fn() -> usize,
    load_persisted: fn(&mut dyn TerminalSurfaceHost, &str),
    queue_save: fn(&mut dyn TerminalSurfaceHost, bool),
    ensure_hydrated: fn(&mut dyn TerminalSurfaceHost, &str) -> bool,
    poll_idle_detach: fn(&mut dyn TerminalSurfaceHost, &mut Tx) -> bool,
    apply_event: fn(&mut dyn TerminalSurfaceHost, &str, &Value) -> bool,
    remove_exited_in: fn(&mut dyn TerminalSurfaceHost, Option<&str>, &str) -> bool,
}

#[derive(Clone, Copy)]
struct SurfaceHooks {
    is_tab_active_in_grid: fn(&str) -> bool,
    evict_tab_rows: fn(&str),
    evict_tab_rows_if_hidden: fn(&str),
    first_terminal: fn(&mut dyn TerminalSurfaceHost, &mut Tx),
    apply_rename_reply: RenameReplyFn,
}

fn list_now_hook<'a>(srv: &'a Server, ws: String, session: &'a str, order: Vec<String>, active: Option<String>) -> BoxFuture<'a, TerminalReply> {
    Box::pin(calls::list_now_impl(srv, ws, session, order, active))
}

fn create_now_hook<'a>(srv: &'a Server, ws: String, session: &'a str, create: TerminalCreate, l: &'a calls::Launch, after: calls::After) -> BoxFuture<'a, TerminalReply> {
    Box::pin(calls::create_now_impl(srv, ws, session, create, l, after))
}

/// Registers the `terminal_pty` lifecycle hook table (idempotent).
#[inline(never)]
pub fn install_pty_hooks() {
    if PTY_HOOKS.get().is_some() { return; }
    PTY_HOOKS.set(Some(PtyHooks {
        invalidate_shell: calls::invalidate_server_shell_impl,
        create: calls::create_impl,
        retry: calls::retry_impl,
        list_now: list_now_hook,
        create_now: create_now_hook,
        listed: calls::listed_impl,
        created: calls::created_impl,
        cache_bytes: persist::cache_estimated_bytes_impl,
        load_persisted: persist::load_persisted_terminals_impl,
        queue_save: persist::queue_save_flag_impl,
        ensure_hydrated: persist::ensure_terminal_workspace_hydrated_impl,
        poll_idle_detach: idle_detach::poll_idle_detach_impl,
        apply_event: side_ops::apply_pty_event_impl,
        remove_exited_in: side_ops::remove_exited_pty_in_impl,
    }));
}

/// Registers the `terminal_surface` UI hook table called back by `terminal_pty` (idempotent).
#[inline(never)]
pub fn install_surface_hooks() {
    if SURFACE_HOOKS.get().is_some() { return; }
    SURFACE_HOOKS.set(Some(SurfaceHooks {
        is_tab_active_in_grid: grid::is_tab_active_in_grid,
        evict_tab_rows: grid::evict_tab_rows,
        evict_tab_rows_if_hidden: grid::evict_tab_rows_if_hidden,
        first_terminal: side_ops::first_terminal,
        apply_rename_reply: rename::apply_rename_reply,
    }));
}

#[inline] pub(crate) fn pty_invalidate_shell(h: &dyn TerminalSurfaceHost, base: Option<&str>) { if let Some(p) = PTY_HOOKS.get() { (p.invalidate_shell)(h, base); } }
#[inline] pub(crate) fn pty_create(h: &mut dyn TerminalSurfaceHost, srv: &Server, wk: &str, s: String, c: TerminalCreate, a: calls::After) { if let Some(p) = PTY_HOOKS.get() { (p.create)(h, srv, wk, s, c, a); } }
#[inline] pub(crate) fn pty_retry(h: &mut dyn TerminalSurfaceHost, wk: &str, tx: &mut Tx) { if let Some(p) = PTY_HOOKS.get() { (p.retry)(h, wk, tx); } }
#[inline] pub(crate) fn pty_list_now<'a>(srv: &'a Server, ws: String, s: &'a str, order: Vec<String>, active: Option<String>) -> BoxFuture<'a, TerminalReply> {
    match PTY_HOOKS.get() {
        Some(p) => (p.list_now)(srv, ws, s, order, active),
        None => Box::pin(std::future::ready(TerminalReply::Listed { ws, order, active, result: Err("Terminal backend is unavailable".to_owned()) })),
    }
}
#[inline] pub(crate) fn pty_create_now<'a>(srv: &'a Server, ws: String, s: &'a str, c: TerminalCreate, l: &'a calls::Launch, after: calls::After) -> BoxFuture<'a, TerminalReply> {
    match PTY_HOOKS.get() {
        Some(p) => (p.create_now)(srv, ws, s, c, l, after),
        None => Box::pin(std::future::ready(TerminalReply::Created { ws, plain: c.program().is_none(), shell: None, after, result: Err("Terminal backend is unavailable".to_owned()) })),
    }
}
#[inline] pub(crate) fn pty_listed(h: &mut dyn TerminalSurfaceHost, wk: &str, order: &[String], active: Option<String>, r: Result<Vec<PersistentPtyInfo>, String>, tx: &mut Tx) { if let Some(p) = PTY_HOOKS.get() { (p.listed)(h, wk, order, active, r, tx); } }
#[inline] pub(crate) fn pty_created(h: &mut dyn TerminalSurfaceHost, wk: &str, plain: bool, shell: Option<Option<String>>, after: calls::After, r: Result<PersistentPtyInfo, String>, tx: &mut Tx) { if let Some(p) = PTY_HOOKS.get() { (p.created)(h, wk, plain, shell, after, r, tx); } }
#[inline] pub(crate) fn pty_cache_bytes() -> usize { match PTY_HOOKS.get() { Some(p) => (p.cache_bytes)(), None => 0 } }
#[inline] pub(crate) fn pty_load_persisted(h: &mut dyn TerminalSurfaceHost, base: &str) { if let Some(p) = PTY_HOOKS.get() { (p.load_persisted)(h, base); } }
#[inline] pub(crate) fn pty_queue_save(h: &mut dyn TerminalSurfaceHost, title_only: bool) { if let Some(p) = PTY_HOOKS.get() { (p.queue_save)(h, title_only); } }
#[inline] pub(crate) fn pty_ensure_hydrated(h: &mut dyn TerminalSurfaceHost, wk: &str) -> bool { match PTY_HOOKS.get() { Some(p) => (p.ensure_hydrated)(h, wk), None => false } }
#[inline] pub fn pty_poll_idle_detach(h: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool { match PTY_HOOKS.get() { Some(p) => (p.poll_idle_detach)(h, tx), None => false } }
#[inline] pub(crate) fn pty_apply_event(h: &mut dyn TerminalSurfaceHost, ty: &str, data: &Value) -> bool { match PTY_HOOKS.get() { Some(p) => (p.apply_event)(h, ty, data), None => false } }
#[inline] pub fn pty_remove_exited_in(h: &mut dyn TerminalSurfaceHost, wk: Option<&str>, id: &str) -> bool { match PTY_HOOKS.get() { Some(p) => (p.remove_exited_in)(h, wk, id), None => false } }
#[inline] pub(crate) fn surface_is_tab_active_in_grid(id: &str) -> bool { match SURFACE_HOOKS.get() { Some(s) => (s.is_tab_active_in_grid)(id), None => false } }
#[inline] pub(crate) fn surface_evict_tab_rows(id: &str) { if let Some(s) = SURFACE_HOOKS.get() { (s.evict_tab_rows)(id); } }
#[inline] pub(crate) fn surface_evict_tab_rows_if_hidden(id: &str) { if let Some(s) = SURFACE_HOOKS.get() { (s.evict_tab_rows_if_hidden)(id); } }
#[inline] pub(crate) fn surface_first_terminal(h: &mut dyn TerminalSurfaceHost, tx: &mut Tx) { if let Some(s) = SURFACE_HOOKS.get() { (s.first_terminal)(h, tx); } }
