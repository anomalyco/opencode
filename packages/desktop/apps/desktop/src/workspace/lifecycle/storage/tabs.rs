//! Window/tab persistence and multi-tab `localStorage` isolation helpers extracted from `storage.rs`.

use std::collections::BTreeMap;
use std::sync::Arc;

use opencode_storage::Lookup;
#[cfg(not(target_arch = "wasm32"))]
use opencode_storage::WindowFrame;
use serde_json::Value;

#[cfg(not(target_arch = "wasm32"))]
use super::json_writer;
use super::{set_json_owned, text, with};
#[cfg(target_arch = "wasm32")]
use super::text_fresh;

/// Changes part of a JSON value shared by several owners (`layout`, `server`, `settings.v3`): `f`
/// edits the stored value (an object when absent). On native, mutates the loaded object in place
/// without deep-cloning the tree and hands it directly to [`set_json_owned`] (off-UI `json_writer`
/// serializes and `Storage::state` skips unchanged text, with zero false-negative suppression).
/// On `wasm32`, reads `before` via [`text_fresh`] so concurrent browser tabs merge rather than
/// clobber each other's `opencode.global.dat` keys.
pub fn update(name: &str, key: &str, f: impl FnOnce(&mut serde_json::Map<String, Value>)) {
    #[cfg(target_arch = "wasm32")]
    {
        let before = text_fresh(name, key)
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Default::default()));
        let mut after = before.clone();
        if let Some(map) = after.as_object_mut() {
            f(map);
        }
        if after != before {
            set_json_owned(name, key, after);
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let existing = super::json(name, key).filter(Value::is_object);
        let was_absent = existing.is_none();
        let mut value = existing.unwrap_or_else(|| Value::Object(Default::default()));
        if let Some(map) = value.as_object_mut() {
            f(map);
        }
        if !(was_absent && value.as_object().is_some_and(serde_json::Map::is_empty)) {
            set_json_owned(name, key, value);
        }
    }
}

/// A document's JSON text (drafts, prompt history); `None` when absent, `Pending` while it waits
/// on disk ([`load_docs`]).
pub fn doc(key: &str) -> Lookup {
    with(
        |s| s.documents().get(key),
        |boot, queued| match queued.doc(key) {
            Some(v) => Lookup::Ready(v.map(Arc::from)),
            // The packet holds each window's shown draft; any other waits for stage B.
            None => boot.document(key).map_or(Lookup::Pending, |v| Lookup::Ready(Some(Arc::from(v)))),
        },
    )
}

/// Sets or removes a document (unchanged writes nothing). Drafts use the mmap journal first and
/// only `commit_soon` when unjournaled; non-draft docs coalesce under `DOCS_MS` write-behind.
pub fn set_doc(key: &str, value: Option<String>) {
    let (rev, journaled) = opencode_storage::journal::record_journaled(key, value.as_deref());
    put_doc(key, value, rev, opencode_storage::journal::is_draft_key(key) && !journaled);
}

/// A draft whose words a prompt takes (`send_failed`): removed without a journal record, since
/// until the prompt's row is committed the words are only there. Returns the revision the row
/// settles ([`opencode_storage::OutboxPut::clear_documents`]).
pub fn hand_off_doc(key: &str) -> u64 {
    let rev = opencode_storage::journal::latest(key);
    put_doc(key, None, 0, true);
    rev
}

fn put_doc(key: &str, value: Option<String>, rev: u64, commit: bool) {
    with(
        |s| { if s.documents().set_rev(key, value.clone(), rev) && commit { s.commit_soon(); } },
        |boot, queued| {
            let current = queued.doc(key).unwrap_or_else(|| boot.document(key).map(str::to_owned));
            if current != value { queued.docs.push((key.to_owned(), value.clone(), rev)); }
        },
    );
}

/// The documents stored under `prefix`; empty until the storage is ready.
pub fn doc_keys(prefix: &str) -> Vec<String> { with(|s| s.documents().keys(prefix), |_, _| Vec::new()) }

/// Reads documents into memory on the storage thread; `done` runs there once they're in (at
/// once when they are, or when nothing is stored).
pub fn load_docs(keys: &[&str], done: Box<dyn FnOnce() + Send>) { with(|s| s.documents().load(keys, Some(done)), |_, _| {}); }

