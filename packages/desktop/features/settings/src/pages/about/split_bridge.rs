//! Safe function-pointer hook table and [`AboutCoreOps`] vtable for `pages::about` on WebAssembly
//! (view, credits, `legal.svg.body`, web brush SVG fetch/sanitizer, wordmark scramble poll, and
//! third-party notices dialog).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` installs [`AboutCoreOps`] and calls [`install_for`] together before Frame 0
//! on unsplit web builds, and inside the `settings` split loader (`load_settings_module`) on split
//! builds; entry points no-op until installed.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;

use opencode_ui::palette::Pal;
use rune::{Cx, El, Tx, Waker, el};

use crate::host::SettingsHost;

type ViewHook = fn(&dyn Any, &Pal) -> El;
type PollHook = fn(&mut dyn SettingsHost, f64, &mut Tx) -> bool;
type RequestBrushHook = fn(Option<Waker>);
type CloseNoticesHook = fn(&mut dyn SettingsHost);
type NoticesDialogHook = fn(&dyn Any, &Pal, &dyn Any) -> Vec<El>;
type ClosePressFn = fn(&mut dyn SettingsHost, &mut Tx);

/// `Copy` vtable of `settings`-resident helpers and host coercions installed once `settings`
/// loads, so `settings_about` keeps no direct call edges into shared Settings helpers or
/// `<H as SettingsHost>` vtables.
#[derive(Clone, Copy)]
pub struct AboutCoreOps {
    as_settings_host: fn(&dyn Any) -> Option<&dyn SettingsHost>,
    as_settings_host_mut: fn(&mut dyn Any) -> Option<&mut dyn SettingsHost>,
    build_version: fn() -> &'static str,
    open_external: fn(&mut dyn SettingsHost, &str, &mut Tx),
    dialog_close_button: fn(&Pal, &'static str, ClosePressFn) -> El,
    pal_key: fn(&Pal) -> (usize, u64, bool, bool, bool, u16),
}

#[derive(Clone, Copy)]
struct AboutHooks {
    view: ViewHook,
    poll: PollHook,
    request_brush_on_open: RequestBrushHook,
    close_notices: CloseNoticesHook,
    notices_dialog: NoticesDialogHook,
}

thread_local! {
    static CORE_OPS: Cell<Option<AboutCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<AboutHooks>> = const { Cell::new(None) };
}

/// Builds the `settings`-owned [`AboutCoreOps`] table for host `H`.
#[inline(never)]
pub fn build_core_ops<H: SettingsHost + 'static>() -> AboutCoreOps {
    core_ops::build::<H>()
}

/// Registers the `settings`-owned [`AboutCoreOps`] table (idempotent; first install wins).
#[inline]
pub fn install_core_ops(ops: AboutCoreOps) {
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
pub(super) fn as_settings_host(host: &dyn Any) -> Option<&dyn SettingsHost> {
    match CORE_OPS.get() { Some(core) => (core.as_settings_host)(host), None => None }
}

#[inline]
pub(super) fn with_settings_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn SettingsHost)) {
    if let Some(core) = CORE_OPS.get()
        && let Some(h) = (core.as_settings_host_mut)(host)
    {
        f(h);
    }
}

#[inline]
pub(super) fn build_version() -> &'static str {
    match CORE_OPS.get() { Some(core) => (core.build_version)(), None => "" }
}

#[inline]
pub(super) fn open_external(host: &mut dyn SettingsHost, url: &str, tx: &mut Tx) {
    if let Some(core) = CORE_OPS.get() { (core.open_external)(host, url, tx); }
}

#[inline]
pub(super) fn dialog_close_button(p: &Pal, key: &'static str, press: ClosePressFn) -> El {
    match CORE_OPS.get() { Some(core) => (core.dialog_close_button)(p, key, press), None => el() }
}

#[inline]
pub(super) fn pal_key(p: &Pal) -> (usize, u64, bool, bool, bool, u16) {
    match CORE_OPS.get() { Some(core) => (core.pal_key)(p), None => (0, 0, false, false, false, 0) }
}

/// Installs the live `AboutHooks` table (idempotent) for host `H`.
///
/// Bounds `H: 'static` only so `settings_about` emits no host-trait vtable relocation.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
}

pub(super) fn view<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.view)(s, p);
    }
    el()
}

pub(super) fn poll(s: &mut dyn SettingsHost, now: f64, tx: &mut Tx) -> bool {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.poll)(s, now, tx);
    }
    false
}

/// Triggers the web brush SVG fetch once the `settings_about` hooks are installed (no-op pre-load).
pub fn request_brush_on_open(waker: Option<Waker>) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.request_brush_on_open)(waker);
    }
}

pub(super) fn close_notices(host: &mut dyn SettingsHost) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.close_notices)(host);
    }
}

pub(super) fn notices_dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.notices_dialog)(s, p, cx);
    }
    Vec::new()
}

/// `settings`-owned core bindings reachable exclusively through [`build_core_ops`].
mod core_ops {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use rune::{El, Tx};

    use super::{AboutCoreOps, ClosePressFn};
    use crate::host::SettingsHost;
    use crate::pages;

    fn as_settings_host<H: SettingsHost + 'static>(host: &dyn Any) -> Option<&dyn SettingsHost> {
        match host.downcast_ref::<H>() { Some(s) => Some(s), None => None }
    }

    fn as_settings_host_mut<H: SettingsHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn SettingsHost> {
        match host.downcast_mut::<H>() { Some(s) => Some(s), None => None }
    }

    fn dialog_close_button<H: SettingsHost + 'static>(p: &Pal, key: &'static str, press: ClosePressFn) -> El {
        crate::dialog_close_button::<H>(p, key, move |s: &mut H, tx: &mut Tx| press(s, tx))
    }

    pub(super) fn build<H: SettingsHost + 'static>() -> AboutCoreOps {
        AboutCoreOps {
            as_settings_host: as_settings_host::<H>,
            as_settings_host_mut: as_settings_host_mut::<H>,
            build_version: crate::build_version,
            open_external: crate::open_external,
            dialog_close_button: dialog_close_button::<H>,
            pal_key: pages::pal_key,
        }
    }
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use rune::{Cx, El};

    use super::AboutHooks;
    use crate::pages::about::{notices, poll_impl, request_brush_on_open_impl, view_any};

    fn notices_dialog_hook<H: 'static>(host: &dyn Any, p: &Pal, cx: &dyn Any) -> Vec<El> {
        let Some(cx) = cx.downcast_ref::<Cx<H>>() else {
            return Vec::new();
        };
        notices::dialog_any::<H>(host, p, cx)
    }

    pub(super) fn build<H: 'static>() -> AboutHooks {
        AboutHooks {
            view: view_any::<H>,
            poll: poll_impl,
            request_brush_on_open: request_brush_on_open_impl,
            close_notices: notices::close,
            notices_dialog: notices_dialog_hook::<H>,
        }
    }
}
