//! A browser page's sign-in to its server: the page (apps/web's index.html) asks for the password,
//! may keep it on the device when the user says so, and signs out (`window.opencodeSignOut`).
//! A native window has none: its servers' credentials are the app's own.

/// Whether this window is a page that can sign out of its server.
#[cfg(target_arch = "wasm32")]
pub(crate) fn can_sign_out() -> bool {
    sign_out_fn().is_some()
}

/// Whether `url` is the server the page signed in to (its `?server=`).
pub(crate) fn is_page_server(url: &str) -> bool {
    can_sign_out() && crate::arg("--server").is_some_and(|server| server.trim_end_matches('/') == url.trim_end_matches('/'))
}

/// Forgets the password the page keeps for its server, and goes back to asking for it.
/// Flushes queued terminal and storage writes synchronously before navigating away so the last
/// debounced tabs and drafts are preserved across re-authentication.
#[cfg(target_arch = "wasm32")]
pub(crate) fn sign_out() {
    crate::terminal::persist::flush();
    crate::storage::flush(opencode_storage::FlushReason::Close, false);
    if let Some(f) = sign_out_fn() {
        let _ = f.call0(&wasm_bindgen::JsValue::UNDEFINED);
    }
}

#[cfg(target_arch = "wasm32")]
fn sign_out_fn() -> Option<js_sys::Function> {
    use wasm_bindgen::JsCast;
    let window = web_sys::window()?;
    js_sys::Reflect::get(&window, &"opencodeSignOut".into()).ok()?.dyn_into().ok()
}

/// Persists a verified token for `base` via `window.opencodeSetPageToken(base, token)` so
/// subsequent visits stay signed in without cookies.
#[cfg(target_arch = "wasm32")]
pub(crate) fn store_page_token(base: &str, token: &str) {
    use wasm_bindgen::{JsCast, JsValue};
    let Some(window) = web_sys::window() else { return };
    let Some(f) = js_sys::Reflect::get(&window, &JsValue::from_str("opencodeSetPageToken"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
    else {
        return;
    };
    let _ = f.call2(&window, &JsValue::from_str(base), &JsValue::from_str(token));
}

/// Takes and clears any initial `#pair=` redemption error stashed by `boot.js`.
#[cfg(target_arch = "wasm32")]
pub(crate) fn take_initial_pair_error() -> Option<String> {
    use wasm_bindgen::JsValue;
    let window = web_sys::window()?;
    let key = JsValue::from_str("opencodeInitialPairError");
    let value = js_sys::Reflect::get(&window, &key).ok()?.as_string()?;
    let _ = js_sys::Reflect::delete_property(&window, &key);
    (!value.is_empty()).then_some(value)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn can_sign_out() -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn sign_out() {}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn store_page_token(_base: &str, _token: &str) {}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn take_initial_pair_error() -> Option<String> {
    None
}
