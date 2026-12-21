//! Safe function-pointer hook table, load-state tracking, and unloaded fallback modal for the
//! lazy `automations_edit` WebAssembly chunk (`dialog`, `schedule`, `schedule_view`, and the edit
//! form and save state machine).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-automations` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_for`] synchronously before Frame 0 on unsplit web builds and
//! exclusively from its `automations_edit` split loader on split builds.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::dialog::TITLE;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{
    BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal,
};
use rune::{Cx, El, Tracked, Tx, col, row, spacer, text};
use rune_kit::{ButtonVariant, Loader};

use super::Event;
use crate::AutomationsHost;
use crate::source::{self, Entry};

/// Load lifecycle mirrored from `opencode-desktop`'s `automations_edit` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

struct PendingOpen {
    server: ServerKey,
    id: String,
    fixture_mode: bool,
}

type ViewHook = fn(&dyn Any, &Pal, &dyn Any) -> Vec<El>;
type OpenHook = fn(&mut dyn AutomationsHost, &Entry);
type DispatchHook = fn(&mut dyn AutomationsHost, Event, &mut Tx);
type CloseHook = fn(&mut dyn AutomationsHost, &mut Tx) -> bool;
type ReloadHook = fn(&mut dyn Any);
type CancelHook = fn(&mut dyn Any, &mut Tx);

#[derive(Clone, Copy)]
struct EditHooks {
    view: ViewHook,
    open: OpenHook,
    dispatch: DispatchHook,
    close: CloseHook,
}

thread_local! {
    static HOOKS: Cell<Option<EditHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadHook>> = const { Cell::new(None) };
    static HOST_CANCEL: Cell<Option<CancelHook>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<Option<PendingOpen>> = const { RefCell::new(None) };
}

#[inline]
fn touch_ready() {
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

/// Registers host callbacks used to schedule chunk loads, reload after a stale build, or cancel
/// and reset the split driver when the unloaded fallback modal is dismissed.
pub fn register_host(wake: fn(), reload: ReloadHook, cancel: CancelHook) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
    HOST_CANCEL.set(Some(cancel));
}

/// Updates the mirrored loader phase and invalidates subscribed overlay views on change.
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
pub fn is_pending_open() -> bool {
    PENDING.with(|cell| cell.borrow().is_some())
}

#[inline]
pub fn has_request() -> bool {
    LOAD_REQ.get() || RETRY_REQ.get()
}

pub fn take_requests() -> (bool, bool) {
    (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
}

pub fn take_driver_reset() -> bool {
    NEEDS_DRIVER_RESET.replace(false)
}

/// Drops any buffered edit target without altering loader state.
pub fn clear_pending() -> bool {
    let had = PENDING.with(|cell| cell.borrow_mut().take().is_some());
    if had {
        touch_ready();
    }
    had
}

/// Cancels any pending edit open and resets non-terminal loader state so the next open starts with
/// a fresh `SplitSlot` deadline. Returns `true` when a pending modal was cleared.
pub fn cancel_pending() -> bool {
    let had = clear_pending();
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
    had
}

/// Cancels a pending edit open if its target server satisfies `matches_server`.
pub fn cancel_matching_server(matches_server: impl FnOnce(&ServerKey) -> bool) -> bool {
    let matched = PENDING.with(|cell| {
        cell.borrow()
            .as_ref()
            .is_some_and(|pending| matches_server(&pending.server))
    });
    if matched {
        return cancel_pending();
    }
    false
}

/// Clears pending edit state when the host closes before the chunk settles.
pub fn reset_on_close() {
    cancel_pending();
}

/// Installs the live `EditHooks` table (idempotent) for host `H`.
#[inline(never)]
pub fn install_for<H: AutomationsHost + 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    NEEDS_DRIVER_RESET.set(false);
    set_state(LoadState::Ready);
}

/// Opens the buffered edit target if it still exists on its originating server and fixture mode;
/// otherwise discards it.
pub fn replay_pending(s: &mut dyn AutomationsHost) -> bool {
    let Some(pending) = PENDING.with(|cell| cell.borrow_mut().take()) else {
        return false;
    };
    touch_ready();
    let Some(hooks) = HOOKS.get() else {
        return false;
    };
    if s.automations_untracked().fixture_mode != pending.fixture_mode {
        return false;
    }
    let entry = source::entries(s)
        .iter()
        .find(|entry| entry.row.id == pending.id && s.same_peer_key(&entry.server, &pending.server))
        .map(Rc::clone);
    let Some(entry) = entry else {
        return false;
    };
    (hooks.open)(s, &entry);
    true
}

pub(super) fn open(s: &mut dyn AutomationsHost, entry: &Entry) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.open)(s, entry);
        return;
    }
    let pending = PendingOpen {
        server: entry.server.clone(),
        id: entry.row.id.clone(),
        fixture_mode: s.automations_untracked().fixture_mode,
    };
    PENDING.with(|cell| *cell.borrow_mut() = Some(pending));
    match LOAD_STATE.get() {
        LoadState::Idle => {
            if !LOAD_REQ.replace(true) {
                wake_host();
            }
        }
        LoadState::Failed { stale: false } => request_retry(),
        LoadState::Loading | LoadState::Failed { stale: true } | LoadState::Ready => {}
    }
    touch_ready();
    s.touch_automations();
}

