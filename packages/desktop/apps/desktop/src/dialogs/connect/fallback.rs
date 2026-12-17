//! Loading skeleton, retry/reload failure card, and stale-build browser reload helper shared by
//! the `connect` and `devtools` lazy Wasm split boundaries.

use opencode_i18n::t;
use rune::lazy::LazyError;
use rune::split::SplitError;
use rune::{El, Tx, col, el, row, text};
use rune_kit::ButtonVariant;
use session_view::dialog::DialogSize;
use session_view::palette::Pal;

use super::split::{self, SplitOverlay};
use crate::palette::kit;
use crate::{App, widgets};

fn skeleton_bar(p: &Pal, w: f32, h: f32, alpha: f32) -> El {
    el().w(w).h(h).radius(4.0).fill(p.border_muted.alpha(alpha))
}

pub(super) fn dialog_skeleton(p: &Pal, size: DialogSize) -> El {
    let base = col().key("connect-split-skeleton").w_full().padding(20.0).gap(12.0)
        .child(skeleton_bar(p, 180.0, 14.0, 0.85))
        .child(skeleton_bar(p, 260.0, 10.0, 0.55));
    match size {
        DialogSize::Normal => base.child(skeleton_bar(p, 200.0, 10.0, 0.45)),
        DialogSize::Large | DialogSize::Tall | DialogSize::XLarge | DialogSize::Fullscreen => base
            .child(skeleton_bar(p, 280.0, 12.0, 0.6))
            .child(skeleton_bar(p, 220.0, 12.0, 0.5))
            .child(skeleton_bar(p, 250.0, 12.0, 0.45))
            .child(skeleton_bar(p, 190.0, 12.0, 0.4)),
    }
}

pub(super) fn dialog_failed(p: &Pal, which: SplitOverlay, noun: &str, err: &LazyError<SplitError>) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale { "A new version is available".to_owned() } else { format!("Couldn't load the {noun}") };
    let detail = if stale {
        format!("Reload the page to open the {noun} with the latest build.")
    } else if matches!(err, LazyError::TimedOut) {
        "Loading timed out. Check your connection and try again.".to_owned()
    } else {
        "Check your connection and try again.".to_owned()
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { split::retry_load(s, tx); } })
            .build(k)
            .key("connect-split-reload")
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); split::retry_load(s, tx); })
            .build(k)
            .key("connect-split-retry")
    };
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(move |s: &mut App, tx: &mut Tx| split::dismiss_overlay(s, tx, which))
        .build(k)
        .key("connect-split-close");
    col().key("connect-split-failed").w_full().padding(20.0).gap(12.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(4.0).child(primary).child(close))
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

/// Applies a waiting service-worker update (or reloads after a bounded 1.5 s check) on stale builds.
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
            let update_task = wasm_bindgen_futures::future_to_promise({
                async move {
                    if let Ok(reg) = wasm_bindgen_futures::JsFuture::from(reg_prom).await
                        && let Ok(up) = js_sys::Reflect::get(&reg, &JsValue::from_str("update"))
                        && let Ok(up_fn) = up.dyn_into::<js_sys::Function>()
                        && let Ok(up_val) = up_fn.call0(&reg)
                        && let Ok(up_prom) = up_val.dyn_into::<js_sys::Promise>()
                    {
                        let _ = wasm_bindgen_futures::JsFuture::from(up_prom).await;
                    }
                    Ok(JsValue::UNDEFINED)
                }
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
pub(crate) fn reload_browser_page() -> bool { false }