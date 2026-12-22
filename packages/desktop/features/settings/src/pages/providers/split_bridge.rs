//! Safe function-pointer hook table, `ProvidersCoreOps` vtable, load-state tracking, and unloaded
//! placeholder for the lazy `settings_providers` WebAssembly chunk (`pages::providers` view,
//! removal confirmation modal, and account-action effects).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `Accounts`, `Removal`, `Event`, `Effect`, `Accounts::step`, `Accounts::blur`, and inline
//! `Close`/`Cancel` handling stay eager; `opencode-desktop` installs [`ProvidersCoreOps`] via
//! [`build_core_for`] / [`install_core_ops`] from the `settings` chunk (or eagerly before Frame 0
//! on unsplit web builds) and calls [`install_for`] exclusively from its `settings_providers`
//! loader (or eagerly before Frame 0 on unsplit web builds).

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{Menu, PopupHost};
use opencode_ui::widgets::{BODY, button};
use rune::machine::Effects;
use rune::{Cx, El, TextEdit, Tracked, Tx, col, row, text};
use rune_kit::{ButtonVariant, Loader};

use super::{Accounts, Effect, Event};
use crate::PROVIDER_REMOVAL_OVERLAY_ID;
use crate::host::SettingsHost;
use crate::pages::models::ConsoleGroup;
use crate::pages::{Page, header_with, page, servers};

/// Load lifecycle mirrored from `opencode-desktop`'s `settings_providers` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type ViewHook = fn(&dyn Any, &Pal) -> El;
type ConfirmationHook = fn(&dyn Any, &Pal, &dyn Any) -> Vec<El>;
type StepAccountsHook = fn(&mut dyn SettingsHost, Event, &mut Tx);
type ReloadHook = fn(&mut dyn Any);

pub(super) type MenuOpenCb = Box<dyn Fn(&mut dyn Any, &mut Tx)>;
pub(super) type MenuPickCb = Box<dyn FnOnce(&mut dyn Any, Option<&str>, &mut Tx)>;

/// `Copy` vtable of `settings`-resident helpers and host coercions installed once `settings`
/// loads, so `settings_providers` never retains direct edges to `models`, `servers::switcher`,
/// `go_usage::trigger`, `Accounts::step`, or `<H as SettingsHost>` / `<H as PopupHost>` vtables.
#[derive(Clone, Copy)]
pub struct ProvidersCoreOps {
    as_settings_host: fn(&dyn Any) -> Option<&dyn SettingsHost>,
    as_settings_host_mut: fn(&mut dyn Any) -> Option<&mut dyn SettingsHost>,
    console_group: fn(&dyn SettingsHost) -> Option<ConsoleGroup>,
    open_for_provider: fn(&mut dyn SettingsHost, &str, &mut Tx),
    popular: fn() -> &'static [&'static str],
    servers_switcher: fn(&dyn Any, &Pal) -> Option<El>,
    go_usage_trigger: fn(&dyn Any, &Pal) -> Option<El>,
    menu_open: fn(&dyn Any, &str) -> bool,
    wire_menu_button: fn(El, String, MenuOpenCb) -> El,
    popup_open: fn(&mut dyn Any, Menu, String, &mut Tx, MenuPickCb),
    step_machine: fn(&mut Accounts, Event) -> Effects<Effect>,
}

#[derive(Clone, Copy)]
struct ProvidersHooks {
    view: ViewHook,
    confirmation: ConfirmationHook,
    step_accounts: StepAccountsHook,
}

thread_local! {
    static CORE_OPS: Cell<Option<ProvidersCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<ProvidersHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadHook>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
    static PENDING_EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

/// Builds the `settings`-resident helper table for host `H`.
#[inline(never)]
pub fn build_core_for<H: SettingsHost + PopupHost + 'static>() -> ProvidersCoreOps {
    core_cold::build::<H>()
}

/// Installs `ops` for subsequent `settings_providers` calls (idempotent; first install wins).
pub fn install_core_ops(ops: ProvidersCoreOps) {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(ops));
    }
}

/// Returns `true` once [`install_core_ops`] has populated the `settings`-resident helper table.
#[inline]
pub fn has_core_ops() -> bool { CORE_OPS.get().is_some() }

