//! Safe function-pointer hook table, load-state tracking, and unloaded fallbacks for the lazy
//! `terminal_overlays` WebAssembly chunk (`find`, `menu`, `osc8`, `paste` dialog, `touch_keys` UI,
//! `narrow`, `grid::quote` toolbar/origin, `links::follow` + `browser_policy::osc8_display`, and
//! `rename` UI/actions).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-terminal-surface`
//! has no `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_for`] synchronously before Frame 0 on unsplit web builds and
//! exclusively from its `terminal_overlays` split loader on split builds.

#![forbid(unsafe_code)]

mod fallback;

use std::any::Any;
use std::cell::{Cell, RefCell};

use opencode_kit::persistent_pty::PersistentPtyInfo;
use opencode_ui::palette::Pal;
use rune::machine::Attempt;
use rune::{Cx, El, PointerPress, Tracked, Tx};
use terminal::TerminalSnapshot;

use crate::grid::QuoteSource;
use crate::{TerminalSurfaceHost, TerminalTab, ops, panel_key, rename};

/// Load lifecycle mirrored from `opencode-desktop`'s `terminal_overlays` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

enum PendingAction {
    Find { wk: String, tid: String },
    Menu { wk: String, tid: String, press: PointerPress },
    TabMenu { id: String, press: PointerPress },
    RenameStart { id: String, source: rename::Source },
    FollowLink { wk: String, tid: String, pos: (u16, u16), flags: (bool, bool) },
}

impl PendingAction {
    fn is_visual(&self) -> bool {
        matches!(self, Self::Find { .. })
    }

    fn matches_tab(&self, ws_key: &str, tab_id: &str) -> bool {
        match self {
            Self::Find { wk, tid }
            | Self::Menu { wk, tid, .. }
            | Self::FollowLink { wk, tid, .. } => wk == ws_key && tid == tab_id,
            Self::TabMenu { id, .. } | Self::RenameStart { id, .. } => id == tab_id,
        }
    }

    fn matches_server(&self, server_base: &str) -> bool {
        match self {
            Self::Find { wk, .. }
            | Self::Menu { wk, .. }
            | Self::FollowLink { wk, .. } => {
                wk.split_once('\0').is_some_and(|(srv, _)| srv == server_base)
            }
            Self::TabMenu { .. } | Self::RenameStart { .. } => true,
        }
    }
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
type RenameFieldHook = fn(&dyn Any, &Pal, &str) -> Option<El>;
type RenameMenuHook = fn(&mut dyn TerminalSurfaceHost, &str, PointerPress, &mut Tx);
type RenameStartHook = fn(&mut dyn TerminalSurfaceHost, &str, rename::Source, &mut Tx);
type RenamePollHook = fn(&mut dyn TerminalSurfaceHost, &mut Tx) -> bool;
type RenameReplyHook =
    fn(&mut dyn TerminalSurfaceHost, &str, &str, Attempt, Result<PersistentPtyInfo, String>, &mut Tx);
type ReloadHook = fn(&mut dyn Any);
type CancelHook = fn(&mut dyn Any, &mut Tx);

#[derive(Clone, Copy)]
struct OverlayHooks {
    find_open: FindOpenHook,
    find_bar: FindBarHook,
    menu_open: MenuOpenHook,
    osc8_dialog: OverlayDialogHook,
    osc8_answer: OverlayAnswerHook,
    paste_dialog: OverlayDialogHook,
    paste_answer: OverlayAnswerHook,
    touch_keys_bar: TouchKeysBarHook,
    narrow_view: NarrowViewHook,
    quote_bar: QuoteBarHook,
    quote_origin: QuoteOriginHook,
    links_follow: LinksFollowHook,
    rename_field: RenameFieldHook,
    rename_menu: RenameMenuHook,
    rename_start: RenameStartHook,
    rename_poll: RenamePollHook,
    rename_reply: RenameReplyHook,
}

thread_local! {
    static HOOKS: Cell<Option<OverlayHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static VERSION: Cell<u64> = const { Cell::new(0) };
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadHook>> = const { Cell::new(None) };
    static HOST_CANCEL: Cell<Option<CancelHook>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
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
        wake_host();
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
    WANTS_NARROW.set(false);
    WANTS_QUOTE.set(false);
    WANTS_FIND.set(false);
    set_state(LoadState::Ready);
}

fn tab_is_active_routed(host: &dyn TerminalSurfaceHost, wk: &str, tid: &str) -> bool {
    let server_ok = host.is_story_stage()
        || (host.is_checked_out_server_routed()
            && wk.split_once('\0').is_some_and(|(srv, _)| srv == ops::server_id_str(host)));
    if !server_ok || ops::terminal_tab_untracked(host, wk, tid).is_none() {
        return false;
    }
    host.side_tab_visible(&panel_key(tid)) || host.narrow_terminal_active()
}

fn active_tab_exists(host: &dyn TerminalSurfaceHost, id: &str) -> bool {
    if !host.is_story_stage() && !host.is_checked_out_server_routed() {
        return false;
    }
    let Some(sid) = host.active_session_id() else { return false };
    let wk = ops::terminal_workspace_key_for_session(host, sid);
    ops::terminal_tab_untracked(host, &wk, id).is_some()
}

/// Replays the buffered overlay action if its target terminal is still routed and visible.
pub fn replay_pending(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) {
    let pending = PENDING.with(|cell| cell.borrow_mut().take());
    WANTS_NARROW.set(false);
    WANTS_QUOTE.set(false);
    WANTS_FIND.set(false);
    touch_ready();
    let (Some(action), Some(hooks)) = (pending, HOOKS.get()) else {
        return;
    };
    match action {
        PendingAction::Find { wk, tid } if tab_is_active_routed(host, &wk, &tid) => {
            (hooks.find_open)(host, &wk, &tid);
        }
        PendingAction::Menu { wk, tid, press } if tab_is_active_routed(host, &wk, &tid) => {
            (hooks.menu_open)(host, &wk, &tid, press, tx);
        }
        PendingAction::TabMenu { id, press } if active_tab_exists(host, &id) => {
            (hooks.rename_menu)(host, &id, press, tx);
        }
        PendingAction::RenameStart { id, source } if active_tab_exists(host, &id) => {
            (hooks.rename_start)(host, &id, source, tx);
        }
        PendingAction::FollowLink { wk, tid, pos, flags } if tab_is_active_routed(host, &wk, &tid) => {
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
    queue_action(PendingAction::Menu { wk: wk.to_owned(), tid: tid.to_owned(), press });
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
    queue_action(PendingAction::FollowLink { wk: wk.to_owned(), tid: tid.to_owned(), pos, flags });
}

pub(crate) fn rename_field<H: TerminalSurfaceHost + 'static>(
    s: &H,
    p: &Pal,
    id: &str,
) -> Option<El> {
    HOOKS.get().and_then(|hooks| (hooks.rename_field)(s, p, id))
}

pub(crate) fn rename_menu(
    host: &mut dyn TerminalSurfaceHost,
    id: &str,
    press: PointerPress,
    tx: &mut Tx,
) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.rename_menu)(host, id, press, tx);
        return;
    }
    queue_action(PendingAction::TabMenu { id: id.to_owned(), press });
}

