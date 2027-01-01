//! Safe function-pointer hook table and [`ExtensionsCoreOps`] vtable for `pages::extensions` on
//! WebAssembly (`pages::extensions` view, `pages::project_extensions` view, `pages::console_link`
//! UI helpers, and `pages::plugin_update` transitions / `package_flags` / `dispatch_update`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` installs [`ExtensionsCoreOps`] and calls [`install_for`] together before
//! Frame 0 on unsplit web builds, and inside the `settings` split loader (`load_settings_module`)
//! on split builds; entry points fall back to empty/no-op behavior until installed.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::collections::HashMap;

use opencode_kit::model::{PluginInfo, Project};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, Tx, el};

use crate::host::SettingsHost;
use crate::pages::plugin_update::{
    self, Effect as UpdateEffect, Event as UpdateEvent, State as UpdateState,
};

type ExtensionsViewHook = fn(&dyn Any, &Pal) -> El;
type ProjectViewHook = fn(&dyn Any, &Pal, &Project) -> El;
type DispatchUpdateHook = fn(&mut dyn SettingsHost, UpdateEvent, &mut Tx);
type PluginUpdateStepHook = fn(&mut UpdateState, UpdateEvent) -> Vec<UpdateEffect>;
type PackageFlagsHook = fn(&[PluginInfo]) -> HashMap<String, bool>;
type CountFoldTriggerFn =
    fn(&Pal, &'static str, &'static str, usize, bool, fn(&mut dyn SettingsHost, &mut Tx)) -> El;

/// `Copy` vtable of `settings`-resident helpers and host coercions installed once `settings`
/// loads, so `settings_extensions` keeps no direct call edges into shared chrome helpers or
/// `<H as SettingsHost>` / `<H as PopupHost>` vtables.
#[derive(Clone, Copy)]
pub struct ExtensionsCoreOps {
    as_settings_host: fn(&dyn Any) -> Option<&dyn SettingsHost>,
    as_settings_host_mut: fn(&mut dyn Any) -> Option<&mut dyn SettingsHost>,
    servers_switcher: fn(&dyn Any, &Pal) -> Option<El>,
    remote_gui_card: fn(&dyn Any, &Pal) -> Option<El>,
    header_with: fn(&Pal, &str, &str, Option<El>) -> El,
    page: fn(&Pal, &str, El, El) -> El,
    catalog_with: fn(&Pal, &str, Vec<El>, bool) -> El,
    folder_missing: fn(&Pal, &str) -> El,
    count_fold_trigger: CountFoldTriggerFn,
    open_external: fn(&mut dyn SettingsHost, &str, &mut Tx),
    default_dir_for: fn(&dyn SettingsHost, &ServerKey) -> Option<String>,
    load_project_extensions: fn(&mut dyn SettingsHost, &str),
    reset_plugin_updates: fn(&mut UpdateState, bool),
}

#[derive(Clone, Copy)]
struct ExtensionsHooks {
    extensions_view: ExtensionsViewHook,
    project_view: ProjectViewHook,
    dispatch_update: DispatchUpdateHook,
    plugin_update_step: PluginUpdateStepHook,
    package_flags: PackageFlagsHook,
}

thread_local! {
    static CORE_OPS: Cell<Option<ExtensionsCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<ExtensionsHooks>> = const { Cell::new(None) };
}

/// Builds the `settings`-owned [`ExtensionsCoreOps`] table for host `H`.
#[inline(never)]
pub fn build_core_ops<H: SettingsHost + PopupHost + 'static>() -> ExtensionsCoreOps {
    core_ops::build::<H>()
}

/// Registers the `settings`-owned [`ExtensionsCoreOps`] table (idempotent; first install wins).
#[inline]
pub fn install_core_ops(ops: ExtensionsCoreOps) {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(ops));
    }
}

/// Returns `true` once [`install_core_ops`] has populated the `settings`-owned helper table.
#[inline]
pub fn has_core_ops() -> bool {
    CORE_OPS.get().is_some()
}