#[inline]
pub(super) fn as_settings_host(host: &dyn Any) -> Option<&dyn SettingsHost> {
    match CORE_OPS.get() { Some(core) => (core.as_settings_host)(host), None => None }
}
#[inline]
fn as_settings_host_mut(host: &mut dyn Any) -> Option<&mut dyn SettingsHost> {
    match CORE_OPS.get() { Some(core) => (core.as_settings_host_mut)(host), None => None }
}
#[inline]
pub(super) fn rename_field_mut(host: &mut dyn Any) -> Option<&mut TextEdit> {
    as_settings_host_mut(host)?.settings_pages_mut().accounts.field_mut()
}
#[inline]
pub(super) fn with_settings_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn SettingsHost)) {
    if let Some(h) = as_settings_host_mut(host) { f(h); }
}
#[inline]
pub(super) fn with_settings_host_mut_or<R>(host: &mut dyn Any, default: R, f: impl FnOnce(&mut dyn SettingsHost) -> R) -> R {
    match as_settings_host_mut(host) { Some(h) => f(h), None => default }
}
#[inline]
pub(super) fn console_group(s: &dyn SettingsHost) -> Option<ConsoleGroup> {
    match CORE_OPS.get() { Some(core) => (core.console_group)(s), None => None }
}
#[inline]
pub(super) fn open_for_provider(s: &mut dyn SettingsHost, provider: &str, tx: &mut Tx) {
    if let Some(core) = CORE_OPS.get() { (core.open_for_provider)(s, provider, tx); }
}
#[inline]
pub(super) fn popular() -> &'static [&'static str] {
    match CORE_OPS.get() { Some(core) => (core.popular)(), None => &[] }
}
#[inline]
pub(super) fn servers_switcher(host: &dyn Any, p: &Pal) -> Option<El> {
    match CORE_OPS.get() { Some(core) => (core.servers_switcher)(host, p), None => None }
}
#[inline]
pub(super) fn go_usage_trigger(host: &dyn Any, p: &Pal) -> Option<El> {
    match CORE_OPS.get() { Some(core) => (core.go_usage_trigger)(host, p), None => None }
}
#[inline]
pub(super) fn menu_open(host: &dyn Any, anchor: &str) -> bool {
    match CORE_OPS.get() { Some(core) => (core.menu_open)(host, anchor), None => false }
}
#[inline]
pub(super) fn wire_menu_button(trigger: El, anchor: String, on_open: MenuOpenCb) -> El {
    match CORE_OPS.get() { Some(core) => (core.wire_menu_button)(trigger, anchor, on_open), None => trigger }
}
#[inline]
pub(super) fn popup_open(host: &mut dyn Any, menu: Menu, anchor: String, tx: &mut Tx, pick: MenuPickCb) {
    if let Some(core) = CORE_OPS.get() { (core.popup_open)(host, menu, anchor, tx, pick); }
}
#[inline]
pub(super) fn step_machine(accounts: &mut Accounts, event: Event) -> Effects<Effect> {
    match CORE_OPS.get() { Some(core) => (core.step_machine)(accounts, event), None => Effects::none() }
}

#[inline]
fn touch_ready() {
    MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
    READY_GEN.with(Tracked::touch);
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn wake_host() {
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

/// Registers host callbacks used to schedule chunk loads or reload after a stale-build failure.
pub fn register_host(wake: fn(), reload: ReloadHook) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
}

/// Updates the mirrored loader phase and invalidates subscribed Settings regions on change.
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur == next
        || cur == LoadState::Ready
        || (matches!(cur, LoadState::Failed { stale: true }) && next != LoadState::Ready)
    {
        return;
    }
    LOAD_STATE.set(next);
    touch_ready();
}

#[inline]
pub fn load_state() -> LoadState { LOAD_STATE.get() }
#[inline]
pub fn is_ready() -> bool { HOOKS.get().is_some() }
#[inline]
pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
#[inline]
pub fn has_deferred() -> bool { DEFERRED_RENDERED.get() }
#[inline]
pub fn take_deferred() -> bool { DEFERRED_RENDERED.replace(false) }

#[inline]
pub fn has_pending_view() -> bool {
    DEFERRED_RENDERED.get()
        || has_request()
        || PENDING_EVENTS.with(|q| !q.borrow().is_empty())
        || matches!(LOAD_STATE.get(), LoadState::Loading | LoadState::Failed { stale: false })
}

pub fn take_requests() -> (bool, bool) {
    let load = LOAD_REQ.replace(false);
    let retry = RETRY_REQ.replace(false);
    (load, retry)
}

pub fn take_driver_reset() -> bool { NEEDS_DRIVER_RESET.replace(false) }

/// Drops any non-close account events queued before `settings_providers` finished loading.
pub fn clear_pending_events() {
    PENDING_EVENTS.with(|q| q.borrow_mut().clear());
}

