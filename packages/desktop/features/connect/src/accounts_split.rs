//! Safe function-pointer hook table, `connect`-owned [`AccountsCoreOps`] vtable, and unloaded
//! placeholder for the lazy `connect_accounts` WebAssembly chunk (`steps::accounts` and
//! `dialog::accounts`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-connect` has no
//! `build.rs` check-cfg for `rune_wasm_split`. Native builds bypass this module completely.
//! Unsplit `wasm32` builds call [`install_eager`] synchronously before Frame 0; split `wasm32`
//! builds install [`AccountsCoreOps`] from `connect` (via `connect_accounts_core_ops`) and call
//! [`install_for`] exclusively from the `connect_accounts` chunk loader.

use std::any::Any;
use std::cell::Cell;

use opencode_kit::integration::Integration;
use opencode_ui::palette::{Pal, kit};
use rune::{El, KeyEvent, Tx, col, row, text};
use rune_kit::ButtonVariant;

use crate::ConnectHost;
use crate::dialog::{self, AccountAction, Dialog, Event, Provider, Step, Transition};
use crate::machine::State as Conn;
use crate::ui::{self, BODY};

/// Load lifecycle mirrored from the host's `connect_accounts` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type ViewHook = fn(&dyn Any, &Pal, bool, Option<&str>) -> El;
type TransitionHook = fn(&Dialog, &Provider, &AccountAction, &Conn, Event, AccountsCoreOps) -> Transition;
type MenuKeyHook = fn(&mut dyn ConnectHost, &KeyEvent, &mut Tx) -> bool;
type ReloadHook = fn(&mut dyn Any, &mut Tx);

/// `Copy` table of `connect`-owned helpers invoked indirectly by `connect_accounts` so `connect`'s
/// dialog state machine and sign-in helpers stay inside `connect.wasm`.
#[derive(Clone, Copy)]
pub struct AccountsCoreOps {
    open_accounts: fn(&mut dyn ConnectHost, &str, bool, &mut Tx),
    connect_event: fn(&mut dyn ConnectHost, Event, &mut Tx),
    dialog_integration_of: for<'a, 'b> fn(&'a dyn ConnectHost, &'b str) -> Option<&'a Integration>,
    read_only: fn() -> String,
    close_menu: fn(&mut dyn ConnectHost, bool, &mut Tx) -> bool,
    pub(crate) clone_dialog: fn(&Dialog) -> Dialog,
    pub(crate) clone_conn: fn(&Conn) -> Conn,
    pub(crate) with_step: fn(&Dialog, &Provider, Step) -> Dialog,
    pub(crate) close_last_account: fn(&Dialog, &Provider, Conn) -> Dialog,
    pub(crate) after_accounts: fn(&Provider, AccountAction, Conn) -> Step,
    pub(crate) conn_method_count: fn(&Conn) -> usize,
    pub(crate) account_add_single: fn(&Dialog, &Provider, &Step, &Conn) -> Transition,
}

#[derive(Clone, Copy)]
struct AccountsHooks {
    view: ViewHook,
    transition: TransitionHook,
    menu_key: MenuKeyHook,
}

thread_local! {
    static CORE_OPS: Cell<Option<AccountsCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<AccountsHooks>> = const { Cell::new(None) };
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadHook>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
}

/// Builds the `connect`-owned core helper vtable. On split `wasm32`, call solely from
/// `#[rune::split("connect", symbol = "connect_accounts_core_ops")]`.
#[inline(never)]
pub fn build_core_ops() -> AccountsCoreOps {
    AccountsCoreOps {
        open_accounts: crate::open_accounts,
        connect_event: crate::connect_event,
        dialog_integration_of: crate::catalog::dialog_integration_of,
        read_only: crate::run::read_only,
        close_menu: crate::steps::close_menu,
        clone_dialog: Dialog::clone,
        clone_conn: Conn::clone,
        with_step: dialog::with_step,
        close_last_account: dialog::close_last_account,
        after_accounts: dialog::after_accounts,
        conn_method_count: |c| crate::machine::catalog(c).map_or(0, |cat| cat.methods.len()),
        account_add_single: dialog::account_add_single,
    }
}

#[inline]
pub fn has_core_ops() -> bool {
    CORE_OPS.with(|c| c.get().is_some())
}

pub fn install_core_ops(ops: AccountsCoreOps) {
    CORE_OPS.with(|c| c.set(Some(ops)));
}

#[inline]
pub fn register_host(wake: fn(), reload: ReloadHook) {
    HOST_WAKE.with(|c| c.set(Some(wake)));
    HOST_RELOAD.with(|c| c.set(Some(reload)));
}

#[inline]
pub fn set_load_state(state: LoadState) {
    LOAD_STATE.with(|c| c.set(state));
}

#[inline]
pub fn has_request() -> bool {
    LOAD_REQ.with(Cell::get) || RETRY_REQ.with(Cell::get)
}

#[inline]
pub fn take_retry_request() -> bool {
    RETRY_REQ.with(|c| c.replace(false))
}

