//! Safe function-pointer hook table, load-state tracking, and unloaded placeholder for the lazy
//! `settings_shortcuts` WebAssembly chunk (`pages::shortcuts` editor view, command rows, terminal
//! leader card, conflict detection, key-capture dispatch, and binding updates).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `cache::cached_entries` and `run_bound` stay eager so global Settings search and custom command
//! shortcuts execute without fetching the chunk. `opencode-desktop` calls [`install_for`]
//! synchronously before Frame 0 on unsplit web builds and exclusively from its `settings_shortcuts`
//! split loader on split builds.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{BODY, button};
use rune::{El, KeyEvent, Tracked, Tx, col, row, text};
use rune_kit::{ButtonVariant, Loader};

use super::Capture;
use crate::host::SettingsHost;
use crate::pages::{header, page};

/// Load lifecycle mirrored from `opencode-desktop`'s `settings_shortcuts` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type ViewHook = fn(&dyn Any, &Pal) -> El;
type BindHook = fn(&mut dyn SettingsHost, &str, &str);
type ResetOneHook = fn(&mut dyn SettingsHost, &str);
type ResetHook = fn(&mut dyn SettingsHost);
type KeyHook = fn(&mut dyn SettingsHost, &KeyEvent, &mut Tx) -> bool;
type ReloadHook = fn(&mut dyn Any);

#[derive(Clone, Copy)]
struct ShortcutsHooks {
    view: ViewHook,
    bind: BindHook,
    reset_one: ResetOneHook,
    reset: ResetHook,
    key: KeyHook,
}

thread_local! {
    static HOOKS: Cell<Option<ShortcutsHooks>> = const { Cell::new(None) };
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

/// Clears pending load state when leaving Shortcuts or closing Settings before the chunk settles.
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

/// Installs the live `ShortcutsHooks` table (idempotent) for host `H`.
#[inline(never)]
pub fn install_for<H: SettingsHost + 'static>() {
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

/// Internal Shortcuts-UI callback (`0` external callers); reachable only once the
/// `settings_shortcuts` chunk loads, so it no-ops if invoked pre-load (matching `worktrees`).
pub(super) fn bind(s: &mut dyn SettingsHost, id: &str, spec: &str) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.bind)(s, id, spec);
    }
}

/// Internal Shortcuts-UI callback (`0` external callers); reachable only once the
/// `settings_shortcuts` chunk loads, so it no-ops if invoked pre-load (matching `worktrees`).
pub(super) fn reset_one(s: &mut dyn SettingsHost, id: &str) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.reset_one)(s, id);
    }
}

/// Internal Shortcuts-UI callback (`0` external callers); reachable only once the
/// `settings_shortcuts` chunk loads, so it no-ops if invoked pre-load (matching `worktrees`).
pub(super) fn reset(s: &mut dyn SettingsHost) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.reset)(s);
    }
}

/// Forwards active shortcut capture keys once loaded, or resets any unsettled pre-load recording,
/// key-search, or conflict state to [`Capture::Idle`] without fetching the chunk.
pub(super) fn key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.key)(s, ev, tx);
    }
    let pages = s.settings_pages();
    let capturing = pages.shortcuts.capture.is_capturing();
    let conflicting = pages.shortcuts.capture.is_conflicting();
    if !capturing && !conflicting {
        return false;
    }
    let editing = pages.shortcuts.filter.focused || pages.find.query.focused || tx.text_focused();
    tx.instant();
    s.settings_pages_mut().shortcuts.capture = Capture::Idle;
    !editing || capturing
}

fn fallback_view<H: SettingsHost + 'static>(p: &Pal, state: LoadState) -> El {
    let k = &kit(p);
    let content = match state {
        LoadState::Failed { stale } => {
            let (action_label, action_key) = if stale {
                (t!("rune.plugins.reload"), "settings-shortcuts-split-reload")
            } else {
                (t!("common.retry"), "settings-shortcuts-split-retry")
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
                .key("settings-shortcuts-split-failed")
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
            .key("settings-shortcuts-split-loading")
            .role("status")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(Loader::new().size(14.0).build(k))
            .child(text(t!("common.loading")).font(BODY).color(p.muted)),
    };
    let pad = if crate::rows_wrap() { 14.0 } else { 16.0 };
    let card = col()
        .key("settings-shortcuts")
        .w_full()
        .padding(pad)
        .radius(8.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border))
        .child(content);
    page(
        p,
        "settings-shortcuts-page",
        header(p, t!("settings.shortcuts.title"), t!("settings.shortcuts.description")),
        card,
    )
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use rune::El;

    use super::ShortcutsHooks;
    use crate::host::SettingsHost;
    use crate::pages::shortcuts::{bind_impl, key_impl, render, reset_impl, reset_one_impl};

    fn view_hook<H: SettingsHost + 'static>(host: &dyn Any, p: &Pal) -> El {
        let Some(s) = host.downcast_ref::<H>() else {
            return rune::el();
        };
        render::view(s, p)
    }

    pub(super) fn build<H: SettingsHost + 'static>() -> ShortcutsHooks {
        ShortcutsHooks {
            view: view_hook::<H>,
            bind: bind_impl,
            reset_one: reset_one_impl,
            reset: reset_impl,
            key: key_impl,
        }
    }
}
