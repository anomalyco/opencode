//! A window closed while others stay, kept so it can open again: Desktop forgets it, tabs,
//! panes and drafts (`registry.closed`). Its rows and frame are copied into one value of the
//! lazy namespace `rune.closedWindows` (out of the boot record) and its drafts into documents of
//! their own (`rune.closedWindows:<id>:draft:<tab>`) before the window's own rows go; Undo on the
//! toast another window shows, or Reopen closed window, writes them back and opens it again where
//! it was (its frame, fitted to the displays as a launch fits it, `placement::fit`).
//!
//! What's kept follows the closed draft's rule (`tabs::DRAFT_DAYS`): 7 days from the close, its
//! images with it, since a draft document's `{ blob: { id } }` is what the blob sweep counts. At
//! most the [`KEEP`] newest windows, holding at most [`BYTES`] of images between them; the oldest
//! goes first when a close passes either, and every launch drops those older than 7 days.

/// Browsers run single-window, so closed-window archiving and reopen are no-ops on `wasm32`.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn keep_orphans(_ids: Vec<String>, _now_ms: i64) {}

/// Once a launch: drops kept windows closed more than 7 days ago (no-op on `wasm32`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn expire(_now_ms: i64) {}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::{Map, Value, json};

    use super::super::store::Frame;
    use super::super::{OPEN, Window, open};
    use crate::App;

    const NAMESPACE: &str = "rune.closedWindows";
    const KEEP: usize = 10;
    /// The images all kept windows' drafts may hold together.
    const BYTES: u64 = 256 << 20;
    const DAY_MS: i64 = 24 * 3600 * 1000;

    /// Windows whose rows came back on the storage thread, with where they were, for the window
    /// that asked to open them.
    static BACK: Mutex<Vec<(String, Option<Frame>)>> = Mutex::new(Vec::new());
    /// Fast-path flag guarding [`BACK`] so steady frames never lock the mutex.
    static HAS_BACK: AtomicBool = AtomicBool::new(false);

    /// The document a kept window's draft for tab `key` waits in.
    fn kept_draft(id: &str, key: &str) -> String {
        format!("{NAMESPACE}:{id}:draft:{key}")
    }

    /// The bytes of the images a draft document names (`draft_doc::encode`'s `size`).
    fn image_bytes(doc: &str) -> u64 {
        let Ok(v) = serde_json::from_str::<Value>(doc) else { return 0 };
        v["files"].as_array().into_iter().flatten().filter(|f| f["blob"].is_object()).filter_map(|f| f["size"].as_u64()).sum()
    }

    impl App {
        /// This window is closing for good while others stay: what it held, and `frame`, is kept to
        /// reopen, and the newest other window offers it back. False when it held nothing worth
        /// keeping.
        pub(crate) fn keep_closed_window(&self, frame: Option<Frame>) -> bool {
            let id = self.window.id.clone();
            // Snoozed tabs count: a window holding only those still has tabs to come back.
            if id.is_empty() || (self.tabs.is_empty() && !crate::tabs::snooze::any(self)) {
                return false;
            }
            let rows: Map<String, Value> = crate::storage::window_rows(&id).into_iter().map(|(k, v)| (k, Value::String(v.to_string()))).collect();
            let drafts = self.draft_documents();
            let bytes: u64 = drafts.values().map(|d| image_bytes(d)).sum();
            let keys: Vec<String> = drafts.keys().cloned().collect();
            let now = *self.now_ms;
            let snapshot = json!({ "closedAt": now, "tabs": self.tabs.len(), "rows": rows, "drafts": keys, "bytes": bytes, "frame": frame.map(|f| f.to_json()) });
            crate::storage::with_storage(move |s| {
                for (k, d) in drafts {
                    s.documents().set(&kept_draft(&id, &k), Some(d));
                }
                let store = s.clone();
                s.state().load(&[NAMESPACE], Some(Box::new(move || {
                    store.state().set_json(NAMESPACE, &id, &snapshot);
                    let mut index: VecDeque<String> = store.state().json(NAMESPACE, "index").unwrap_or_default();
                    index.retain(|x| *x != id);
                    index.push_front(id);
                    trim(&store, index, now);
                    store.commit_soon();
                })));
            });
            let front = OPEN.with(|o| o.borrow().iter().filter(|w| w.id != self.window.id && w.life.saved()).max_by_key(|w| w.focused).map(|w| w.app.clone()));
            if let Some(app) = front {
                let id = self.window.id.clone();
                app.update_if(move |s, _| {
                    crate::undo::offer(s, opencode_i18n::t!("rune.undo.windowClosed"), crate::undo::Undoable::Window { id });
                    true
                });
            }
            true
        }
    }

    /// Windows the profile has rows for and no launch opens again (`store::launch_ids`), the one
    /// made last first: each that holds tabs is kept as a window closed now, its drafts with it, so
    /// Reopen closed window brings it back within the rule below; then its own rows go, as a closed
    /// window's do. Runs on the storage thread once everything is read.
    pub fn keep_orphans(ids: Vec<String>, now_ms: i64) {
        crate::storage::with_storage(move |s| keep_lost(s, ids, now_ms));
    }

    /// Once a launch, after the first frame: the windows that have rows and that no launch opens
    /// again go the way [`keep_orphans`] takes them. A window is lost when the saved list doesn't
    /// name it, it isn't open, and it was made before this launch (a tab torn out later has rows
    /// and no place in the list while it follows the pointer). The builds of 23 to 25 Nov 2026
    /// left one behind at every close of the last window by its close button or Alt+F4; a profile
    /// whose last quit there kept its list (the Quit command) still holds them, in the boot record
    /// too. Read and moved on the storage thread: the launch does none of it.
    pub fn sweep_lost(now_ms: i64) {
        static DONE: std::sync::Once = std::sync::Once::new();
        DONE.call_once(|| {
            let open: Vec<String> = OPEN.with(|o| o.borrow().iter().map(|w| w.id.clone()).collect());
            let mark = super::super::store::new_id();
            crate::storage::with_storage(move |s| {
                let listed = s.windows().ids().unwrap_or_default();
                // The one made last first: ours in id order, then the imported ones (one stable
                // partition pass instead of a sort on the same key).
                let (mut lost, imported): (Vec<String>, Vec<String>) = s.windows().stored().into_iter().filter(|id| !listed.contains(id) && !open.contains(id) && super::super::store::made_before(id, &mark)).partition(|id| super::super::store::ours(id));
                lost.extend(imported);
                if lost.is_empty() {
                    return;
                }
                keep_lost(s, lost, now_ms);
            });
        });
    }

    /// [`keep_orphans`] with the storage in hand. A window the saved list names by the time its
    /// rows are read stays as it is.
    fn keep_lost(s: &opencode_storage::Storage, ids: Vec<String>, now_ms: i64) {
        let store = s.clone();
        s.state().load(&[NAMESPACE], Some(Box::new(move || {
            let docs: Vec<String> = ids.iter().flat_map(|id| store.documents().keys(&opencode_storage::draft_document(id, ""))).collect();
            let refs: Vec<&str> = docs.iter().map(String::as_str).collect();
            let again = store.clone();
            store.documents().load(&refs, Some(Box::new(move || {
                let store = again;
                let mut index: VecDeque<String> = store.state().json(NAMESPACE, "index").unwrap_or_default();
                let listed = store.windows().ids().unwrap_or_default();
                // The oldest first, so the one made last ends first in the index.
                for id in ids.iter().rev().filter(|id| !listed.contains(*id)) {
                    let rows: Map<String, Value> = store.state().items(&opencode_storage::window_namespace(id)).unwrap_or_default().into_iter().map(|(k, v)| (k, Value::String(v.to_string()))).collect();
                    let tabs = rows.get("tabs").and_then(Value::as_str).and_then(|t| serde_json::from_str::<Vec<Value>>(t).ok()).map_or(0, |t| t.len());
                    // Snoozed tabs count: they come back when the window does.
                    let snoozed = rows.get(crate::tabs::snooze::KEY).and_then(Value::as_str).map_or(0, crate::tabs::snooze::count_row);
                    if tabs + snoozed > 0 {
                        let prefix = opencode_storage::draft_document(id, "");
                        let (mut keys, mut bytes) = (Vec::new(), 0u64);
                        for doc_key in store.documents().keys(&prefix) {
                            if let opencode_storage::Lookup::Ready(Some(doc)) = store.documents().get(&doc_key) {
                                let key = doc_key[prefix.len()..].to_owned();
                                bytes += image_bytes(&doc);
                                store.documents().set(&kept_draft(id, &key), Some(doc.to_string()));
                                keys.push(key);
                            }
                        }
                        let frame = store.windows().frame(id).map(|f| f.to_json());
                        store.state().set_json(NAMESPACE, id, &json!({ "closedAt": now_ms, "tabs": tabs, "rows": rows, "drafts": keys, "bytes": bytes, "frame": frame }));
                        index.retain(|x| x != id);
                        index.push_front(id.clone());
                    }
                    store.windows().forget(id);
                }
                trim(&store, index, now_ms);
                store.commit_soon();
            })));
        })));
    }

    /// Keeps `index` (newest first) within the rule: 7 days, [`KEEP`] windows, [`BYTES`] of images
    /// (the newest always stays); what falls out goes, its drafts' documents with it. The index
    /// is a ring buffer, so a close puts its window first in O(1) instead of shifting the rest.
    fn trim(store: &opencode_storage::Storage, index: VecDeque<String>, now_ms: i64) {
        let (mut kept, mut bytes) = (Vec::new(), 0u64);
        for id in index {
            let snapshot: Option<Value> = store.state().json(NAMESPACE, &id);
            let fresh = snapshot.as_ref().and_then(|s| s["closedAt"].as_i64()).is_some_and(|at| now_ms - at <= crate::tabs::DRAFT_DAYS * DAY_MS);
            let size = snapshot.as_ref().and_then(|s| s["bytes"].as_u64()).unwrap_or(0);
            if fresh && kept.len() < KEEP && (kept.is_empty() || bytes + size <= BYTES) {
                bytes += size;
                kept.push(id);
                continue;
            }
            for key in snapshot.iter().flat_map(|s| s["drafts"].as_array().cloned().unwrap_or_default()) {
                if let Some(key) = key.as_str() {
                    store.documents().set(&kept_draft(&id, key), None);
                }
            }
            store.state().delete(NAMESPACE, &id);
        }
        store.state().set_json(NAMESPACE, "index", &kept);
    }

    /// Once a launch: drops kept windows closed more than 7 days ago.
    pub fn expire(now_ms: i64) {
        static DONE: std::sync::Once = std::sync::Once::new();
        DONE.call_once(|| {
            crate::storage::with_storage(move |s| {
                let store = s.clone();
                s.state().load(&[NAMESPACE], Some(Box::new(move || {
                    let index: VecDeque<String> = store.state().json(NAMESPACE, "index").unwrap_or_default();
                    if !index.is_empty() {
                        trim(&store, index, now_ms);
                    }
                })));
            });
        });
    }

    /// Window `id`, closed and kept, opens again: its rows and drafts are written back on the
    /// storage thread, then `s`'s next poll opens it where it was ([`poll`]).
    pub fn reopen(s: &App, id: &str) {
        let (id, wake) = (id.to_owned(), (*s.waker).clone());
        crate::storage::with_storage(move |st| {
            let store = st.clone();
            st.state().load(&[NAMESPACE], Some(Box::new(move || {
                let Some(snapshot) = store.state().json::<Value>(NAMESPACE, &id) else { return };
                let keys: Vec<String> = snapshot["drafts"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::to_owned)).collect();
                let docs: Vec<String> = keys.iter().map(|k| kept_draft(&id, k)).collect();
                let refs: Vec<&str> = docs.iter().map(String::as_str).collect();
                let again = store.clone();
                store.documents().load(&refs, Some(Box::new(move || {
                    let store = again;
                    let ns = opencode_storage::window_namespace(&id);
                    for (k, v) in snapshot["rows"].as_object().into_iter().flatten() {
                        if let Some(v) = v.as_str() {
                            store.state().set(&ns, k, v.to_owned());
                        }
                    }
                    for key in &keys {
                        let kept = kept_draft(&id, key);
                        if let opencode_storage::Lookup::Ready(Some(doc)) = store.documents().get(&kept) {
                            store.documents().set(&opencode_storage::draft_document(&id, key), Some(doc.to_string()));
                        }
                        store.documents().set(&kept, None);
                    }
                    // A window kept by an earlier build held its drafts in the snapshot itself.
                    for (k, v) in snapshot["drafts"].as_object().into_iter().flatten() {
                        store.documents().set(&opencode_storage::draft_document(&id, k), v.as_str().map(str::to_owned));
                    }
                    store.state().delete(NAMESPACE, &id);
                    let mut index: Vec<String> = store.state().json(NAMESPACE, "index").unwrap_or_default();
                    index.retain(|x| *x != id);
                    store.state().set_json(NAMESPACE, "index", &index);
                    store.commit_soon();
                    let frame = Frame::from_json(&snapshot["frame"]);
                    {
                        let mut back = BACK.lock().unwrap_or_else(|e| e.into_inner());
                        back.push((id, frame));
                        HAS_BACK.store(true, Ordering::Release);
                    }
                    if let Some(w) = wake {
                        w();
                    }
                })));
            })));
        });
    }

    /// Every poll: windows whose rows came back open, each where it was when it closed (or where
    /// the system puts a new window, for one kept without a frame).
    pub fn poll(s: &App) {
        if !HAS_BACK.load(Ordering::Acquire) {
            return;
        }
        let back = {
            let mut guard = BACK.lock().unwrap_or_else(|e| e.into_inner());
            HAS_BACK.store(false, Ordering::Release);
            std::mem::take(&mut *guard)
        };
        for (id, frame) in back {
            if OPEN.with(|o| o.borrow().iter().any(|w| w.id == id)) {
                continue;
            }
            let _ = open::open(s, Window::new(id, false), frame.and_then(open::refit), false);
        }
    }

    /// The newest window kept to reopen, for Reopen closed window: read on the storage thread.
    pub fn reopen_newest(s: &App) {
        let wake = (*s.waker).clone();
        crate::storage::with_storage(move |st| {
            let store = st.clone();
            st.state().load(&[NAMESPACE], Some(Box::new(move || {
                let index: Vec<String> = store.state().json(NAMESPACE, "index").unwrap_or_default();
                if let Some(id) = index.first() {
                    {
                        let mut asked = BACK_ASK.lock().unwrap_or_else(|e| e.into_inner());
                        asked.push(id.clone());
                        HAS_BACK_ASK.store(true, Ordering::Release);
                    }
                    if let Some(w) = wake {
                        w();
                    }
                }
            })));
        });
    }

    /// Ids [`reopen_newest`] found, to reopen on the next poll.
    static BACK_ASK: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// Fast-path flag guarding [`BACK_ASK`] so steady frames never lock the mutex.
    static HAS_BACK_ASK: AtomicBool = AtomicBool::new(false);

    /// Every poll: asks for the newest kept window's rows when Reopen closed window found one.
    pub fn poll_asked(s: &App) {
        if !HAS_BACK_ASK.load(Ordering::Acquire) {
            return;
        }
        let asked = {
            let mut guard = BACK_ASK.lock().unwrap_or_else(|e| e.into_inner());
            HAS_BACK_ASK.store(false, Ordering::Release);
            std::mem::take(&mut *guard)
        };
        for id in asked {
            reopen(s, &id);
        }
    }

    /// Persists frames and appends any completed reopen ids still queued in [`BACK`] during quit so
    /// multi-window `on_quit` passes never overwrite `saved_ids` without a window whose
    /// `rune.closedWindows` snapshot was already removed.
    pub(crate) fn include_pending_for_quit(ids: &mut Vec<String>) {
        if !HAS_BACK.load(Ordering::Acquire) {
            return;
        }
        let mut guard = BACK.lock().unwrap_or_else(|e| e.into_inner());
        for (id, frame) in guard.iter_mut() {
            if let Some(frame) = frame.take() {
                super::super::store::save_frame(id, frame);
            }
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::include_pending_for_quit;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{expire, keep_orphans, poll, poll_asked, reopen, reopen_newest, sweep_lost};