pub(super) fn close(s: &mut dyn AutomationsHost, tx: &mut Tx) -> bool {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.close)(s, tx);
    }
    let had = cancel_pending();
    if had {
        s.touch_automations();
        tx.animated();
        if NEEDS_DRIVER_RESET.get() {
            wake_host();
        }
    }
    had
}

pub(super) fn dispatch(s: &mut dyn AutomationsHost, event: Event, tx: &mut Tx) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.dispatch)(s, event, tx);
        return;
    }
    if matches!(event, Event::Close | Event::Dismiss) {
        close(s, tx);
    }
}

pub(super) fn view<H: AutomationsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.view)(s, p, cx);
    }
    subscribe_ready();
    if !is_pending_open() || !s.is_automations_open() {
        return Vec::new();
    }
    fallback_modal(s, p, cx, LOAD_STATE.get())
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

fn dismiss_from_view<H: AutomationsHost + 'static>(s: &mut H, tx: &mut Tx) {
    if HOOKS.get().is_none()
        && let Some(cancel) = HOST_CANCEL.get()
    {
        cancel(s, tx);
        return;
    }
    close(s, tx);
}

fn fallback_modal<H: AutomationsHost + 'static>(
    s: &H,
    p: &Pal,
    cx: &Cx<H>,
    state: LoadState,
) -> Vec<El> {
    let title = t!("rune.automations.edit.title");
    let k = &kit(p);
    let (body, footer) = match state {
        LoadState::Failed { stale } => {
            let body = col()
                .key("auto-edit-split-failed")
                .w_full()
                .padding(16.0)
                .gap(4.0)
                .child(text(title).font(TITLE).color(p.text))
                .child(
                    text(t!("common.requestFailed"))
                        .role("alert")
                        .font(BODY)
                        .color(p.muted)
                        .wrap()
                        .w_full(),
                );
            let close_btn = button(t!("common.close"), ButtonVariant::Ghost)
                .on_press(dismiss_from_view::<H>)
                .build(k)
                .key("auto-edit-cancel");
            let (action_label, action_key) = if stale {
                (t!("rune.plugins.reload"), "auto-edit-split-reload")
            } else {
                (t!("common.retry"), "auto-edit-split-retry")
            };
            let primary = button(action_label, ButtonVariant::Contrast)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if stale {
                        if let Some(reload) = HOST_RELOAD.get() {
                            reload(s);
                        }
                        return;
                    }
                    request_retry();
                    s.touch_automations();
                })
                .build(k)
                .key(action_key)
                .autofocus();
            let footer = row()
                .key("auto-edit-footer")
                .w_full()
                .padding(16.0)
                .gap(8.0)
                .child(spacer())
                .child(close_btn)
                .child(primary);
            (body, footer)
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => {
            let body = col()
                .key("auto-edit-split-loading")
                .w_full()
                .padding(16.0)
                .gap(10.0)
                .child(text(title).font(TITLE).color(p.text))
                .child(
                    row()
                        .role("status")
                        .gap(8.0)
                        .center_y()
                        .child(Loader::new().size(14.0).build(k))
                        .child(text(t!("common.loading")).font(BODY).color(p.muted)),
                );
            let cancel = button(t!("common.cancel"), ButtonVariant::Ghost)
                .on_press(dismiss_from_view::<H>)
                .build(k)
                .key("auto-edit-cancel")
                .autofocus();
            let footer = row()
                .key("auto-edit-footer")
                .w_full()
                .padding(16.0)
                .gap(8.0)
                .child(spacer())
                .child(cancel);
            (body, footer)
        }
    };
    let card = dialog_card(p, DialogKind::Form)
        .key("auto-edit-card")
        .role("dialog")
        .label_static(title)
        .modal_tx(true, dismiss_from_view::<H>)
        .child(body)
        .child(footer);
    sized_modal(
        "auto-edit-dialog",
        p,
        DialogSize::Normal,
        Fit::Content,
        dialog_window(cx, s.zoom()),
        card,
    )
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use rune::{Cx, El};

    use super::EditHooks;
    use crate::AutomationsHost;
    use crate::edit::{close_impl, dialog, dispatch_impl, open_impl};

    fn view_hook<H: AutomationsHost + 'static>(host: &dyn Any, p: &Pal, cx: &dyn Any) -> Vec<El> {
        let (Some(s), Some(cx)) = (host.downcast_ref::<H>(), cx.downcast_ref::<Cx<H>>()) else {
            return Vec::new();
        };
        dialog::view(s, p, cx)
    }

    pub(super) fn build<H: AutomationsHost + 'static>() -> EditHooks {
        EditHooks {
            view: view_hook::<H>,
            open: open_impl,
            dispatch: dispatch_impl,
            close: close_impl,
        }
    }
}
