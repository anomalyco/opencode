//! Safe function-pointer hook table, load-state tracking, and unloaded placeholder for the lazy
//! `settings_extensions` WebAssembly chunk (`pages::extensions` view, `pages::project_extensions`
//! view, `pages::console_link` UI helpers, and `pages::plugin_update` transitions / `package_flags`
//! / `dispatch_update`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_for`] synchronously before Frame 0 on unsplit web builds and
//! exclusively from its `settings_extensions` split loader on split builds.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{PluginInfo, Project};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::PopupHost;
use opencode_ui::widgets::{BODY, button};
use rune::{El, Tracked, Tx, col, el, row, text};
use rune_kit::{ButtonVariant, Loader};

use crate::host::SettingsHost;
use crate::pages::plugin_update::{
    self, Effect as UpdateEffect, Event as UpdateEvent, State as UpdateState,
};
use crate::pages::{header_with, page, servers};

/// Load lifecycle mirrored from `opencode-desktop`'s `settings_extensions` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type ExtensionsViewHook = fn(&dyn Any, &Pal) -> El;
type ProjectViewHook = fn(&dyn Any, &Pal, &Project) -> El;
type DispatchUpdateHook = fn(&mut dyn SettingsHost, UpdateEvent, &mut Tx);
type PluginUpdateStepHook = fn(&mut UpdateState, UpdateEvent) -> Vec<UpdateEffect>;
type PackageFlagsHook = fn(&[PluginInfo]) -> HashMap<String, bool>;
type ReloadHook = fn(&mut dyn Any);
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

#[derive(Clone, Copy)]
struct FallbackMeta {
    page_key: &'static str,
    card_key: &'static str,
    failed_key: &'static str,
    loading_key: &'static str,
    retry_key: &'static str,
    reload_key: &'static str,
    description: &'static str,
}

thread_local! {
    static CORE_OPS: Cell<Option<ExtensionsCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<ExtensionsHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadHook>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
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
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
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

#[inline]
pub fn has_deferred() -> bool {
    DEFERRED_RENDERED.get()
}

#[inline]
pub fn take_deferred() -> bool {
    DEFERRED_RENDERED.replace(false)
}

#[inline]
pub fn has_pending_view() -> bool {
    DEFERRED_RENDERED.get()
        || has_request()
        || matches!(LOAD_STATE.get(), LoadState::Loading | LoadState::Failed { stale: false })
}

pub fn take_requests() -> (bool, bool) {
    let load = LOAD_REQ.replace(false);
    let retry = RETRY_REQ.replace(false);
    (load, retry)
}

pub fn take_driver_reset() -> bool {
    NEEDS_DRIVER_RESET.replace(false)
}

/// Clears pending load state when leaving Extensions or closing Settings before the chunk settles.
/// Preserves terminal `Ready` and stale-build states.
pub fn cancel_pending() {
    DEFERRED_RENDERED.set(false);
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

pub(super) fn extensions_view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    match HOOKS.get() {
        Some(hooks) => (hooks.extensions_view)(s, p),
        None => {
            DEFERRED_RENDERED.set(true);
            subscribe_ready();
            request_load();
            fallback_view::<H>(
                p,
                FallbackMeta {
                    page_key: "settings-extensions-page",
                    card_key: "settings-extensions",
                    failed_key: "settings-extensions-split-failed",
                    loading_key: "settings-extensions-split-loading",
                    retry_key: "settings-extensions-split-retry",
                    reload_key: "settings-extensions-split-reload",
                    description: t!("settings.extensions.description"),
                },
                servers::switcher(s, p),
                LOAD_STATE.get(),
            )
        }
    }
}

pub(crate) fn project_view<H: SettingsHost + 'static>(s: &H, p: &Pal, x: &Project) -> El {
    match HOOKS.get() {
        Some(hooks) => (hooks.project_view)(s, p, x),
        None => {
            DEFERRED_RENDERED.set(true);
            subscribe_ready();
            request_load();
            fallback_view::<H>(
                p,
                FallbackMeta {
                    page_key: "settings-project-extensions-page",
                    card_key: "settings-project-extensions",
                    failed_key: "settings-project-extensions-split-failed",
                    loading_key: "settings-project-extensions-split-loading",
                    retry_key: "settings-project-extensions-split-retry",
                    reload_key: "settings-project-extensions-split-reload",
                    description: t!("project.settings.extensions.description"),
                },
                None,
                LOAD_STATE.get(),
            )
        }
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

fn fallback_view<H: SettingsHost + 'static>(
    p: &Pal,
    meta: FallbackMeta,
    switcher: Option<El>,
    state: LoadState,
) -> El {
    let k = &kit(p);
    let content = match state {
        LoadState::Failed { stale } => {
            let (action_label, action_key) = if stale {
                (t!("rune.plugins.reload"), meta.reload_key)
            } else {
                (t!("common.retry"), meta.retry_key)
            };
            let action = button(action_label, ButtonVariant::Neutral)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if stale {
                        if let Some(reload) = HOST_RELOAD.get() {
                            reload(s);
                        }
                        return;
                    }
                    request_retry();
                    touch_ready();
                })
                .build(k)
                .key(action_key);
            row()
                .key(meta.failed_key)
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    text(t!("common.requestFailed"))
                        .role("alert")
                        .font(BODY)
                        .color(p.muted)
                        .wrap()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(action)
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => row()
            .key(meta.loading_key)
            .role("status")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(Loader::new().size(14.0).build(k))
            .child(text(t!("common.loading")).font(BODY).color(p.muted)),
    };
    let pad = if crate::rows_wrap() { 14.0 } else { 16.0 };
    let card = col()
        .key(meta.card_key)
        .w_full()
        .padding(pad)
        .radius(8.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border))
        .child(content);
    page(
        p,
        meta.page_key,
        header_with(p, t!("settings.tab.extensions"), meta.description, switcher),
        card,
    )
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

    pub(super) fn build<H: SettingsHost + PopupHost + 'static>() -> ExtensionsCoreOps {
        ExtensionsCoreOps {
            as_settings_host: as_settings_host::<H>,
            as_settings_host_mut: as_settings_host_mut::<H>,
            servers_switcher: servers_switcher::<H>,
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