/// The window ids saved at the last quit, in order; none when no list was ever saved.
pub fn window_ids() -> Option<Vec<String>> {
    let ids: Vec<String> = serde_json::from_str(&text("opencode.settings", "windowIds")?).ok()?;
    Some(ids.into_iter().filter(|id| !id.is_empty()).collect())
}

pub fn save_window_ids(ids: &[String]) {
    set_json_owned("opencode.settings", "windowIds", serde_json::json!(ids));
}

/// Window `id`'s frame as last saved.
#[cfg(not(target_arch = "wasm32"))]
pub fn frame(id: &str) -> Option<WindowFrame> {
    with(|s| s.windows().frame(id), |boot, queued| queued.frame(boot, id))
}

/// Records window `id`'s frame (coalesced under `WINDOWS_MS`; call when a move or resize settles and on close).
#[cfg(not(target_arch = "wasm32"))]
pub fn set_frame(id: &str, frame: WindowFrame) {
    with(
        |s| { s.windows().set_frame(id, frame); },
        |boot, queued| { if queued.frame(boot, id) != Some(frame) { queued.frames.push((id.to_owned(), frame)); } },
    );
}

/// Window `id` closed for good: its frame, tabs, panes and drafts go (Desktop's `registry.closed`).
#[cfg(not(target_arch = "wasm32"))]
pub fn forget_window(id: &str) {
    let _ = json_writer::drain();
    with(|s| { s.windows().forget(id); s.commit_soon(); }, |_, queued| queued.forgotten.push(id.to_owned()));
}

/// Remove the expired browser window `id` and its drafts. The browser provides
/// window rows immediately, but the attachment index arrives after startup.
#[cfg(target_arch = "wasm32")]
pub fn forget_web_window(id: &str) {
    let name = opencode_storage::window_namespace(id);
    let id = id.to_owned();
    super::with_storage(move |s| {
        crate::plugin_host::services::store::side::forget(s, &id);
        s.state().clear(&name);
        let store = s.clone();
        s.on_docs_index_ready(Box::new(move || {
            for key in store.documents().keys(&format!("{name}:")) {
                store.documents().set(&key, None);
            }
        }));
    });
}

/// Records the most recently written browser tab window ID (both primary `browser.<hash>` and
/// sibling `browser.<hash>.<sub8>`) under `opencode.settings` using fresh `localStorage` reads
/// so switching focus back from Tab 2 to Tab 1 always updates `browserLastWindow.<hash>`.
#[cfg(target_arch = "wasm32")]
pub(super) fn note_web_window_write(namespace: &str) {
    let Some(rest) = namespace.strip_prefix("opencode.window.") else { return };
    let Some(id) = rest.strip_suffix(".dat") else { return };
    let Some(after_browser) = id.strip_prefix("browser.") else { return };
    let hash = match after_browser.split_once('.') {
        Some((h, sub)) if !sub.is_empty() => h,
        None => after_browser,
        _ => return,
    };
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return;
    }
    let last_key = format!("browserLastWindow.{hash}");
    let encoded = serde_json::to_string(id).unwrap_or_default();
    if encoded.is_empty() {
        return;
    }
    with(
        |s| {
            if s.state().text_fresh("opencode.settings", &last_key).as_deref() != Some(encoded.as_str()) {
                s.state().set("opencode.settings", &last_key, encoded);
            }
        },
        |_, _| {},
    );
}

/// Window `id`'s own namespace (`opencode.window.<id>.dat`), every row of it: what the packet
/// holds before stage B, everything after.
pub fn window_rows(id: &str) -> BTreeMap<String, Arc<str>> {
    #[cfg(not(target_arch = "wasm32"))]
    let _ = json_writer::drain();
    let name = opencode_storage::window_namespace(id);
    with(
        |s| s.state().items(&name).unwrap_or_default().into_iter().collect(),
        |boot, queued| {
            let mut rows: BTreeMap<String, Arc<str>> = boot.namespace(&name).map(|(k, v)| (k.to_owned(), Arc::from(v))).collect();
            for (n, k, v) in &queued.state {
                if *n == name {
                    match v {
                        Some(v) => { rows.insert(k.clone(), v.clone()); }
                        None => { rows.remove(k); }
                    }
                }
            }
            rows
        },
    )
}
