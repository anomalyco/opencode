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
use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::OnceLock;

use rune::{El, KeyEvent, Tracked, Tx, col, row, text};

use super::state::{Pulse, cancel_wake_host, dismiss_id};
use super::{Entry, STACK, Shown, ToastAction, ToastHost};
use crate::focus::FocusExt as _;
use crate::palette::Pal;
use crate::virtual_key::{format_index_key, with_u64_key};
use crate::widgets::{BODY, BODY_MED};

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum InternalState {
    Idle,
    Loading,
    /// Retrying after a prior failure; keeps the fallback toast visible during backoff.
    Retrying {
        stale: bool,
    },
    Failed {
        stale: bool,
    },
    Ready,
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
    static LOAD_STATE: Cell<InternalState> = const { Cell::new(InternalState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn()>> = const { Cell::new(None) };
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

/// Registers the host callback invoked by the stale-build fallback toast's Reload button.
pub fn register_reload(reload: fn()) {
    HOST_RELOAD.set(Some(reload));
}

/// Updates the mirrored split load state, bumping readiness tokens on change.
pub fn set_load_state(next: LoadState) {
    let prev = LOAD_STATE.get();
    let updated = match next {
        LoadState::Idle => InternalState::Idle,
        LoadState::Loading => match prev {
            InternalState::Failed { stale } | InternalState::Retrying { stale } => {
                InternalState::Retrying { stale }
            }
            InternalState::Idle | InternalState::Loading | InternalState::Ready => {
                InternalState::Loading
            }
        },
        LoadState::Failed { stale } => InternalState::Failed { stale },
        LoadState::Ready => InternalState::Ready,
    };
    if updated != prev {
        LOAD_STATE.set(updated);
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

#[inline]
fn failed_stale() -> Option<bool> {
    match LOAD_STATE.get() {
        // Keep the fallback visible across transient retries after a prior failure so queued
        // offline error toasts do not vanish during backoff.
        InternalState::Failed { stale } | InternalState::Retrying { stale } => Some(stale),
        InternalState::Idle | InternalState::Loading | InternalState::Ready => None,
    }
}

#[inline]
fn has_unrenderable_custom<S: ToastHost>(s: &S, entry: &Entry<S::CustomAction>) -> bool {
    matches!(&entry.action, Some(ToastAction::Custom(c)) if s.custom_action_meta(c).label.is_empty())
}

#[inline(never)]
fn fallback_button(p: &Pal, key: &str, label: Cow<'_, str>, primary: bool) -> El {
    let text_el = text(&*label).font(BODY_MED).color(p.text).truncate();
    let base = row()
        .key(key)
        .role("button")
        .label(label.into_owned())
        .h(24.0)
        .px(9.0)
        .min_w(0.0)
        .max_w_full()
        .radius(4.0)
        .center();
    let styled = if primary {
        base.fill(p.layer2).border(0.5, p.border)
    } else {
        base.border(0.5, p.border_muted)
    };
    styled
        .hover(p.hover)
        .press(p.pressed)
        .focusable(true)
        .focus_inset(p)
        .preserve_focus_on_press(true)
        .child(text_el)
}

fn fallback_actions<S: ToastHost>(
    s: &S,
    p: &Pal,
    id: u64,
    entry: &Entry<S::CustomAction>,
    reload: Option<fn()>,
) -> Vec<El> {
    let mut buttons = Vec::new();
    if let Some(ToastAction::Custom(custom)) = &entry.action {
        let meta = s.custom_action_meta(custom);
        let payload = custom.clone();
        buttons.push(fallback_button(p, meta.key, Cow::Owned(meta.label), true).on_press(
            move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                s.on_custom_action(id, payload.clone(), tx);
                if s.toast().stack.entries().is_empty() {
                    cancel_wake_host(s, tx);
                }
            },
        ));
    } else if entry.action.is_none() {
        for (i, button) in entry.buttons.iter().enumerate() {
            let mut key_buf = [0u8; 32];
            let key = button.key.map_or_else(
                || format_index_key(b"toast-action-", i, &mut key_buf),
                Cow::Borrowed,
            );
            let payload = button.action.clone();
            buttons.push(
                fallback_button(p, &key, Cow::Borrowed(button.label.as_str()), !button.secondary).on_press(
                    move |s: &mut S, tx: &mut Tx| {
                        tx.instant();
                        s.on_custom_action(id, payload.clone(), tx);
                        if s.toast().stack.entries().is_empty() {
                            cancel_wake_host(s, tx);
                        }
                    },
                ),
            );
        }
    }
    if buttons.is_empty() && let Some(trigger) = reload {
        buttons.push(
            fallback_button(
                p,
                "toast-fallback-reload",
                Cow::Borrowed(opencode_i18n::t!("rune.plugins.reload")),
                true,
            )
            .on_press(move |_: &mut S, tx: &mut Tx| {
                tx.instant();
                trigger();
            }),
        );
    }
    buttons.push(
        fallback_button(
            p,
            "toast-fallback-dismiss",
            Cow::Borrowed(opencode_i18n::t!("ui.common.dismiss")),
            false,
        )
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            dismiss_id(s, id);
            s.on_dismissed(id, tx);
            if s.toast().stack.entries().is_empty() {
                cancel_wake_host(s, tx);
            }
        }),
    );
    buttons
}

fn fallback_card<S: ToastHost>(
    s: &S,
    p: &Pal,
    id: u64,
    entry: &Entry<S::CustomAction>,
    reload: Option<fn()>,
) -> El {
    let actions = fallback_actions(s, p, id, entry, reload);
    let body = entry
        .description
        .as_deref()
        .filter(|d| !d.is_empty())
        .or_else(|| entry.next.as_deref().filter(|n| !n.is_empty()));
    with_u64_key("toast-fallback-", id, |k| col().key(k))
        .role("group")
        .label(entry.title.as_str())
        .w_full()
        .padding(12.0)
        .gap(6.0)
        .radius(8.0)
        .fill(p.layer1)
        .border(0.5, p.border_muted)
        .on_background_press(|_: &mut S| {})
        .child(text(entry.title.as_str()).font(BODY_MED).color(p.text).wrap_anywhere().w_full())
        .children(body.map(|line| {
            text(line).font(BODY).color(p.muted).wrap_anywhere().w_full()
        }))
        .child(row().w_full().gap(8.0).pt(2.0).flex_wrap().children(actions))
}

fn fallback_view<S: ToastHost>(s: &S, p: &Pal, stale: bool) -> Option<El> {
    let reload = if stale { HOST_RELOAD.get() } else { None };
    let mut cards: Vec<El> = s
        .toast()
        .stack
        .entries()
        .iter()
        .rev()
        .filter_map(|e| match &e.options {
            Shown::Status(entry) if !has_unrenderable_custom(s, entry) => {
                Some(fallback_card(s, p, e.id, entry, reload))
            }
            Shown::Status(_) | Shown::Uploads => None,
        })
        .take(3)
        .collect();
    if cards.is_empty() {
        return None;
    }
    cards.reverse();
    let width = s.viewport_width();
    let narrow = width > 0.0 && width <= 600.0;
    let w = if narrow { (width - 32.0).max(0.0) } else { 320.0 };
    let bottom = if narrow { 16.0 } else { 32.0 };
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let stack = col().key(STACK).role("region").label_static("Notifications").w(w).gap(8.0).children(cards);
    let pinned = if narrow {
        stack.pin(Some(16.0), None, None, Some(bottom))
    } else if rtl {
        stack.pin(Some(32.0), None, None, Some(bottom))
    } else {
        stack.pin(None, None, Some(32.0), Some(bottom))
    };
    Some(pinned.unmirrored().raise())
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
    if LOAD_STATE.get() == InternalState::Idle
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
        InternalState::Idle => request_load(),
        InternalState::Failed { stale: false } => {
            RETRY_REQ.set(true);
            LOAD_REQ.set(true);
            set_load_state(LoadState::Loading);
            if let Some(wake) = HOST_WAKE.get() {
                wake();
            }
        }
        InternalState::Loading
        | InternalState::Retrying { .. }
        | InternalState::Ready
        | InternalState::Failed { stale: true } => {}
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
    failed_stale().and_then(|stale| fallback_view(s, p, stale))
}

pub(super) fn poll<S: ToastHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.poll)(s, now, tx);
    }
    if s.toast().stack.entries().is_empty() {
        cancel_wake_host(s, tx);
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
        if failed_stale().is_some() {
            let s_ref: &S = s;
            let can_dismiss =
                s_ref.toast().current().is_some_and(|e| !has_unrenderable_custom(s_ref, e));
            return can_dismiss && super::state::key_ready(s, ev, tx);
        }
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
