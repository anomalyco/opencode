//! Safe function-pointer hook table, load-state tracking, and unloaded placeholder for the lazy
//! `settings_worktrees` WebAssembly chunk (`pages::worktrees` view, toolbar, project filter,
//! delete confirmation dialog, delete state machine runtime, and server inspection).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_for`] synchronously before Frame 0 on unsplit web builds and
//! exclusively from its `settings_worktrees` split loader on split builds.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::async_task::BoxFuture;
use opencode_kit::client::Server;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::PopupHost;
use opencode_ui::widgets::{BODY, button};
use rune::{Cx, El, Tracked, Tx, col, row, text};
use rune_kit::{ButtonVariant, Loader};

use super::delete::{Event, Inspection};
use crate::host::SettingsHost;
use crate::pages::{header_with, page, servers};

/// Load lifecycle mirrored from `opencode-desktop`'s `settings_worktrees` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type ViewForHook = fn(&dyn Any, &Pal, Option<&str>) -> El;
type DialogHook = fn(&dyn Any, &Pal, &dyn Any) -> Vec<El>;
type RelativeTimeHook = fn(i64, i64) -> String;
type InspectHook =
    for<'a> fn(&'a Server, &'a str, &'a str, Option<&'a str>, bool) -> BoxFuture<'a, Option<Inspection>>;
type DispatchHook = fn(&mut dyn SettingsHost, Event);
type PollHook = fn(&mut dyn SettingsHost, &mut Tx) -> bool;
type ReloadHook = fn(&mut dyn Any);

#[derive(Clone, Copy)]
struct WorktreesHooks {
    view_for: ViewForHook,
    dialog: DialogHook,
    relative_time: RelativeTimeHook,
    inspect_on_server: InspectHook,
    dispatch: DispatchHook,
    poll: PollHook,
}

thread_local! {
    static HOOKS: Cell<Option<WorktreesHooks>> = const { Cell::new(None) };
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

/// Clears pending load state when leaving Worktrees or closing Settings before the chunk settles.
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

/// Installs the live `WorktreesHooks` table (idempotent) for host `H`.
#[inline(never)]
pub fn install_for<H: SettingsHost + PopupHost + 'static>() {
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

pub(super) fn view_for<H: SettingsHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    only: Option<&str>,
) -> El {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.view_for)(s, p, only);
    }
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
    fallback_view(s, p, only, LOAD_STATE.get())
}

pub(super) fn dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.dialog)(s, p, cx);
    }
    Vec::new()
}

pub(super) fn relative_time(now: i64, then: i64) -> String {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.relative_time)(now, then);
    }
    String::new()
}

pub(super) async fn inspect_on_server(
    srv: &Server,
    directory: &str,
    project_worktree: &str,
    active: Option<&str>,
    linked: bool,
) -> Option<Inspection> {
    let fut = HOOKS
        .get()
        .map(|hooks| (hooks.inspect_on_server)(srv, directory, project_worktree, active, linked));
    match fut {
        Some(fut) => fut.await,
        None => None,
    }
}

pub(super) fn dispatch(s: &mut dyn SettingsHost, event: Event) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.dispatch)(s, event);
    }
}

pub(super) fn poll(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.poll)(s, tx);
    }
    false
}

fn fallback_view<H: SettingsHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    only: Option<&str>,
    state: LoadState,
) -> El {
    let k = &kit(p);
    let content = match state {
        LoadState::Failed { stale } => {
            let (action_label, action_key) = if stale {
                (t!("rune.plugins.reload"), "settings-workspaces-split-reload")
            } else {
                (t!("common.retry"), "settings-workspaces-split-retry")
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
                .key("settings-workspaces-split-failed")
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
            .key("settings-workspaces-split-loading")
            .role("status")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(Loader::new().size(14.0).build(k))
            .child(text(t!("common.loading")).font(BODY).color(p.muted)),
    };
    let pad = if crate::rows_wrap() { 14.0 } else { 16.0 };
    let card = col()
        .key("settings-workspaces-inventory")
        .w_full()
        .padding(pad)
        .radius(8.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border))
        .child(content);
    let body = if s.narrow_sm() || !s.narrow() {
        card
    } else {
        col().w_full().px(12.0).child(card)
    };
    let switcher = if only.is_none() { servers::switcher(s, p) } else { None };
    page(
        p,
        "settings-workspaces-page",
        header_with(p, t!("settings.tab.workspaces"), t!("settings.workspaces.description"), switcher),
        body,
    )
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use std::any::Any;

    use opencode_kit::async_task::BoxFuture;
    use opencode_kit::client::Server;
    use opencode_ui::palette::Pal;
    use opencode_ui::popup::PopupHost;
    use rune::{Cx, El};

    use super::WorktreesHooks;
    use crate::host::SettingsHost;
    use crate::pages::worktrees::delete::Inspection;
    use crate::pages::worktrees::{dialog, inspect, runtime, view_for_impl};

    fn view_for_hook<H: SettingsHost + PopupHost + 'static>(
        host: &dyn Any,
        p: &Pal,
        only: Option<&str>,
    ) -> El {
        let Some(s) = host.downcast_ref::<H>() else {
            return rune::el();
        };
        view_for_impl(s, p, only)
    }

    fn dialog_hook<H: SettingsHost + 'static>(host: &dyn Any, p: &Pal, cx: &dyn Any) -> Vec<El> {
        let (Some(s), Some(cx)) = (host.downcast_ref::<H>(), cx.downcast_ref::<Cx<H>>()) else {
            return Vec::new();
        };
        dialog::dialog(s, p, cx)
    }

    fn inspect_hook<'a>(
        srv: &'a Server,
        directory: &'a str,
        project_worktree: &'a str,
        active: Option<&'a str>,
        linked: bool,
    ) -> BoxFuture<'a, Option<Inspection>> {
        Box::pin(inspect::inspect_on_server(srv, directory, project_worktree, active, linked))
    }

    pub(super) fn build<H: SettingsHost + PopupHost + 'static>() -> WorktreesHooks {
        WorktreesHooks {
            view_for: view_for_hook::<H>,
            dialog: dialog_hook::<H>,
            relative_time: inspect::relative_time,
            inspect_on_server: inspect_hook,
            dispatch: runtime::dispatch,
            poll: runtime::poll,
        }
    }
}
