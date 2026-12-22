//! Safe function-pointer hook table and [`ProvidersCoreOps`] vtable for `pages::providers` on
//! WebAssembly (view, removal confirmation modal, and account-action effects).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` installs [`ProvidersCoreOps`] (via [`build_core_for`] / [`install_core_ops`])
//! and calls [`install_for`] together before Frame 0 on unsplit web builds, and inside the
//! `settings` split loader (`load_settings_module`) on split builds; entry points fall back to
//! empty/no-op behavior (while preserving inline `Close`/`Cancel`) until installed.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;

use opencode_ui::palette::Pal;
use opencode_ui::popup::{Menu, PopupHost};
use rune::machine::Effects;
use rune::{Cx, El, TextEdit, Tx, el};

use super::{Accounts, Effect, Event};
use crate::PROVIDER_REMOVAL_OVERLAY_ID;
use crate::host::SettingsHost;
use crate::pages::models::ConsoleGroup;

type ViewHook = fn(&dyn Any, &Pal) -> El;
type ConfirmationHook = fn(&dyn Any, &Pal, &dyn Any) -> Vec<El>;
type StepAccountsHook = fn(&mut dyn SettingsHost, Event, &mut Tx);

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

/// Installs the live `ProvidersHooks` table (idempotent) for host `H`.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
}

pub(super) fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    match HOOKS.get() {
        Some(hooks) => (hooks.view)(s, p),
        None => el(),
    }
}

pub(super) fn confirmation<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    match HOOKS.get() {
        Some(hooks) => (hooks.confirmation)(s, p, cx),
        None => Vec::new(),
    }
}

/// Forwards account events once installed; pre-install, applies `Close` and `Cancel` inline and
/// ignores other events.
pub(super) fn step_accounts(s: &mut dyn SettingsHost, event: Event, tx: &mut Tx) {
    match HOOKS.get() {
        Some(hooks) => (hooks.step_accounts)(s, event, tx),
        None => match event {
            Event::Close | Event::Cancel => {
                tx.instant();
                let was_confirm = matches!(s.settings_pages().accounts, Accounts::Confirm(_));
                let _ = s.settings_pages_mut().accounts.step(event);
                if was_confirm { s.on_overlay_closed(PROVIDER_REMOVAL_OVERLAY_ID); }
            }
            _ => {}
        },
    }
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
