//! Browser / PWA service-worker update UI (`packages/gui-plugins/src/updater/web.tsx`,
//! `web-driver.ts`, `web-machine.ts`): explicit state machine receiving `opencodewebupdate`
//! notifications from `apps/web/boot.js` and rendering the native `oc-2` **Update ready**
//! toast + **Update** titlebar pill in place of any standalone HTML banner.

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[path = "web_updater/md_images_split.rs"]
mod md_images_split;

use std::cell::{Cell, RefCell};

use opencode_i18n::t;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_ui::toast::ToastButton;
use rune::Tx;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

use super::{UpdateButton, WebUpdatePill};
use crate::App;
use crate::status_toast::{self, DesktopToastAction, Entry};

/// Explicit browser update UI state (`packages/gui-plugins/src/updater/web-machine.ts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    /// A new service worker is installed and waiting; `toast` is the active `Update ready` toast
    /// if the user has not dismissed it yet.
    Ready { toast: Option<u64> },
    /// `SKIP_WAITING` was requested; the page is reloading into the new build.
    Applying,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JsPhase {
    Idle,
    Ready,
    Applying,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    JsChanged(JsPhase),
    Apply,
    ToastClosed(u64),
    DismissToast,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    ShowReadyToast { replace: Option<u64> },
    DismissToast(u64),
    CallApply,
}