/// Clears pending load state when leaving Providers or closing Settings before the chunk settles.
/// Preserves terminal `Ready` and stale-build states.
pub fn cancel_pending() {
    DEFERRED_RENDERED.set(false);
    clear_pending_events();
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

/// Clears pending state when the host window closes before the chunk settles.
pub fn reset_on_close() {
    cancel_pending();
}

/// Replays queued non-close account events once both [`ProvidersCoreOps`] and hooks are installed.
/// Takes `&mut dyn Any` so `settings_providers` never coerces the host to `dyn SettingsHost`.
pub fn replay_pending_events(host: &mut dyn Any, tx: &mut Tx) -> bool {
    let events = PENDING_EVENTS.with(|q| std::mem::take(&mut *q.borrow_mut()));
    if events.is_empty() { return false; }
    let Some(hooks) = HOOKS.get() else { return false };
    let Some(s) = as_settings_host_mut(host) else { return false };
    for event in events {
        (hooks.step_accounts)(s, event, tx);
    }
    true
}

/// Installs the live `ProvidersHooks` table (idempotent) for host `H`.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    NEEDS_DRIVER_RESET.set(false);
    set_state(LoadState::Ready);
}

fn request_load() {
    if LOAD_STATE.get() == LoadState::Idle && !LOAD_REQ.replace(true) {
        wake_host();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) {
        return;
    }
    let prev_retry = RETRY_REQ.replace(true);
    let prev_load = LOAD_REQ.replace(true);
    if !prev_retry || !prev_load {
        wake_host();
    }
}

fn providers_visible(s: &dyn SettingsHost) -> bool {
    s.settings_open() && s.settings_pages().page == Page::Providers
}

pub(super) fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    match HOOKS.get() {
        Some(hooks) => (hooks.view)(s, p),
        None => {
            // Do not call `cancel_pending()` during render (`touch_ready()` mutates `Tracked`);
            // `poll_if_pending` / `on_settings_closed` cancel any unsettled load outside render.
            if providers_visible(s) {
                DEFERRED_RENDERED.set(true);
                subscribe_ready();
                request_load();
            }
            fallback_view::<H>(p, servers::switcher(s, p), LOAD_STATE.get())
        }
    }
}

pub(super) fn confirmation<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    match HOOKS.get() {
        Some(hooks) => (hooks.confirmation)(s, p, cx),
        None => {
            if providers_visible(s) && matches!(s.settings_pages().accounts, Accounts::Confirm(_)) {
                DEFERRED_RENDERED.set(true);
                subscribe_ready();
                request_load();
            }
            Vec::new()
        }
    }
}

/// Forwards account events once loaded; pre-load, applies `Close` and `Cancel` inline (clearing
/// queued events without starting a chunk fetch) and queues visible-page events until installed.
pub(super) fn step_accounts(s: &mut dyn SettingsHost, event: Event, tx: &mut Tx) {
    match HOOKS.get() {
        Some(hooks) => (hooks.step_accounts)(s, event, tx),
        None => match event {
            Event::Close | Event::Cancel => {
                clear_pending_events();
                tx.instant();
                let was_confirm = matches!(s.settings_pages().accounts, Accounts::Confirm(_));
                let _ = s.settings_pages_mut().accounts.step(event);
                if was_confirm { s.on_overlay_closed(PROVIDER_REMOVAL_OVERLAY_ID); }
            }
            other => {
                if !providers_visible(s) || matches!(LOAD_STATE.get(), LoadState::Failed { .. }) {
                    return;
                }
                if matches!(other, Event::Submit)
                    && matches!(s.settings_pages().accounts, Accounts::Idle)
                    && PENDING_EVENTS.with(|q| q.borrow().is_empty())
                {
                    return;
                }
                PENDING_EVENTS.with(|q| q.borrow_mut().push(other));
                DEFERRED_RENDERED.set(true);
                request_load();
            }
        },
    }
}

fn fallback_view<H: 'static>(p: &Pal, switcher: Option<El>, state: LoadState) -> El {
    let k = &kit(p);
    let content = match state {
        LoadState::Failed { stale } => {
            let (action_label, action_key) = if stale {
                (t!("rune.plugins.reload"), "settings-providers-split-reload")
            } else {
                (t!("common.retry"), "settings-providers-split-retry")
            };
            let action = button(action_label, ButtonVariant::Neutral)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if stale {
                        if let Some(reload) = HOST_RELOAD.get() { reload(s); }
                        return;
                    }
                    request_retry();
                    touch_ready();
                })
                .build(k)
                .key(action_key);
            row()
                .key("settings-providers-split-failed")
                .w_full()
                .gap(12.0)
                .center_y()
                .child(text(t!("common.requestFailed")).role("alert").font(BODY).color(p.muted).wrap().grow(1.0).shrink().min_w(0.0))
                .child(action)
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => row()
            .key("settings-providers-split-loading")
            .role("status")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(Loader::new().size(14.0).build(k))
            .child(text(t!("common.loading")).font(BODY).color(p.muted)),
    };
    let pad = if crate::rows_wrap() { 14.0 } else { 16.0 };
    let card = col().key("settings-providers").w_full().padding(pad).radius(8.0).fill(p.layer1).box_shadow(Pal::ring_in(p.border)).child(content);
    page(p, "settings-providers-page", header_with(p, t!("settings.providers.title"), t!("settings.providers.description"), switcher), card)
}

