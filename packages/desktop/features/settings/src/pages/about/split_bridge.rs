//! Safe function-pointer hook table, load-state tracking, and unloaded placeholder for the lazy
//! `settings_about` WebAssembly chunk (`pages::about` view, credits, `legal.svg.body`, web brush
//! SVG fetch/sanitizer, wordmark scramble poll, and third-party notices dialog).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `WRITERS_COUNT`, `FALLBACK_OTHERS`, `Wordmark`, and `NoticesState` stay eager; `poll`,
//! `request_brush_on_open`, `close_notices`, and `notices_dialog` no-op until hooks install.
//! `opencode-desktop` calls [`install_core_ops`] (from [`build_core_ops`]) and [`install_for`]
//! synchronously before Frame 0 on unsplit web builds; split web builds install [`AboutCoreOps`]
//! from `settings` (`settings_about_core_ops`) and call [`install_for`] exclusively from the
//! `settings_about` split loader.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{BODY, button};
use rune::{Cx, El, Tracked, Tx, Waker, col, el, row, text};
use rune_kit::{ButtonVariant, Loader};

use crate::host::SettingsHost;
use crate::pages::{header, page};

/// Load lifecycle mirrored from `opencode-desktop`'s `settings_about` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type ViewHook = fn(&dyn Any, &Pal) -> El;
type PollHook = fn(&mut dyn SettingsHost, f64, &mut Tx) -> bool;
type RequestBrushHook = fn(Option<Waker>);
type CloseNoticesHook = fn(&mut dyn SettingsHost);
type NoticesDialogHook = fn(&dyn Any, &Pal, &dyn Any) -> Vec<El>;
type ReloadHook = fn(&mut dyn Any);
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
        || matches!(LOAD_STATE.get(), LoadState::Loading | LoadState::Failed { stale: false })
}

pub fn take_requests() -> (bool, bool) {
    let load = LOAD_REQ.replace(false);
    let retry = RETRY_REQ.replace(false);
    (load, retry)
}

pub fn take_driver_reset() -> bool { NEEDS_DRIVER_RESET.replace(false) }

/// Clears pending load state when leaving About or closing Settings before the chunk settles.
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

pub(super) fn view<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.view)(s, p);
    }
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
    fallback_view::<H>(p, LOAD_STATE.get())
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

fn fallback_view<H: SettingsHost + 'static>(p: &Pal, state: LoadState) -> El {
    let k = &kit(p);
    let content = match state {
        LoadState::Failed { stale } => {
            let (action_label, action_key) = if stale {
                (t!("rune.plugins.reload"), "settings-about-split-reload")
            } else {
                (t!("common.retry"), "settings-about-split-retry")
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
                .key("settings-about-split-failed")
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
            .key("settings-about-split-loading")
            .role("status")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(Loader::new().size(14.0).build(k))
            .child(text(t!("common.loading")).font(BODY).color(p.muted)),
    };
    let pad = if crate::rows_wrap() { 14.0 } else { 16.0 };
    let card = col()
        .key("settings-about")
        .w_full()
        .padding(pad)
        .radius(8.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border))
        .child(content);
    page(p, "settings-about-page", header(p, t!("settings.tab.about"), ""), card)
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