fn step(state: &mut Phase, event: Event) -> Vec<Effect> {
    match (*state, event) {
        (Phase::Idle, Event::JsChanged(JsPhase::Ready)) => {
            *state = Phase::Ready { toast: None };
            vec![Effect::ShowReadyToast { replace: None }]
        }
        (Phase::Idle, Event::JsChanged(JsPhase::Applying)) => {
            *state = Phase::Applying;
            Vec::new()
        }
        (Phase::Ready { toast }, Event::JsChanged(JsPhase::Idle)) => {
            *state = Phase::Idle;
            toast.into_iter().map(Effect::DismissToast).collect()
        }
        (Phase::Applying, Event::JsChanged(JsPhase::Idle)) => {
            *state = Phase::Idle;
            Vec::new()
        }
        (Phase::Ready { toast }, Event::JsChanged(JsPhase::Applying)) => {
            *state = Phase::Applying;
            toast.into_iter().map(Effect::DismissToast).collect()
        }
        (Phase::Applying, Event::JsChanged(JsPhase::Ready)) => {
            *state = Phase::Ready { toast: None };
            vec![Effect::ShowReadyToast { replace: None }]
        }
        (Phase::Ready { toast }, Event::Apply) => {
            *state = Phase::Applying;
            let mut fx = Vec::new();
            if let Some(id) = toast {
                fx.push(Effect::DismissToast(id));
            }
            fx.push(Effect::CallApply);
            fx
        }
        (Phase::Ready { toast: Some(id) }, Event::DismissToast) => {
            *state = Phase::Ready { toast: None };
            vec![Effect::DismissToast(id)]
        }
        (Phase::Ready { toast: Some(cur) }, Event::ToastClosed(id)) if cur == id => {
            *state = Phase::Ready { toast: None };
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// Per-window slot holding the explicit web update state and last observed JS notification revision.
#[derive(Default)]
struct WebUpdater {
    phase: Phase,
    seen_rev: u64,
    listener_attached: bool,
}

static WEB_UPDATER: Slot<WebUpdater> = Slot::new();

thread_local! {
    static JS_REV: Cell<u64> = const { Cell::new(1) };
    static LISTENER_INSTALLED: Cell<bool> = const { Cell::new(false) };
    static WAKER: RefCell<Option<rune::Waker>> = const { RefCell::new(None) };
}

fn ensure_js_listener(waker: Option<rune::Waker>) {
    if let Some(w) = waker {
        WAKER.with(|cell| *cell.borrow_mut() = Some(w));
    }
    if LISTENER_INSTALLED.with(|installed| installed.replace(true)) {
        return;
    }
    let Some(window) = web_sys::window() else {
        return;
    };
    let on_event = Closure::<dyn FnMut(JsValue)>::new(|_| {
        JS_REV.with(|rev| rev.set(rev.get().wrapping_add(1)));
        WAKER.with(|cell| {
            if let Some(w) = cell.borrow().as_ref() {
                w();
            }
        });
    });
    let _ = window.add_event_listener_with_callback("opencodewebupdate", on_event.as_ref().unchecked_ref());
    on_event.forget();
}

fn read_js_phase() -> JsPhase {
    let Some(window) = web_sys::window() else {
        return JsPhase::Idle;
    };
    let value = js_sys::Reflect::get(&window, &JsValue::from_str("opencodeWebUpdateState"))
        .ok()
        .and_then(|v| v.as_string());
    match value.as_deref() {
        Some("ready") => JsPhase::Ready,
        Some("applying") => JsPhase::Applying,
        _ => JsPhase::Idle,
    }
}

fn call_js_apply() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(func) = js_sys::Reflect::get(&window, &JsValue::from_str("opencodeApplyWebUpdate")) else {
        return;
    };
    if let Ok(func) = func.dyn_into::<js_sys::Function>() {
        let _ = func.call0(&window);
    }
}

fn toast_button(label: String, key: &'static str, primary: bool, action: UpdateButton) -> ToastButton<DesktopToastAction> {
    let action = DesktopToastAction::Updater(action);
    if primary {
        ToastButton::primary(label, action)
    } else {
        ToastButton::secondary(label, action)
    }
    .with_key(key)
}

fn apply_effects(s: &mut App, effects: Vec<Effect>) {
    for fx in effects {
        match fx {
            Effect::ShowReadyToast { replace } => {
                if let Some(old) = replace {
                    status_toast::dismiss_id(s, old);
                }
                let buttons = vec![
                    toast_button(t!("plugin.updater.web.reload").to_owned(), "toast-web-update-reload", true, UpdateButton::Restart),
                    toast_button(t!("plugin.updater.dialog.later").to_owned(), "toast-web-update-later", false, UpdateButton::Later),
                ];
                let entry = Entry {
                    buttons,
                    ..Entry::new(
                        t!("plugin.updater.web.ready.title").to_owned(),
                        Some(t!("plugin.updater.web.ready.message").to_owned()),
                        true,
                    )
                };
                let id = status_toast::show(s, entry, None);
                if let Phase::Ready { toast } = &mut s.kernel.slots.get_mut(&WEB_UPDATER).phase {
                    *toast = Some(id);
                }
            }
            Effect::DismissToast(id) => status_toast::dismiss_id(s, id),
            Effect::CallApply => call_js_apply(),
        }
    }
}

fn dispatch(s: &mut App, event: Event) -> bool {
    let prev = s.kernel.slots.untracked(&WEB_UPDATER).phase;
    let effects = step(&mut s.kernel.slots.get_mut(&WEB_UPDATER).phase, event);
    let changed = s.kernel.slots.untracked(&WEB_UPDATER).phase != prev || !effects.is_empty();
    apply_effects(s, effects);
    changed
}

/// Native titlebar / sidebar pill when a newer PWA build is ready or reloading.
pub(super) fn pill(app: &App) -> Option<WebUpdatePill> {
    match app.kernel.slots.untracked(&WEB_UPDATER).phase {
        Phase::Idle => None,
        Phase::Ready { .. } => Some(WebUpdatePill {
            label: t!("plugin.updater.status.label").to_owned(),
            title: t!("plugin.updater.action.reload").to_owned(),
            busy: false,
        }),
        Phase::Applying => Some(WebUpdatePill {
            label: t!("plugin.updater.status.label").to_owned(),
            title: t!("plugin.updater.action.reloading").to_owned(),
            busy: true,
        }),
    }
}

pub(super) fn pill_pressed(s: &mut App, tx: &mut Tx) {
    tx.instant();
    dispatch(s, Event::Apply);
}

pub(super) fn toast_pressed(s: &mut App, _id: u64, button: UpdateButton, tx: &mut Tx) {
    tx.instant();
    match button {
        UpdateButton::Restart => {
            dispatch(s, Event::Apply);
        }
        UpdateButton::Later => {
            dispatch(s, Event::DismissToast);
        }
        UpdateButton::Download | UpdateButton::Retry => {}
    }
}

pub(super) fn toast_closed(s: &mut App, id: u64) {
    dispatch(s, Event::ToastClosed(id));
}

/// True when the JS service-worker listener is attached and no newer update revision is waiting.
#[inline]
pub(crate) fn is_idle(s: &App) -> bool {
    let rev = JS_REV.with(Cell::get);
    s.kernel
        .slots
        .try_untracked(&WEB_UPDATER)
        .is_some_and(|st| st.listener_attached && st.seen_rev == rev)
}

/// Kernel feature registration for browser / PWA service-worker updates.
pub struct UpdaterFeature;

impl Feature<App> for UpdaterFeature {
    fn id(&self) -> &'static str {
        "feature.web_updater"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&WEB_UPDATER);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            // Hosted here because `UpdaterFeature` is registered unconditionally on `wasm32` in `kernel.rs:232` with no new poll system.
            builder.add_setup("markdown_images.waker", md_images_split::setup_waker);
            builder.add_close("markdown_images.close", md_images_split::on_close);
        }
        builder.schedule(crate::tick::stage::INGEST_LOCAL, "web_updater.poll", |s, _, _| {
            if !s.kernel.slots.untracked(&WEB_UPDATER).listener_attached {
                ensure_js_listener((*s.waker).clone());
                s.kernel.slots.get_mut(&WEB_UPDATER).listener_attached = true;
            }
            let rev = JS_REV.with(Cell::get);
            if s.kernel.slots.untracked(&WEB_UPDATER).seen_rev == rev {
                return false;
            }
            s.kernel.slots.get_mut(&WEB_UPDATER).seen_rev = rev;
            let phase = read_js_phase();
            dispatch(s, Event::JsChanged(phase))
        });
    }
}