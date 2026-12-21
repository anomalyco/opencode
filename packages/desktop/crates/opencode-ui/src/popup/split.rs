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

use rune::{El, Tracked, el};

use super::menu::Menu;
use super::{PopupHost, submenu, view};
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
    host.downcast_ref::<S>().map_or_else(Vec::new, |s| view::view_impl(s, p))
}

fn request_load() {
    if LOAD_STATE.get() == LoadState::Idle && !LOAD_REQ.replace(true) {
        notify_wake();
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

/// Returns `true` when a load or retry request is queued for the host split loader.
pub fn has_request() -> bool {
    LOAD_REQ.get() || RETRY_REQ.get()
}

/// Drains and returns `(load_requested, retry_requested)`.
pub fn take_requests() -> (bool, bool) {
    (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
}

/// Requests an initial chunk load or a fresh retry after failure without mutating tracked cells
/// inside a view pass.
pub fn request_load_or_retry() {
    match LOAD_STATE.get() {
        LoadState::Idle => request_load(),
        LoadState::Failed { stale } => {
            if !RETRY_REQ.replace(true) {
                if !stale {
                    LOAD_REQ.set(true);
                }
                notify_wake();
            }
        }
        LoadState::Loading | LoadState::Ready => {}
    }
}

/// Installs the split popup hooks for host `S` and returns `true` if any view was deferred.
pub fn install_hooks<S: PopupHost + 'static>() -> bool {
    let _installed = HOOKS.get_or_init(|| PopupHooks {
        view: view_hook::<S>,
        surface: view::surface_impl::<S>,
        submenu_step: submenu::step_impl,
    });
    DEFERRED_RENDERED.replace(false)
}

pub(super) fn view<S: PopupHost + 'static>(s: &S, p: &Pal) -> Vec<El> {
    if let Some(h) = HOOKS.get() {
        return (h.view)(s, p);
    }
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load_or_retry();
    Vec::new()
}

pub(super) fn surface(p: &Pal, menu: &Menu, active: Option<usize>) -> El {
    if let Some(h) = HOOKS.get() {
        return (h.surface)(p, menu, active);
    }
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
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
        | submenu::Event::Moved { .. } => request_load(),
    }
    submenu::Effect::None
}
