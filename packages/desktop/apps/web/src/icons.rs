//! Lazy post-Frame-0 loader for the extended provider marks (`icons/provider-icons.json`) and
//! file-type badges (`icons/file-icons.json`) omitted from `opencode-web` under
//! `rune-theme-opencode/slim-web-icons`.
//!
//! Fetches run concurrently after Frame 0 paints using browser-native `fetch` anchored to
//! `app.js`'s `import.meta.url` (so subpath mounts and deep `pushState` paths always resolve beside
//! the module without going through the API client stack). Both packs settle into an explicit
//! [`IconsState`] machine and register inside a single `AppHandle::update_if` using targeted
//! `Tx::invalidate_memos_by_prefix` calls so only memos that can render provider or file icons
//! rebuild (keeping titlebar, sidebar, tab strip, assistant Markdown, and diff line memos warm).

use std::cell::RefCell;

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

#[wasm_bindgen(inline_js = r#"
// Lazily initialized, immutable codec singletons (stateless when `stream` is omitted/`false`;
// `textEncoder` stays unallocated on streaming browsers that provide `Response.body`).
let textDecoder;
let textEncoder;

export function fetchIconPack(url, baseUrl, maxBytes, onDone) {
  (async () => {
    const resolved = new URL(url, baseUrl || document.baseURI).href;
    const r = await fetch(resolved, { credentials: 'same-origin', redirect: 'manual' });
    if (r.type === 'opaqueredirect' || !r.ok) {
      await r.body?.cancel().catch(() => {});
      throw new Error(`${url}: HTTP ${r.status || 302}`);
    }
    const cl = Number(r.headers.get('content-length'));
    if (Number.isFinite(cl) && cl > maxBytes) {
      await r.body?.cancel().catch(() => {});
      throw new Error(`${url}: content-length ${cl} exceeds ${maxBytes} bytes`);
    }
    if (!r.body) {
      const text = await r.text();
      if ((textEncoder ??= new TextEncoder()).encode(text).byteLength > maxBytes) {
        throw new Error(`${url}: body exceeds ${maxBytes} bytes`);
      }
      return text;
    }
    const reader = r.body.getReader();
    const chunks = [];
    let total = 0;
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        if (value.byteLength === 0) continue;
        total += value.byteLength;
        if (total > maxBytes) {
          await reader.cancel().catch(() => {});
          throw new Error(`${url}: body exceeds ${maxBytes} bytes`);
        }
        chunks.push(value);
      }
    } finally {
      reader.releaseLock();
    }
    if (chunks.length === 0) return '';
    let out = chunks[0];
    if (chunks.length > 1) {
      out = new Uint8Array(total);
      let at = 0;
      for (const chunk of chunks) {
        out.set(chunk, at);
        at += chunk.byteLength;
      }
    }
    return (textDecoder ??= new TextDecoder('utf-8', { fatal: true })).decode(out);
  })().then(
    text => onDone(true, text),
    err => onDone(false, err instanceof Error ? err.message : String(err)),
  );
}
"#)]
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

#[derive(Debug)]
enum PackSlot {
    Pending,
    Ready(String),
    Failed,
}

impl PackSlot {
    fn settled(&self) -> bool {
        !matches!(self, Self::Pending)
    }

    fn take_json(self) -> Option<String> {
        match self {
            Self::Ready(json) => Some(json),
            Self::Pending | Self::Failed => None,
        }
    }
}

#[derive(Debug, Default)]
enum IconsState {
    #[default]
    Idle,
    Loading {
        provider: PackSlot,
        file: PackSlot,
    },
    Settled,
}

enum IconsEvent {
    Start,
    Arrived { kind: PackKind, result: Result<String, String> },
}

enum IconsEffect {
    None,
    FetchBoth,
    Warn { kind: PackKind, detail: String, commit: Option<(Option<String>, Option<String>)> },
    Commit { provider: Option<String>, file: Option<String> },
}

fn step(state: &mut IconsState, event: IconsEvent) -> IconsEffect {
    match (std::mem::take(state), event) {
        (IconsState::Idle, IconsEvent::Start) => {
            *state = IconsState::Loading { provider: PackSlot::Pending, file: PackSlot::Pending };
            IconsEffect::FetchBoth
        }
        (IconsState::Loading { mut provider, mut file }, IconsEvent::Arrived { kind, result }) => {
            let warn = match result {
                Ok(json) => {
                    match kind {
                        PackKind::Provider => provider = PackSlot::Ready(json),
                        PackKind::File => file = PackSlot::Ready(json),
                    }
                    None
                }
                Err(detail) => {
                    match kind {
                        PackKind::Provider => provider = PackSlot::Failed,
                        PackKind::File => file = PackSlot::Failed,
                    }
                    Some(detail)
                }
            };
            let commit = if provider.settled() && file.settled() {
                *state = IconsState::Settled;
                let pair = (provider.take_json(), file.take_json());
                (pair.0.is_some() || pair.1.is_some()).then_some(pair)
            } else {
                *state = IconsState::Loading { provider, file };
                None
            };
            match (warn, commit) {
                (Some(detail), commit) => IconsEffect::Warn { kind, detail, commit },
                (None, Some((provider, file))) => IconsEffect::Commit { provider, file },
                (None, None) => IconsEffect::None,
            }
        }
        (other, _) => {
            *state = other;
            IconsEffect::None
        }
    }
}

