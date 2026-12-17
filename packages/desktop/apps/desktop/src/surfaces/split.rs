//! Shared helpers for lazy WebAssembly code-splitting surface boundaries (`#[rune::split]`).

use std::collections::VecDeque;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use rune::lazy::LazyError;
use rune::split::SplitError;
use rune::{El, Tx, col, el, row, text};
use rune_kit::ButtonVariant;
use session_view::palette::Pal;

use crate::palette::kit;
use crate::{App, Route, Source, widgets};

/// Maximum queued actions retained per split slot while its Wasm chunk downloads.
pub(crate) const MAX_PENDING_ACTIONS: usize = 32;

/// Explicit coordination phase for loading and initializing a split Wasm chunk.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum LoadPhase {
    #[default]
    Idle,
    Requested,
    Initialized,
}

/// Captures the active server checkout at action enqueue time so deferred split replay drops
/// stale work after switching servers or routing to a different server's session.
#[derive(Clone)]
pub(crate) struct ServerOrigin {
    key: Option<ServerKey>,
    base: Option<String>,
}

impl ServerOrigin {
    pub(crate) fn capture(app: &App) -> Self {
        let base = match rune::Tracked::untracked(&app.source) {
            Source::Live { server, .. } => Some(server.base.clone()),
            Source::Fixture => None,
        };
        let key = base.is_some().then(|| app.checkout.active_untracked().clone());
        Self { key, base }
    }

    pub(crate) fn matches(&self, app: &App) -> bool {
        let cur_base = match rune::Tracked::untracked(&app.source) {
            Source::Live { server, .. } => Some(server.base.as_str()),
            Source::Fixture => None,
        };
        if cur_base.map(|s| s.trim_end_matches('/')) != self.base.as_deref().map(|s| s.trim_end_matches('/')) {
            return false;
        }
        match &self.key {
            Some(key) => {
                crate::servers::runtime::same_peer_key(key, app.checkout.active_untracked())
                    && !matches!(
                        rune::Tracked::untracked(&app.route),
                        Route::Session { server, .. } if !crate::servers::runtime::same_peer_key(server, key)
                    )
            }
            None => true,
        }
    }
}

/// Pushes `action` onto a bounded `VecDeque`, dropping the oldest entry when full.
pub(crate) fn push_bounded<T>(queue: &mut VecDeque<T>, action: T) {
    while queue.len() >= MAX_PENDING_ACTIONS {
        queue.pop_front();
    }
    queue.push_back(action);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn wake_app(s: &App) {
    if let Some(waker) = rune::Tracked::untracked(&s.waker).as_ref() {
        waker();
    }
}

#[inline]
pub(crate) fn skeleton_bar(p: &Pal, w: f32, h: f32, alpha: f32) -> El {
    el().w(w).h(h).radius(4.0).fill(p.border_muted.alpha(alpha))
}

/// Clean themed `oc-2` loading skeleton filling a side/bottom panel while a split chunk downloads.
pub(crate) fn loading_pane(p: &Pal, key: &str, compact: bool) -> El {
    let mut body = col()
        .key(key.to_owned())
        .w_full()
        .h_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .padding(if compact { 12.0 } else { 16.0 })
        .gap(10.0)
        .fill(p.bg_base)
        .child(skeleton_bar(p, if compact { 120.0 } else { 180.0 }, 12.0, 0.75))
        .child(skeleton_bar(p, if compact { 160.0 } else { 280.0 }, 10.0, 0.45))
        .child(skeleton_bar(p, if compact { 100.0 } else { 220.0 }, 10.0, 0.35));
    if !compact {
        body = body.child(skeleton_bar(p, 240.0, 10.0, 0.28));
    }
    body
}

/// Clean themed `oc-2` retry or stale-build reload prompt for a failed split Wasm surface.
pub(crate) fn failed_pane(
    p: &Pal,
    key_prefix: &'static str,
    surface_name: &'static str,
    err: &LazyError<SplitError>,
    on_retry: fn(&mut App, &mut Tx),
) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale {
        "A new version is available".to_owned()
    } else {
        format!("Couldn't load {surface_name}")
    };
    let detail = if stale {
        format!("Reload the page to open {surface_name} with the latest build.")
    } else if matches!(err, LazyError::TimedOut) {
        format!("Loading {surface_name} timed out. Check your connection and try again.")
    } else {
        "Check your connection and try again.".to_owned()
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                if !reload_browser_page() {
                    on_retry(s, tx);
                }
            })
            .build(k)
            .key(format!("{key_prefix}-reload"))
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                on_retry(s, tx);
            })
            .build(k)
            .key(format!("{key_prefix}-retry"))
    };
    col()
        .key(format!("{key_prefix}-failed"))
        .w_full()
        .h_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .center()
        .padding(16.0)
        .fill(p.bg_base)
        .child(
            col()
                .w_full()
                .max_w(360.0)
                .padding(18.0)
                .gap(10.0)
                .radius(10.0)
                .fill(p.layer1)
                .border(0.5, p.border_muted)
                .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
                .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
                .child(row().gap(8.0).pt(4.0).child(primary)),
        )
}

