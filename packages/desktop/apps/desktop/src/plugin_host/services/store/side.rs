//! Keep Side Question editors with their window's attachment documents. Only
//! the exchange on the server is shared. Two browser tabs can each have an
//! older snapshot of the same conversation, even in a single browser profile.

use opencode_storage::{HOST_KEY_PREFIX, Storage};
use crate::storage;

const NAMESPACE: &str = "plugin.btw";

/// Use a separate store for each persistent `window`. The original one-shot
/// command keeps its existing session store and its close behavior.
pub(crate) fn name(window: &str) -> String {
    format!("threads@window:{window}")
}

/// The recent list can discard a server listing, but cannot recreate a draft,
/// a local model choice, a reversal or a delivery receipt. Inspect only `key`
/// leaving the list in `ns`, never the whole catalog on a keystroke.
pub(crate) fn disposable(ns: &str, key: &str) -> bool {
    if ns != NAMESPACE { return true; }
    if !key.starts_with("threads@window:") { return true; }
    let Some(value) = storage::json(ns, key) else { return false };
    value["chats"].as_array().is_some_and(|rows| rows.iter().all(|row| {
        row["sessionID"].is_string() && row.as_object().is_some_and(|fields| fields.keys().all(|field| {
            matches!(field.as_str(), "id" | "sessionID" | "title" | "source" | "created" | "updated" | "version")
        }))
    }))
}

/// Remove the rows and recent list for `window` from `storage` only when its
/// attachments expire. A native window still eligible for Undo keeps both.
pub(crate) fn forget(storage: &Storage, window: &str) {
    let window = window.to_owned();
    let store = storage.clone();
    storage.state().load(&[NAMESPACE], Some(Box::new(move || {
        let state = store.state();
        let name = name(&window);
        let prefix = format!("{name}@");
        for key in state.keys(NAMESPACE).into_iter().flatten() {
            if key.starts_with(&prefix) {
                state.delete(NAMESPACE, &key);
            }
        }
        state.delete(NAMESPACE, &format!("{HOST_KEY_PREFIX}recent:{name}"));
    })));
}