/// Core submodule bindings reachable exclusively through [`build_core_for`].
mod core_cold {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use opencode_ui::popup::{self, Menu, MenuButton as _, PopupHost};
    use rune::machine::Effects;
    use rune::{El, Tx};

    use super::{MenuOpenCb, MenuPickCb, ProvidersCoreOps};
    use crate::host::SettingsHost;
    use crate::pages::providers::{Accounts, Effect, Event};
    use crate::pages::{go_usage, models, servers};

    fn as_settings_host_impl<H: SettingsHost + 'static>(host: &dyn Any) -> Option<&dyn SettingsHost> {
        host.downcast_ref::<H>().map(|s| s as &dyn SettingsHost)
    }
    fn as_settings_host_mut_impl<H: SettingsHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn SettingsHost> {
        host.downcast_mut::<H>().map(|s| s as &mut dyn SettingsHost)
    }
    fn popular_impl() -> &'static [&'static str] { &models::POPULAR }
    fn servers_switcher_impl<H: SettingsHost + PopupHost + 'static>(host: &dyn Any, p: &Pal) -> Option<El> {
        match host.downcast_ref::<H>() { Some(s) => servers::switcher(s, p), None => None }
    }
    fn go_usage_trigger_impl<H: SettingsHost + 'static>(host: &dyn Any, p: &Pal) -> Option<El> {
        match host.downcast_ref::<H>() { Some(s) => go_usage::trigger(s, p), None => None }
    }
    fn menu_open_impl<H: PopupHost + 'static>(host: &dyn Any, anchor: &str) -> bool {
        host.downcast_ref::<H>().is_some_and(|s| s.popup().open_at(anchor))
    }
    fn wire_menu_button_impl<H: PopupHost + 'static>(trigger: El, anchor: String, on_open: MenuOpenCb) -> El {
        trigger.menu_button(anchor, move |s: &mut H, tx: &mut Tx| on_open(s, tx))
    }
    fn popup_open_impl<H: PopupHost + 'static>(host: &mut dyn Any, menu: Menu, anchor: String, tx: &mut Tx, pick: MenuPickCb) {
        if let Some(s) = host.downcast_mut::<H>() {
            popup::open(s, menu, anchor, tx, move |s: &mut H, picked: Option<&str>, tx: &mut Tx| pick(s, picked, tx));
        }
    }
    fn step_machine_impl(accounts: &mut Accounts, event: Event) -> Effects<Effect> { accounts.step(event) }

    pub(super) fn build<H: SettingsHost + PopupHost + 'static>() -> ProvidersCoreOps {
        ProvidersCoreOps {
            as_settings_host: as_settings_host_impl::<H>,
            as_settings_host_mut: as_settings_host_mut_impl::<H>,
            console_group: models::console_group,
            open_for_provider: models::open_for_provider,
            popular: popular_impl,
            servers_switcher: servers_switcher_impl::<H>,
            go_usage_trigger: go_usage_trigger_impl::<H>,
            menu_open: menu_open_impl::<H>,
            wire_menu_button: wire_menu_button_impl::<H>,
            popup_open: popup_open_impl::<H>,
            step_machine: step_machine_impl,
        }
    }
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
///
/// Every entry point bounds `H: 'static` only so `settings_providers` never emits
/// `<H as SettingsHost>` or `<H as PopupHost>` vtable relocations into shared modules.
mod cold {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use rune::{Cx, El};

    use super::ProvidersHooks;
    use crate::pages::providers::view;

    fn view_hook<H: 'static>(host: &dyn Any, p: &Pal) -> El { view::view_any::<H>(host, p) }

    fn confirmation_hook<H: 'static>(host: &dyn Any, p: &Pal, cx: &dyn Any) -> Vec<El> {
        let Some(cx) = cx.downcast_ref::<Cx<H>>() else { return Vec::new() };
        view::confirmation_any::<H>(host, p, cx)
    }

    pub(super) fn build<H: 'static>() -> ProvidersHooks {
        ProvidersHooks { view: view_hook::<H>, confirmation: confirmation_hook::<H>, step_accounts: view::step_accounts_impl }
    }
}