thread_local! {
    static STATE: RefCell<IconsState> = const { RefCell::new(IconsState::Idle) };
}

fn dispatch(event: IconsEvent) -> IconsEffect {
    STATE.with(|slot| step(&mut slot.borrow_mut(), event))
}

fn warn_pack(kind: PackKind, detail: &str) {
    let msg = format!("opencode: lazy icon pack {} unavailable ({detail}); keeping fallback icons", kind.url());
    web_sys::console::warn_1(&JsValue::from_str(&msg));
}

/// Memo and enclosing `region_with` prefixes that can render extended provider marks
/// (`provider_icons::named` / `widgets::provider_mark`). Rune's `invalidate_memos_by_prefix`
/// evicts matching entries and their descendants, not enclosing parent regions, so every cached
/// parent wrapping a provider-icon surface is listed here.
const PROVIDER_ICON_MEMO_PREFIXES: &[&str] = &[
    "settings-page",
    "settings-content-body",
    "settings-models-provider-",
    "model-presets-row-",
];

/// Memo and enclosing `region_with` prefixes that can render extended file-type badges
/// (`file_icons` / `tree_icons`), keeping titlebar, sidebar, assistant Markdown (`t-*`),
/// and diff-line (`df-*`, `nr:d:`, `nr:s:`) memos intact.
const FILE_ICON_MEMO_PREFIXES: &[&str] = &[
    "timeline-fade-",
    "sw-",
    "files-workspace-tree",
    "nr:h:",
    "tm-",
    "p-",
    "c-",
    "td-",
    "u-",
];

/// Enclosing parent regions and leaf memos shared by surfaces that can render either icon pack
/// (composer toolbar & attachments, session/conversation/draft wrappers, side/bottom panels, and
/// plugin surfaces). Evicting `session` / `conversation` re-evaluates their outer wrappers while
/// preserving sibling named `t-*` assistant prose, `th-*` thought, and `a-*` subagent memos.
const SHARED_ICON_MEMO_PREFIXES: &[&str] = &[
    "session",
    "conversation",
    "draft",
    "composer-dock",
    "composer-body",
    "composer-toolbar-items",
    "composer-toolbar-trailing",
    "side-body",
    "bottom-body",
    "side-tabbar-",
    "region-window-",
    "plugin-page-",
    "plugin-pill-",
    "js:",
    "plugin-aux-body-",
];

fn commit_packs(handle: AppHandle<App>, provider: Option<String>, file: Option<String>) {
    handle.update_if(move |_, tx| {
        let mut provider_ok = false;
        let mut file_ok = false;
        if let Some(payload) = provider {
            match rune_theme_opencode::provider_icons::register_provider_icons_json(&payload) {
                Ok(_) => provider_ok = true,
                Err(err) => warn_pack(PackKind::Provider, &err.to_string()),
            }
        }
        if let Some(payload) = file {
            match rune_theme_opencode::file_icons::register_file_icons_json(&payload) {
                Ok(_) => file_ok = true,
                Err(err) => warn_pack(PackKind::File, &err.to_string()),
            }
        }
        if provider_ok {
            for &prefix in PROVIDER_ICON_MEMO_PREFIXES {
                tx.invalidate_memos_by_prefix(prefix);
            }
        }
        if file_ok {
            for &prefix in FILE_ICON_MEMO_PREFIXES {
                tx.invalidate_memos_by_prefix(prefix);
            }
        }
        if provider_ok || file_ok {
            for &prefix in SHARED_ICON_MEMO_PREFIXES {
                tx.invalidate_memos_by_prefix(prefix);
            }
        }
        provider_ok || file_ok
    });
}

/// Starts concurrent post-Frame-0 fetches for both extended icon packs (idempotent: calls after
/// the first are ignored by [`IconsState`]).
pub(crate) fn start_lazy_load(handle: AppHandle<App>) {
    if !matches!(dispatch(IconsEvent::Start), IconsEffect::FetchBoth) {
        return;
    }
    let base_url = MODULE_URL.with(String::clone);
    for kind in [PackKind::Provider, PackKind::File] {
        spawn_fetch(kind, &base_url, handle.clone());
    }
}

fn spawn_fetch(kind: PackKind, base_url: &str, handle: AppHandle<App>) {
    let on_done = Closure::once_into_js(move |ok: bool, payload: String| {
        let result = if ok { Ok(payload) } else { Err(payload) };
        match dispatch(IconsEvent::Arrived { kind, result }) {
            IconsEffect::None | IconsEffect::FetchBoth => {}
            IconsEffect::Warn { kind, detail, commit } => {
                warn_pack(kind, &detail);
                if let Some((provider, file)) = commit {
                    commit_packs(handle, provider, file);
                }
            }
            IconsEffect::Commit { provider, file } => commit_packs(handle, provider, file),
        }
    });
    fetch_icon_pack(kind.url(), base_url, MAX_PACK_JSON_BYTES, on_done.unchecked_ref());
}