#[inline]
pub(crate) fn as_settings_host(host: &dyn Any) -> Option<&dyn SettingsHost> {
    match CORE_OPS.get() { Some(core) => (core.as_settings_host)(host), None => None }
}
#[inline]
pub(crate) fn with_settings_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn SettingsHost)) {
    if let Some(core) = CORE_OPS.get()
        && let Some(h) = (core.as_settings_host_mut)(host)
    {
        f(h);
    }
}
#[inline]
pub(super) fn servers_switcher(host: &dyn Any, p: &Pal) -> Option<El> {
    match CORE_OPS.get() { Some(core) => (core.servers_switcher)(host, p), None => None }
}
#[inline]
pub(super) fn remote_gui_card(host: &dyn Any, p: &Pal) -> Option<El> {
    match CORE_OPS.get() { Some(core) => (core.remote_gui_card)(host, p), None => None }
}
#[inline]
pub(crate) fn header_with_ops(p: &Pal, title: &str, description: &str, actions: Option<El>) -> El {
    match CORE_OPS.get() { Some(core) => (core.header_with)(p, title, description, actions), None => el() }
}
#[inline]
pub(crate) fn page_ops(p: &Pal, key: &str, head: El, body: El) -> El {
    match CORE_OPS.get() { Some(core) => (core.page)(p, key, head, body), None => el() }
}
#[inline]
pub(crate) fn catalog_with(p: &Pal, key: &str, rows: Vec<El>, rules: bool) -> El {
    match CORE_OPS.get() { Some(core) => (core.catalog_with)(p, key, rows, rules), None => el() }
}
#[inline]
pub(crate) fn folder_missing(p: &Pal, dir: &str) -> El {
    match CORE_OPS.get() { Some(core) => (core.folder_missing)(p, dir), None => el() }
}
#[inline]
pub(crate) fn count_fold_trigger(
    p: &Pal, key: &'static str, title: &'static str, count: usize, open: bool, press: fn(&mut dyn SettingsHost, &mut Tx),
) -> El {
    match CORE_OPS.get() { Some(core) => (core.count_fold_trigger)(p, key, title, count, open, press), None => el() }
}
#[inline]
pub(crate) fn open_external(host: &mut dyn SettingsHost, url: &str, tx: &mut Tx) {
    if let Some(core) = CORE_OPS.get() { (core.open_external)(host, url, tx); }
}
#[inline]
pub(super) fn default_dir_for(s: &dyn SettingsHost, server: &ServerKey) -> Option<String> {
    match CORE_OPS.get() { Some(core) => (core.default_dir_for)(s, server), None => None }
}
#[inline]
pub(crate) fn load_project_extensions(s: &mut dyn SettingsHost, dir: &str) {
    if let Some(core) = CORE_OPS.get() { (core.load_project_extensions)(s, dir); }
}
#[inline]
pub(crate) fn reset_plugin_updates(state: &mut UpdateState, unsupported: bool) {
    if let Some(core) = CORE_OPS.get() { (core.reset_plugin_updates)(state, unsupported); }
}

/// Installs the live `ExtensionsHooks` table (idempotent) for host `H`.
///
/// Bounds `H: 'static` only so `settings_extensions` emits no host-trait vtable relocation.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
}

pub(super) fn extensions_view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    match HOOKS.get() {
        Some(hooks) => (hooks.extensions_view)(s, p),
        None => el(),
    }
}

pub(crate) fn project_view<H: SettingsHost + 'static>(s: &H, p: &Pal, x: &Project) -> El {
    match HOOKS.get() {
        Some(hooks) => (hooks.project_view)(s, p, x),
        None => el(),
    }
}