pub(crate) fn rename_start(
    host: &mut dyn TerminalSurfaceHost,
    id: &str,
    source: rename::Source,
    tx: &mut Tx,
) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.rename_start)(host, id, source, tx);
        return;
    }
    queue_action(PendingAction::RenameStart { id: id.to_owned(), source });
}

pub(crate) fn rename_poll(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) -> bool {
    HOOKS.get().is_some_and(|hooks| (hooks.rename_poll)(host, tx))
}

pub(crate) fn apply_rename_reply(
    host: &mut dyn TerminalSurfaceHost,
    ws: &str,
    id: &str,
    attempt: Attempt,
    answer: Result<PersistentPtyInfo, String>,
    tx: &mut Tx,
) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.rename_reply)(host, ws, id, attempt, answer, tx);
    }
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use rune::{Cx, El, el};

    use super::{OverlayHooks, fallback};
    use crate::grid::quote;
    use crate::{TerminalSurfaceHost, find, links, menu, narrow, osc8, paste, rename, touch_keys};

    fn osc8_dialog_hook<H: TerminalSurfaceHost + 'static>(
        host: &dyn Any,
        p: &Pal,
        cx: &dyn Any,
    ) -> Vec<El> {
        let (Some(s), Some(cx)) = (host.downcast_ref::<H>(), cx.downcast_ref::<Cx<H>>()) else {
            return Vec::new();
        };
        osc8::dialog_impl(s, p, cx)
    }

    fn paste_dialog_hook<H: TerminalSurfaceHost + 'static>(
        host: &dyn Any,
        p: &Pal,
        cx: &dyn Any,
    ) -> Vec<El> {
        let (Some(s), Some(cx)) = (host.downcast_ref::<H>(), cx.downcast_ref::<Cx<H>>()) else {
            return Vec::new();
        };
        paste::dialog_impl(s, p, cx)
    }

    fn touch_keys_bar_hook<H: TerminalSurfaceHost + 'static>(
        host: &dyn Any,
        p: &Pal,
        wk: &str,
        tab_id: &str,
    ) -> El {
        let Some(s) = host.downcast_ref::<H>() else {
            return fallback::touch_keys(p);
        };
        touch_keys::bar_impl(s, p, wk, tab_id)
    }

    fn narrow_view_hook<H: TerminalSurfaceHost + 'static>(
        host: &dyn Any,
        p: &Pal,
        sid: &str,
    ) -> El {
        let Some(s) = host.downcast_ref::<H>() else {
            return el();
        };
        narrow::view_impl(s, p, sid)
    }

    fn rename_field_hook<H: TerminalSurfaceHost + 'static>(
        host: &dyn Any,
        p: &Pal,
        id: &str,
    ) -> Option<El> {
        let s = host.downcast_ref::<H>()?;
        rename::field(s, p, id)
    }

    pub(super) fn build<H: TerminalSurfaceHost + 'static>() -> OverlayHooks {
        OverlayHooks {
            find_open: find::open_impl,
            find_bar: find::bar_impl::<H>,
            menu_open: menu::open_impl,
            osc8_dialog: osc8_dialog_hook::<H>,
            osc8_answer: osc8::answer_impl,
            paste_dialog: paste_dialog_hook::<H>,
            paste_answer: paste::answer_paste_impl,
            touch_keys_bar: touch_keys_bar_hook::<H>,
            narrow_view: narrow_view_hook::<H>,
            quote_bar: quote::render_bar_impl::<H>,
            quote_origin: quote::origin_impl,
            links_follow: links::follow_with_flags,
            rename_field: rename_field_hook::<H>,
            rename_menu: rename::menu,
            rename_start: rename::start,
            rename_poll: rename::poll,
            rename_reply: rename::apply_rename_reply,
        }
    }
}
