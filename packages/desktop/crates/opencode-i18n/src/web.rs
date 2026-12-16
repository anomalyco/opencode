//! A page's messages: its module carries English alone (`rune_i18n::codegen` leaves the other
//! locales for run time). At startup `index.html` fetches the chosen locale beside the module and
//! hands the raw JSON through `opencodeInitialLocale`, so the first frame comes up in that
//! language with no extra wait; a switch in Settings fetches `i18n/<id>.json` asynchronously via
//! `window.fetch` and flips `I18N` + wakes the window once the catalog is in memory, never
//! blocking the UI thread on a synchronous `XmlHttpRequest` or flashing English in between.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use wasm_bindgen::prelude::wasm_bindgen;

use crate::{CATALOG, I18N};

type WakeFn = Arc<dyn Fn() + Send + Sync>;

static WANTED: AtomicUsize = AtomicUsize::new(0);
static LOADED_BYTES: AtomicUsize = AtomicUsize::new(0);
static WAKER: Mutex<Option<WakeFn>> = Mutex::new(None);

/// Upper-bound approximate heap bytes retained by dynamically fetched locale message tables on
/// wasm32 (`json.len()` approximates the retained text buffer since `rune_i18n::Catalog` does
/// not expose its internal text buffer length, plus the exact `8 * keys` span table bytes).
pub(crate) fn estimated_bytes() -> usize {
    LOADED_BYTES.load(Ordering::Relaxed)
}

#[wasm_bindgen(inline_js = "export function takeBootLocale(id) {\n  const boot = globalThis.opencodeInitialLocale;\n  if (Array.isArray(boot) && boot[0] === id && typeof boot[1] === 'string') {\n    globalThis.opencodeInitialLocale = null;\n    return boot[1];\n  }\n  return null;\n}\nexport async function fetchLocaleText(url) {\n  const r = await fetch(url);\n  if (!r.ok) throw new Error(`${url}: status ${r.status}`);\n  return await r.text();\n}\n")]
extern "C" {
    #[wasm_bindgen(js_name = takeBootLocale)]
    fn take_boot_locale(id: &str) -> Option<String>;
    #[wasm_bindgen(js_name = fetchLocaleText, catch)]
    async fn fetch_locale_text(url: &str) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>;
}

/// Registers the waker fired when an asynchronous locale catalog load completes.
pub fn on_loaded(wake: impl Fn() + Send + Sync + 'static) {
    let wake: WakeFn = Arc::new(wake);
    let prev = WAKER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .replace(wake);
    drop(prev);
}

/// Returns `true` when `index` is ready in `CATALOG` right now; otherwise starts an asynchronous
/// `fetch` that activates `index` and wakes the window when it lands (if still the newest pick).
pub(crate) fn load_or_spawn(index: usize, id: &str) -> bool {
    WANTED.store(index, Ordering::SeqCst);
    if CATALOG.present(index) {
        return true;
    }
    let span_bytes = || CATALOG.keys().len().saturating_mul(8);
    if let Some(json) = take_boot_locale(id) {
        if let Err(why) = CATALOG.load_json(index, &json) {
            web_sys::console::warn_1(&format!("opencode: the {id} messages didn't load ({why}); the page stays in English").into());
            return false;
        }
        LOADED_BYTES.fetch_add(json.len().saturating_add(span_bytes()), Ordering::Relaxed);
        return true;
    }
    let id = id.to_owned();
    let url = format!("i18n/{id}.json");
    wasm_bindgen_futures::spawn_local(async move {
        let loaded = fetch_locale_text(&url)
            .await
            .map_err(|e| format!("{e:?}"))
            .and_then(|v| v.as_string().ok_or_else(|| "an empty answer".to_owned()))
            .and_then(|json| {
                let was_present = CATALOG.present(index);
                let bytes = json.len().saturating_add(span_bytes());
                CATALOG.load_json(index, &json).map(|()| (!was_present).then_some(bytes))
            });
        match loaded {
            Ok(added) => {
                if let Some(bytes) = added {
                    LOADED_BYTES.fetch_add(bytes, Ordering::Relaxed);
                }
                if WANTED.load(Ordering::SeqCst) == index && I18N.set_locale(index) {
                    let wake = WAKER.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                    if let Some(wake) = wake {
                        wake();
                    }
                }
            }
            Err(why) => {
                web_sys::console::warn_1(&format!("opencode: the {id} messages didn't load ({why}); the page stays in English").into());
            }
        }
    });
    false
}
