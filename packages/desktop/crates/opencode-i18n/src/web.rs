//! A page's messages: its module carries English alone (`rune_i18n::codegen` leaves the other
//! locales for run time). At startup `index.html` fetches the chosen locale beside the module and
//! hands the raw JSON through `opencodeInitialLocale`, so the first frame comes up in that
//! language with no extra wait; a switch in Settings fetches `i18n/<id>.json?k=<hash>`
//! asynchronously via `window.fetch` and flips `I18N` + wakes the window once the catalog is in
//! memory, never blocking the UI thread on a synchronous `XmlHttpRequest` or flashing English in
//! between. Payloads are schema-hashed dense tuples parsed directly into `Catalog::load_blob_owned`,
//! with a legacy flat-object fallback via `Catalog::load_json` for rolling deploys.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use wasm_bindgen::prelude::wasm_bindgen;

use crate::web_dense::{KEYS_HASH_HEX, parse_dense_catalog};
use crate::{CATALOG, I18N, KEYS};

type WakeFn = Arc<dyn Fn() + Send + Sync>;

static WANTED: AtomicUsize = AtomicUsize::new(0);
static LOADED_BYTES: AtomicUsize = AtomicUsize::new(0);
static WAKER: Mutex<Option<WakeFn>> = Mutex::new(None);

/// Approximate heap bytes retained by dynamically fetched locale message tables on wasm32 (exact
/// retained `text + spans` bytes for dense catalogs; `json.len() + 8 * keys` upper bound for
/// legacy flat JSON objects).
pub(crate) fn estimated_bytes() -> usize {
    LOADED_BYTES.load(Ordering::Relaxed)
}

fn load_locale_json(index: usize, json: &str) -> Result<usize, String> {
    let first = json
        .as_bytes()
        .iter()
        .copied()
        .find(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
    if first == Some(b'[') {
        let (text, spans) = parse_dense_catalog(json, KEYS_HASH_HEX, KEYS.len())?;
        let retained = text.len().saturating_add(spans.len());
        CATALOG.load_blob_owned(index, text, spans)?;
        return Ok(retained);
    }
    if first == Some(b'{') {
        let retained = json.len().saturating_add(KEYS.len().saturating_mul(8));
        CATALOG.load_json(index, json)?;
        return Ok(retained);
    }
    Err("expected JSON array or object for locale catalog".to_owned())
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

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn locale_url(id: &str) -> String {
    format!("i18n/{id}.json?k={KEYS_HASH_HEX}")
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn warn_load_failure(id: &str, why: &str) {
    web_sys::console::warn_1(
        &format!("opencode: the {id} messages didn't load ({why}); the page stays in English")
            .into(),
    );
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_locale_load(
    index: usize,
    id: &str,
    fetched: Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>,
) {
    let loaded = fetched
        .map_err(|e| format!("{e:?}"))
        .and_then(|v| v.as_string().ok_or_else(|| "an empty answer".to_owned()))
        .and_then(|json| {
            if CATALOG.present(index) {
                return Ok(None);
            }
            load_locale_json(index, &json).map(Some)
        });
    match loaded {
        Ok(added) => {
            if let Some(bytes) = added {
                LOADED_BYTES.fetch_add(bytes, Ordering::Relaxed);
            }
            if WANTED.load(Ordering::SeqCst) == index && I18N.set_locale(index) {
                let wake = WAKER
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if let Some(wake) = wake {
                    wake();
                }
            }
        }
        Err(why) => warn_load_failure(id, &why),
    }
}

/// Returns `true` when `index` is ready in `CATALOG` right now; otherwise starts an asynchronous
/// `fetch` that activates `index` and wakes the window when it lands (if still the newest pick).
pub(crate) fn load_or_spawn(index: usize, id: &str) -> bool {
    WANTED.store(index, Ordering::SeqCst);
    if CATALOG.present(index) {
        return true;
    }
    if let Some(json) = take_boot_locale(id) {
        match load_locale_json(index, &json) {
            Ok(bytes) => {
                LOADED_BYTES.fetch_add(bytes, Ordering::Relaxed);
                return true;
            }
            Err(why) => {
                warn_load_failure(id, &why);
                return false;
            }
        }
    }
    let id = id.to_owned();
    let url = locale_url(&id);
    wasm_bindgen_futures::spawn_local(async move {
        let fetched = fetch_locale_text(&url).await;
        drop(url);
        finish_locale_load(index, &id, fetched);
    });
    false
}