#[inline]
pub fn clear_requests() {
    LOAD_REQ.with(|c| c.set(false));
    RETRY_REQ.with(|c| c.set(false));
}

/// Installs the `connect_accounts` hook table. On split `wasm32`, call solely from inside
/// `#[rune::split("connect_accounts")]`.
#[inline(never)]
pub fn install_for<H: ConnectHost + 'static>() {
    HOOKS.with(|c| c.set(Some(AccountsHooks {
        view: |any, p, can_add, identity| {
            let Some(host) = any.downcast_ref::<H>() else { return col() };
            crate::steps::accounts::view(host, p, can_add, identity)
        },
        transition: crate::dialog::accounts::account,
        menu_key: crate::steps::accounts::menu_key,
    })));
}

/// Installs both `AccountsCoreOps` and live hooks synchronously for unsplit `wasm32` builds.
pub fn install_eager<H: ConnectHost + 'static>() {
    install_core_ops(build_core_ops());
    install_for::<H>();
    set_load_state(LoadState::Ready);
}

/// Opens `provider`'s accounts step via the installed `connect`-owned core helper.
pub fn open_accounts(host: &mut dyn ConnectHost, provider: &str, from_settings: bool, tx: &mut Tx) {
    if let Some(ops) = CORE_OPS.with(Cell::get) {
        (ops.open_accounts)(host, provider, from_settings, tx);
    }
}

pub(crate) fn connect_event(host: &mut dyn ConnectHost, event: Event, tx: &mut Tx) {
    if let Some(ops) = CORE_OPS.with(Cell::get) {
        (ops.connect_event)(host, event, tx);
    }
}

pub(crate) fn dialog_integration_of<'a>(host: &'a dyn ConnectHost, id: &str) -> Option<&'a Integration> {
    let ops = CORE_OPS.with(Cell::get)?;
    (ops.dialog_integration_of)(host, id)
}

pub(crate) fn read_only() -> String {
    CORE_OPS.with(Cell::get).map_or_else(
        || opencode_i18n::t!("rune.jobs.readOnly").to_owned(),
        |ops| (ops.read_only)(),
    )
}

pub(crate) fn close_menu(host: &mut dyn ConnectHost, by_keys: bool, tx: &mut Tx) -> bool {
    CORE_OPS.with(Cell::get).is_some_and(|ops| (ops.close_menu)(host, by_keys, tx))
}

fn request_load() {
    if !LOAD_REQ.with(|c| c.replace(true))
        && let Some(wake) = HOST_WAKE.with(Cell::get)
    {
        wake();
    }
}

pub(crate) fn view<H: ConnectHost + 'static>(s: &H, p: &Pal, can_add: bool, identity: Option<&str>) -> El {
    if let (Some(hooks), Some(_)) = (HOOKS.with(Cell::get), CORE_OPS.with(Cell::get)) {
        return (hooks.view)(s, p, can_add, identity);
    }
    let state = LOAD_STATE.with(Cell::get);
    if matches!(state, LoadState::Idle | LoadState::Ready) {
        request_load();
    }
    match state {
        LoadState::Failed { stale } => {
            let msg = if stale {
                "Reload the page to open accounts with the latest build."
            } else {
                "Check your connection and try again."
            };
            let btn = if stale {
                ui::button(opencode_i18n::t!("rune.plugins.reload"), ButtonVariant::Contrast)
                    .on_press(|s: &mut H, tx: &mut Tx| {
                        tx.instant();
                        if let Some(reload) = HOST_RELOAD.with(Cell::get) { reload(s, tx); }
                    })
                    .build(&kit(p))
            } else {
                ui::button(opencode_i18n::t!("common.retry"), ButtonVariant::Contrast)
                    .on_press(|_: &mut H, tx: &mut Tx| {
                        tx.instant();
                        RETRY_REQ.with(|c| c.set(true));
                        LOAD_REQ.with(|c| c.set(true));
                        if let Some(wake) = HOST_WAKE.with(Cell::get) { wake(); }
                    })
                    .build(&kit(p))
            };
            col()
                .key("connect-accounts-failed")
                .px(8.0)
                .py(12.0)
                .gap(12.0)
                .child(text(msg).font(BODY).color(p.muted).wrap().w_full())
                .child(row().gap(8.0).child(btn))
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => col().px(8.0).py(12.0).child(
            ui::status_row(p, "connect-accounts-loading", opencode_i18n::t!("provider.connect.status.inProgress")),
        ),
    }
}

pub(crate) fn transition(d: &Dialog, p: &Provider, action: &AccountAction, connect: &Conn, e: Event) -> Transition {
    if let (Some(hooks), Some(ops)) = (HOOKS.with(Cell::get), CORE_OPS.with(Cell::get)) {
        return (hooks.transition)(d, p, action, connect, e, ops);
    }
    if !matches!(LOAD_STATE.with(Cell::get), LoadState::Failed { .. }) {
        request_load();
    }
    (d.clone(), Vec::new())
}

pub(crate) fn menu_key(host: &mut dyn ConnectHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    HOOKS.with(Cell::get).is_some_and(|hooks| (hooks.menu_key)(host, ev, tx))
}
