//! Safe function-pointer hook table and readiness bridge for `#[rune::split("popup_menus")]`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Closed Frame-0 windows
//! (`shown.is_none()`) return in O(1) from `view.rs` without touching this bridge or requesting a
//! chunk load. Drawn menu rendering (`view`, `view_inner`, `standard`, `search`) and submenu aim
//! transitions (`submenu::step_impl`) stay unreachable from the initial Wasm module until the host
//! downloads `popup_menus` and calls [`install_hooks`].

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::OnceLock;

use rune::{El, EscapeBand, PointerPress, PopupAnchor, Tracked, Transition, Tx, el};

use super::menu::Menu;
use super::state::{close, dismiss};
use super::{PRESS_ON_DOWN, PopupHost, focus, submenu};
use crate::palette::Pal;

/// Load phase mirrored from `apps/desktop`'s `popup_menus` split loader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

#[derive(Clone, Copy)]
struct PopupHooks {
    view: fn(&dyn Any, &Pal) -> Vec<El>,
    surface: fn(&Pal, &Menu, Option<usize>) -> El,
    submenu_step: fn(&mut submenu::State, submenu::Event) -> submenu::Effect,
}

static HOOKS: OnceLock<PopupHooks> = OnceLock::new();

thread_local! {
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static UI_REQ: Cell<bool> = const { Cell::new(false) };
    static HOST_PENDING: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn notify_wake() {
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn view_hook<S: PopupHost + 'static>(host: &dyn Any, p: &Pal) -> Vec<El> {
    host.downcast_ref::<S>().map_or_else(Vec::new, |s| super::view::view_impl(s, p))
}

fn request_load(ui: bool) -> bool {
    if LOAD_STATE.get() != LoadState::Idle {
        return false;
    }
    if ui {
        UI_REQ.set(true);
    }
    if !LOAD_REQ.replace(true) {
        notify_wake();
        return true;
    }
    false
}

fn request_load_or_retry() -> bool {
    match LOAD_STATE.get() {
        LoadState::Idle => request_load(false),
        LoadState::Failed { stale } => {
            if !RETRY_REQ.replace(true) {
                if !stale {
                    LOAD_REQ.set(true);
                }
                notify_wake();
                return true;
            }
            false
        }
        LoadState::Loading | LoadState::Ready => false,
    }
}

/// Registers the host callback invoked once when an unloaded popup surface requests loading.
pub fn register_wake(wake: fn()) {
    HOST_WAKE.set(Some(wake));
}

/// Updates the mirrored loader phase and invalidates subscribed popup regions on transitions.
pub fn set_load_state(next: LoadState) {
    if LOAD_STATE.replace(next) != next {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

/// Returns `true` when a load, retry, or UI-surface request is queued for the host split loader.
pub fn has_request() -> bool {
    LOAD_REQ.get() || RETRY_REQ.get() || UI_REQ.get()
}

/// Drains and returns `(load_requested, retry_requested, ui_surface_requested)`.
pub fn take_requests() -> (bool, bool, bool) {
    (LOAD_REQ.replace(false), RETRY_REQ.replace(false), UI_REQ.replace(false))
}

/// Requests an initial chunk load or retry for a queued host fallback/context menu.
pub fn request_host_load_or_retry() {
    HOST_PENDING.set(true);
    let _woke = request_load_or_retry();
}

/// Clears the host-pending marker and drops queued load/retry flags unless `keep_load` or a
/// UI-surface request (`surface` / `submenu_step`) still needs the chunk.
pub fn clear_host_request(keep_load: bool) {
    HOST_PENDING.set(false);
    if !keep_load && !UI_REQ.get() {
        LOAD_REQ.set(false);
        RETRY_REQ.set(false);
    }
}

#[inline]
pub(super) fn is_ready() -> bool {
    HOOKS.get().is_some()
}

/// Installs the split popup hooks for host `S` and returns `true` if any view was deferred.
pub fn install_hooks<S: PopupHost + 'static>() -> bool {
    let _installed = HOOKS.get_or_init(|| PopupHooks {
        view: view_hook::<S>,
        surface: super::view::surface_impl::<S>,
        submenu_step: submenu::step_impl,
    });
    DEFERRED_RENDERED.replace(false)
}

/// Eager transparent full-window dismiss scrim rendered while `popup_menus` downloads so outside
/// clicks cancel the pending menu instead of passing through (wrapped in a raised modal portal
/// when opened above another modal so active-modal hit filtering still reaches the scrim).
fn loading_scrim<S: PopupHost + 'static>(s: &S) -> Vec<El> {
    let Some(shown) = s.popup().shown.as_ref() else {
        return Vec::new();
    };
    let over_modal = s.over_modal();
    let hover_passes =
        !over_modal && matches!(shown.anchor, PopupAnchor::Point(..)) && !shown.menu.pointer_trigger;
    let base = el()
        .key("popup-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(false)
        .a11y_hidden()
        .press_focuses_below();
    let base = if hover_passes { base.hover_passes_below() } else { base };
    let base = if PRESS_ON_DOWN { base.press_on_down() } else { base };
    let scrim = base
        .on_press(|s: &mut S, tx: &mut Tx| {
            tx.instant();
            dismiss(s, tx);
        })
        .on_secondary_press(|s: &mut S, _: PointerPress, tx: &mut Tx| {
            tx.instant();
            dismiss(s, tx);
        });
    if !over_modal {
        return vec![scrim];
    }
    let modal = el()
        .key("popup-modal")
        .role("none")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .transition(Transition::none())
        .escape_band(EscapeBand::POPOVER)
        .child(scrim)
        .raise()
        .modal_tx(false, |s: &mut S, tx: &mut Tx| close(s, None, focus::Reason::Keys, tx));
    vec![
        el().key("popup-modal-portal")
            .role("none")
            .absolute(0.0, 0.0)
            .portal(crate::portal::POPOVERS, modal),
    ]
}

pub(super) fn view<S: PopupHost + 'static>(s: &S, p: &Pal) -> Vec<El> {
    if let Some(h) = HOOKS.get() {
        return (h.view)(s, p);
    }
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    if !request_load_or_retry() && HOST_PENDING.replace(false) {
        notify_wake();
    }
    loading_scrim(s)
}

pub(super) fn surface(p: &Pal, menu: &Menu, active: Option<usize>) -> El {
    if let Some(h) = HOOKS.get() {
        return (h.surface)(p, menu, active);
    }
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    let _woke = request_load(true);
    el()
}

pub(super) fn submenu_step(state: &mut submenu::State, event: submenu::Event) -> submenu::Effect {
    if let Some(h) = HOOKS.get() {
        return (h.submenu_step)(state, event);
    }
    match event {
        submenu::Event::Returned => *state = submenu::State::Steady,
        submenu::Event::Tick { .. } => {}
        submenu::Event::TriggerLeft { .. }
        | submenu::Event::Crossed { .. }
        | submenu::Event::RowLeft { .. }
        | submenu::Event::Moved { .. } => {
            let _woke = request_load(true);
        }
    }
    submenu::Effect::None
}
