//! Lazy post-Frame-0 loader for the extended provider marks (`icons/provider-icons.json`) and
//! file-type badges (`icons/file-icons.json`) omitted from `opencode-web` under
//! `rune-theme-opencode/slim-web-icons`.
//!
//! Fetches run concurrently after Frame 0 paints using browser-native `fetch` anchored to
//! `app.js`'s `import.meta.url` (so subpath mounts and deep `pushState` paths always resolve beside
//! the module without occupying the shared JSPI task fibers). Registration runs inside
//! `AppHandle::update_if` atomically with `Tx::invalidate_memos_by_prefix("")` so cached memos and
//! regions upgrade seamlessly to the full icons with zero stale frames, while fetch or validation
//! failures log a warning and keep the inline fallback icons visible.

use std::cell::Cell;

use opencode_desktop::App;
use rune::AppHandle;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

/// Mirrors `rune_theme_opencode/src/pack.rs` `MAX_PACK_JSON_BYTES` (2 MiB).
const MAX_PACK_JSON_BYTES: u32 = 2 * 1024 * 1024;

#[wasm_bindgen]
extern "C" {
    /// The URL of `app.js`, which `scripts/web.ps1` stages `icons/*.json` beside.
    #[wasm_bindgen(thread_local_v2, js_namespace = ["import", "meta"], js_name = url)]
    static MODULE_URL: String;
}

#[wasm_bindgen(inline_js = "export function fetchIconPack(url, baseUrl, maxBytes, onDone) {\n  (async () => {\n    const resolved = new URL(url, baseUrl || document.baseURI).href;\n    const r = await fetch(resolved);\n    if (!r.ok) {\n      await r.body?.cancel().catch(() => {});\n      throw new Error(`${url}: HTTP ${r.status}`);\n    }\n    const cl = Number(r.headers.get('content-length'));\n    if (Number.isFinite(cl) && cl > maxBytes) {\n      await r.body?.cancel().catch(() => {});\n      throw new Error(`${url}: content-length ${cl} exceeds ${maxBytes} bytes`);\n    }\n    if (!r.body) {\n      const text = await r.text();\n      if (new TextEncoder().encode(text).byteLength > maxBytes) {\n        throw new Error(`${url}: body exceeds ${maxBytes} bytes`);\n      }\n      return text;\n    }\n    const reader = r.body.getReader();\n    const chunks = [];\n    let total = 0;\n    try {\n      for (;;) {\n        const { done, value } = await reader.read();\n        if (done) break;\n        total += value.byteLength;\n        if (total > maxBytes) {\n          await reader.cancel().catch(() => {});\n          throw new Error(`${url}: body exceeds ${maxBytes} bytes`);\n        }\n        chunks.push(value);\n      }\n    } finally {\n      reader.releaseLock();\n    }\n    const out = new Uint8Array(total);\n    let at = 0;\n    for (const chunk of chunks) {\n      out.set(chunk, at);\n      at += chunk.byteLength;\n    }\n    return new TextDecoder('utf-8', { fatal: true }).decode(out);\n  })().then(\n    text => onDone(true, text),\n    err => onDone(false, err instanceof Error ? err.message : String(err)),\n  );\n}\n")]
extern "C" {
    #[wasm_bindgen(js_name = fetchIconPack)]
    fn fetch_icon_pack(url: &str, base_url: &str, max_bytes: u32, on_done: &js_sys::Function);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PackKind {
    Provider,
    File,
}

impl PackKind {
    const fn url(self) -> &'static str {
        match self {
            Self::Provider => "icons/provider-icons.json",
            Self::File => "icons/file-icons.json",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PackState {
    Idle,
    Loading,
    Ready,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PackEvent {
    Start,
    Registered,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PackEffect {
    None,
    Fetch,
    RefreshUi,
}

fn step(state: &mut PackState, event: PackEvent) -> PackEffect {
    match (*state, event) {
        (PackState::Idle, PackEvent::Start) => {
            *state = PackState::Loading;
            PackEffect::Fetch
        }
        (PackState::Loading, PackEvent::Registered) => {
            *state = PackState::Ready;
            PackEffect::RefreshUi
        }
        (PackState::Loading, PackEvent::Failed) => {
            *state = PackState::Failed;
            PackEffect::None
        }
        _ => PackEffect::None,
    }
}

thread_local! {
    static PROVIDER_STATE: Cell<PackState> = const { Cell::new(PackState::Idle) };
    static FILE_STATE: Cell<PackState> = const { Cell::new(PackState::Idle) };
}

fn dispatch(kind: PackKind, event: PackEvent) -> PackEffect {
    let slot = match kind {
        PackKind::Provider => &PROVIDER_STATE,
        PackKind::File => &FILE_STATE,
    };
    let mut state = slot.get();
    let effect = step(&mut state, event);
    slot.set(state);
    effect
}

fn warn_pack(kind: PackKind, detail: &str) {
    let msg = format!("opencode: lazy icon pack {} unavailable ({detail}); keeping fallback icons", kind.url());
    web_sys::console::warn_1(&JsValue::from_str(&msg));
}

/// Starts concurrent post-Frame-0 fetches for both extended icon packs (idempotent: calls after
/// the first are ignored by the state machine).
pub(crate) fn start_lazy_load(handle: AppHandle<App>) {
    let base_url = MODULE_URL.with(String::clone);
    for kind in [PackKind::Provider, PackKind::File] {
        if matches!(dispatch(kind, PackEvent::Start), PackEffect::Fetch) {
            spawn_fetch(kind, &base_url, handle.clone());
        }
    }
}

fn spawn_fetch(kind: PackKind, base_url: &str, handle: AppHandle<App>) {
    let on_done = Closure::once_into_js(move |ok: bool, payload: String| {
        if !ok {
            warn_pack(kind, &payload);
            let _ = dispatch(kind, PackEvent::Failed);
            return;
        }
        handle.update_if(move |_, tx| {
            let registered = match kind {
                PackKind::Provider => rune_theme_opencode::provider_icons::register_provider_icons_json(&payload),
                PackKind::File => rune_theme_opencode::file_icons::register_file_icons_json(&payload),
            };
            match registered {
                Ok(_) => match dispatch(kind, PackEvent::Registered) {
                    PackEffect::RefreshUi => {
                        tx.invalidate_memos_by_prefix("");
                        true
                    }
                    PackEffect::None | PackEffect::Fetch => false,
                },
                Err(err) => {
                    warn_pack(kind, &err.to_string());
                    let _ = dispatch(kind, PackEvent::Failed);
                    false
                }
            }
        });
    });
    fetch_icon_pack(kind.url(), base_url, MAX_PACK_JSON_BYTES, on_done.unchecked_ref());
}
