//! Safe function-pointer hook table and readiness bridge for the `#[rune::split("status_toasts")]`
//! WebAssembly chunk (toast stack rendering, pulse easing, timer polling, and keyboard handlers).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Toast admission
//! (`show`, `uploads_shown`, `say`, `succeed`, `fail`, `fail_details`, `waiting`) and dismissal
//! stay eager so toasts queued while `status_toasts` downloads are never dropped. When the stack
//! is empty and unloaded, rendering, polling, and keyboard hooks return in O(1) without requesting
//! a chunk load or retaining static edges into `view::view_ops`, `Pulse::step`, `pulse_phases`,
//! `pulse_easing`, or timer/key handlers.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::OnceLock;

use rune::{El, KeyEvent, Tracked, Tx};

use super::ToastHost;
use super::state::Pulse;
use crate::palette::Pal;

/// Load lifecycle mirrored from `opencode-desktop`'s `status_toasts` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed {
        stale: bool,
    },
}

#[derive(Clone, Copy)]
struct ToastHooks {
    view: fn(&dyn Any, &Pal) -> Option<El>,
    poll: fn(&mut dyn Any, f64, &mut Tx) -> bool,
    hotkey: fn(&mut dyn Any, &KeyEvent, &mut Tx),
    key: fn(&mut dyn Any, &KeyEvent, &mut Tx) -> bool,
    pulse_start: fn(&mut Pulse, u64, f64),
}

static HOOKS: OnceLock<ToastHooks> = OnceLock::new();

thread_local! {
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
}

fn view_hook<S: ToastHost>(host: &dyn Any, p: &Pal) -> Option<El> {
    host.downcast_ref::<S>().and_then(|s| super::view::view_ready(s, p))
}

fn poll_hook<S: ToastHost>(host: &mut dyn Any, now: f64, tx: &mut Tx) -> bool {
    host.downcast_mut::<S>().is_some_and(|s| super::state::poll_ready(s, now, tx))
}

fn hotkey_hook<S: ToastHost>(host: &mut dyn Any, ev: &KeyEvent, tx: &mut Tx) {
    if let Some(s) = host.downcast_mut::<S>() {
        super::state::hotkey_ready(s, ev, tx);
    }
}

fn key_hook<S: ToastHost>(host: &mut dyn Any, ev: &KeyEvent, tx: &mut Tx) -> bool {
    host.downcast_mut::<S>().is_some_and(|s| super::state::key_ready(s, ev, tx))
}

/// Returns `true` once the split `status_toasts` hook table has been installed.
#[inline]
pub fn is_ready() -> bool {
    HOOKS.get().is_some()
}

/// Registers the host callback invoked when an unloaded toast requests a chunk load.
pub fn register_wake(wake: fn()) {
    HOST_WAKE.set(Some(wake));
}

/// Updates the mirrored split load state, bumping readiness tokens on change.
pub fn set_load_state(next: LoadState) {
    if LOAD_STATE.replace(next) != next {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

/// Returns `true` if a load or retry request is pending delivery to the host driver.
#[inline]
pub fn has_request() -> bool {
    LOAD_REQ.get() || RETRY_REQ.get()
}

/// Takes and clears any pending `(load_requested, retry_requested)` flags.
#[inline]
pub fn take_requests() -> (bool, bool) {
    (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
}

/// Takes and clears whether a non-empty toast render was deferred while unloaded.
#[inline]
pub fn take_deferred_rendered() -> bool {
    DEFERRED_RENDERED.replace(false)
}

/// Installs the `status_toasts` hook table for host `S` and anchors queued toast timers at `now`.
pub fn install<S: ToastHost>(s: &mut S, now: f64) {
    let _hooks = HOOKS.get_or_init(|| ToastHooks {
        view: view_hook::<S>,
        poll: poll_hook::<S>,
        hotkey: hotkey_hook::<S>,
        key: key_hook::<S>,
        pulse_start: super::state::pulse_start_ready,
    });
    set_load_state(LoadState::Ready);
    super::state::resume_deferred(s, now);
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

pub(super) fn request_load() {
    if HOOKS.get().is_some() {
        return;
    }
    if LOAD_STATE.get() == LoadState::Idle
        && !LOAD_REQ.replace(true)
        && let Some(wake) = HOST_WAKE.get()
    {
        wake();
    }
}

pub(super) fn request_load_or_retry() {
    if HOOKS.get().is_some() {
        return;
    }
    match LOAD_STATE.get() {
        LoadState::Idle => request_load(),
        LoadState::Failed { stale: false } => {
            RETRY_REQ.set(true);
            LOAD_REQ.set(true);
            set_load_state(LoadState::Loading);
            if let Some(wake) = HOST_WAKE.get() {
                wake();
            }
        }
        LoadState::Loading | LoadState::Ready | LoadState::Failed { stale: true } => {}
    }
}

pub(super) fn view<S: ToastHost>(s: &S, p: &Pal) -> Option<El> {
    if let Some(h) = HOOKS.get() {
        return (h.view)(s, p);
    }
    if s.toast().stack.entries().is_empty() {
        return None;
    }
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
    None
}

pub(super) fn poll<S: ToastHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.poll)(s, now, tx);
    }
    if s.toast().stack.entries().is_empty() {
        super::state::cancel_wake_host(s, tx);
        return false;
    }
    request_load();
    false
}

pub(super) fn hotkey<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) {
    if let Some(h) = HOOKS.get() {
        (h.hotkey)(s, ev, tx);
        return;
    }
    if !s.toast().stack.entries().is_empty() {
        request_load();
    }
}

pub(super) fn key<S: ToastHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.key)(s, ev, tx);
    }
    if !s.toast().stack.entries().is_empty() {
        request_load();
    }
    false
}

pub(super) fn pulse_start(pulse: &mut Pulse, id: u64, now: f64) {
    if let Some(h) = HOOKS.get() {
        (h.pulse_start)(pulse, id, now);
        return;
    }
    // Defer phase computation until `status_toasts` loads; `poll` transitions it once ready.
    *pulse = Pulse::Pending { id, at: now };
    request_load();
}
