//! Display text overrides published by the `context-kit` plugin's `Store.Value("messageDisplay")`.
//!
//! The plugin writes `{ [sessionId]: { [messageId]: editedText } }`; the timeline reads it to show
//! modified messages in place (with an eye toggle back to the original). Parsed once per store
//! version.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use crate::plugin_host::services::store;
use crate::plugin_host::stores;

const PLUGIN: &str = "context-kit";
const KEY: &str = "messageDisplay";

thread_local! {
    static CACHE: RefCell<Option<(u64, HashMap<String, HashMap<String, Arc<str>>>)>> = const { RefCell::new(None) };
}

fn read() -> HashMap<String, HashMap<String, Arc<str>>> {
    let ns = opencode_storage::plugin_namespace(PLUGIN);
    let Some(text) = stores::text(PLUGIN, &ns, KEY) else {
        return HashMap::new();
    };
    serde_json::from_str::<HashMap<String, HashMap<String, String>>>(&text)
        .map(|map| {
            map.into_iter()
                .map(|(session, messages)| {
                    (
                        session,
                        messages
                            .into_iter()
                            .map(|(id, body)| (id, Arc::<str>::from(body)))
                            .collect(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Edited display text for `message_id` in `session`, when the plugin published one.
pub fn edit_for(session: &str, message_id: &str) -> Option<Arc<str>> {
    let version = store::store_version(PLUGIN, KEY);
    CACHE.with_borrow_mut(|cache| {
        if cache.as_ref().is_none_or(|(v, _)| *v != version) {
            *cache = Some((version, read()));
        }
        cache
            .as_ref()
            .and_then(|(_, map)| map.get(session).and_then(|messages| messages.get(message_id)).cloned())
    })
}

/// Stamp for callers that need to know when the published overrides changed.
pub fn version() -> u64 {
    store::store_version(PLUGIN, KEY)
}