/// Forwards plugin-update events once loaded; pre-load, preserves `ServerChanged` and `Disposed`
/// without pulling the full transition table or `Effect` executor into `settings.wasm`
/// (`ListLoaded` is a no-op before any check/update populates `findings`).
pub(super) fn dispatch_update(s: &mut dyn SettingsHost, event: UpdateEvent, tx: &mut Tx) {
    match HOOKS.get() {
        Some(hooks) => (hooks.dispatch_update)(s, event, tx),
        None => match event {
            UpdateEvent::ServerChanged { unsupported } => {
                plugin_update::reset_for_server(
                    &mut s.settings_pages_mut().extensions.updates,
                    unsupported,
                );
            }
            UpdateEvent::Disposed => {
                s.settings_pages_mut().extensions.updates = UpdateState::Disposed;
            }
            _ => {}
        },
    }
}

pub(crate) fn plugin_update_step(state: &mut UpdateState, event: UpdateEvent) -> Vec<UpdateEffect> {
    match HOOKS.get() {
        Some(hooks) => (hooks.plugin_update_step)(state, event),
        None => match event {
            UpdateEvent::ServerChanged { unsupported } => {
                plugin_update::reset_for_server(state, unsupported);
                Vec::new()
            }
            UpdateEvent::Disposed => {
                *state = UpdateState::Disposed;
                Vec::new()
            }
            _ => Vec::new(),
        },
    }
}

/// Extracts `target -> outdated` flags once loaded; pre-load, `findings` is empty so returning an
/// empty map leaves `ListLoaded` reconciliation exact while keeping `HashMap` collection out of
/// `settings.wasm`.
pub(crate) fn package_flags(plugins: &[PluginInfo]) -> HashMap<String, bool> {
    match HOOKS.get() {
        Some(hooks) => (hooks.package_flags)(plugins),
        None => HashMap::new(),
    }
}

/// `settings`-owned core bindings reachable exclusively through [`build_core_ops`].
mod core_ops {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use opencode_ui::popup::PopupHost;
    use rune::El;

    use super::ExtensionsCoreOps;
    use crate::host::SettingsHost;
    use crate::pages::{self, extensions, plugin_update, project, project_extensions, servers};

    fn as_settings_host<H: SettingsHost + 'static>(host: &dyn Any) -> Option<&dyn SettingsHost> {
        match host.downcast_ref::<H>() { Some(s) => Some(s), None => None }
    }
    fn as_settings_host_mut<H: SettingsHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn SettingsHost> {
        match host.downcast_mut::<H>() { Some(s) => Some(s), None => None }
    }
    fn servers_switcher<H: SettingsHost + PopupHost + 'static>(host: &dyn Any, p: &Pal) -> Option<El> {
        match host.downcast_ref::<H>() { Some(s) => servers::switcher(s, p), None => None }
    }
    fn remote_gui_card<H: SettingsHost + 'static>(host: &dyn Any, p: &Pal) -> Option<El> {
        match host.downcast_ref::<H>() { Some(s) => extensions::remote_gui_plugins_card(s, p), None => None }
    }

    pub(super) fn build<H: SettingsHost + PopupHost + 'static>() -> ExtensionsCoreOps {
        ExtensionsCoreOps {
            as_settings_host: as_settings_host::<H>,
            as_settings_host_mut: as_settings_host_mut::<H>,
            servers_switcher: servers_switcher::<H>,
            remote_gui_card: remote_gui_card::<H>,
            header_with: pages::header_with,
            page: pages::page,
            catalog_with: pages::catalog_with,
            folder_missing: project::folder_missing,
            count_fold_trigger: crate::count_fold_trigger::<H>,
            open_external: crate::open_external,
            default_dir_for: extensions::default_dir_for,
            load_project_extensions: project_extensions::load,
            reset_plugin_updates: plugin_update::reset_for_server,
        }
    }
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use super::ExtensionsHooks;
    use crate::pages::{extensions, plugin_update, project_extensions};

    pub(super) fn build<H: 'static>() -> ExtensionsHooks {
        ExtensionsHooks {
            extensions_view: extensions::view_any::<H>,
            project_view: project_extensions::view_any::<H>,
            dispatch_update: extensions::dispatch_update_impl,
            plugin_update_step: plugin_update::step_impl,
            package_flags: plugin_update::package_flags_impl,
        }
    }
}