#[cfg(target_arch = "wasm32")]
fn try_apply_web_update(window: &web_sys::Window) -> bool {
    use wasm_bindgen::{JsCast, JsValue};
    js_sys::Reflect::get(window, &JsValue::from_str("opencodeApplyWebUpdate"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .and_then(|f| f.call0(window).ok())
        .and_then(|v| v.as_bool())
        == Some(true)
}

#[cfg(target_arch = "wasm32")]
fn call_location_reload(window: &web_sys::Window) -> bool {
    use wasm_bindgen::{JsCast, JsValue};
    let Ok(loc) = js_sys::Reflect::get(window, &JsValue::from_str("location")) else { return false };
    let Ok(reload) = js_sys::Reflect::get(&loc, &JsValue::from_str("reload")) else { return false };
    reload.dyn_into::<js_sys::Function>().is_ok_and(|func| func.call0(&loc).is_ok())
}

/// Applies a waiting web service-worker update when present, otherwise nudges
/// `registration.update()` (bounded by 1.5 s) before forcing `location.reload()`.
#[cfg(target_arch = "wasm32")]
pub(crate) fn reload_browser_page() -> bool {
    use wasm_bindgen::{JsCast, JsValue};
    let Some(window) = web_sys::window() else { return false };
    if try_apply_web_update(&window) {
        return true;
    }
    let reg_prom = js_sys::Reflect::get(&window, &JsValue::from_str("navigator"))
        .ok()
        .and_then(|nav| js_sys::Reflect::get(&nav, &JsValue::from_str("serviceWorker")).ok())
        .and_then(|sw| {
            let f = js_sys::Reflect::get(&sw, &JsValue::from_str("getRegistration"))
                .ok()?
                .dyn_into::<js_sys::Function>()
                .ok()?;
            f.call0(&sw).ok()?.dyn_into::<js_sys::Promise>().ok()
        });
    if let Some(reg_prom) = reg_prom {
        let win = window.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let update_task = wasm_bindgen_futures::future_to_promise(async move {
                if let Ok(reg) = wasm_bindgen_futures::JsFuture::from(reg_prom).await
                    && let Ok(up) = js_sys::Reflect::get(&reg, &JsValue::from_str("update"))
                    && let Ok(up_fn) = up.dyn_into::<js_sys::Function>()
                    && let Ok(up_val) = up_fn.call0(&reg)
                    && let Ok(up_prom) = up_val.dyn_into::<js_sys::Promise>()
                {
                    let _ = wasm_bindgen_futures::JsFuture::from(up_prom).await;
                }
                Ok(JsValue::UNDEFINED)
            });
            let timer_win = win.clone();
            let timeout = js_sys::Promise::new(&mut |resolve, _| {
                if let Ok(st) = js_sys::Reflect::get(&timer_win, &JsValue::from_str("setTimeout"))
                    && let Ok(st_fn) = st.dyn_into::<js_sys::Function>()
                {
                    let _ = st_fn.call2(&timer_win, &resolve, &JsValue::from_f64(1500.0));
                } else {
                    let _ = resolve.call0(&JsValue::UNDEFINED);
                }
            });
            let pair = js_sys::Array::of2(&update_task, &timeout);
            let _ = wasm_bindgen_futures::JsFuture::from(js_sys::Promise::race(&pair)).await;
            if !try_apply_web_update(&win) {
                let _ = call_location_reload(&win);
            }
        });
        return true;
    }
    call_location_reload(&window)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn reload_browser_page() -> bool {
    false
}