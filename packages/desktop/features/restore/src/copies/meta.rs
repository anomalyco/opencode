//! Persists `rune.copy` rows alongside their LRU index and, on native, the paired
//! `rune.search.meta` session metadata used by full-text search for unloaded cached sessions.

use std::collections::VecDeque;
use std::sync::Arc;

use opencode_kit::model::preview;
use opencode_kit::servers::ServerKey;
#[cfg(not(target_arch = "wasm32"))]
use opencode_storage::Storage;
#[cfg(not(target_arch = "wasm32"))]
use opencode_storage::native::search::{SessionMeta, meta as search_meta};

use super::{INDEX, KEEP, key};
use crate::RestoreHost;

/// Writes an encoded `rune.copy` payload, mirrors its current session metadata (native), and
/// updates `rune.copies/index`, discarding any evicted copies and their metadata.
pub(super) fn persist_copy(host: &dyn RestoreHost, server: &ServerKey, id: &str, bytes: Vec<u8>) {
    #[cfg(not(target_arch = "wasm32"))]
    let session_meta = host.copy_session_meta(server, id);
    let (server, id) = (server.as_str().to_owned(), id.to_owned());
    let data: Arc<[u8]> = bytes.into();
    // The index's namespace is read lazily: it's updated on the storage thread once it's in.
    host.with_storage(Box::new(move |s| {
        s.caches().put(&key(&server, &id), i64::from(preview::VERSION), data);
        let store = s.clone();
        #[cfg(not(target_arch = "wasm32"))]
        let names: &[&str] = &[INDEX.0, search_meta::NAMESPACE];
        #[cfg(target_arch = "wasm32")]
        let names: &[&str] = &[INDEX.0];
        s.state().load(
            names,
            Some(Box::new(move || {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(m) = &session_meta {
                    store.state().set_json(search_meta::NAMESPACE, &search_meta::key(&server, &id), m);
                }
                let mut index: VecDeque<(String, String)> =
                    store.state().json(INDEX.0, INDEX.1).unwrap_or_default();
                if index.front().is_some_and(|(s, i)| *s == server && *i == id)
                    && index.len() <= KEEP
                    && !index.iter().skip(1).any(|(s, i)| *s == server && *i == id)
                {
                    return;
                }
                index.retain(|(s, i)| !(*s == server && *i == id));
                index.push_front((server, id));
                let evicted = index.split_off(index.len().min(KEEP));
                store.state().set_json(INDEX.0, INDEX.1, &index);
                for (s, i) in evicted {
                    store.caches().discard(&key(&s, &i));
                    #[cfg(not(target_arch = "wasm32"))]
                    store.state().delete(search_meta::NAMESPACE, &search_meta::key(&s, &i));
                }
            })),
        );
    }));
}

/// Ensures `rune.search.meta` is populated when revisiting a session whose `rune.copy` bytes are
/// unchanged (for example, copies written before metadata was stored). No-op when unchanged.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn sync_from_host(host: &dyn RestoreHost, server: &ServerKey, id: &str) {
    let Some(meta) = host.copy_session_meta(server, id) else { return };
    let k = search_meta::key(server.as_str(), id);
    host.with_storage(Box::new(move |s| {
        let store = s.clone();
        s.state().load(
            &[search_meta::NAMESPACE],
            Some(Box::new(move || {
                store.state().set_json(search_meta::NAMESPACE, &k, &meta);
            })),
        );
    }));
}

#[cfg(not(target_arch = "wasm32"))]
fn is_cached(store: &Storage, server: &str, id: &str, k: &str) -> bool {
    if store.state().text(search_meta::NAMESPACE, k).is_some() {
        return true;
    }
    store
        .state()
        .json::<VecDeque<(String, String)>>(INDEX.0, INDEX.1)
        .is_some_and(|index| index.iter().any(|(s, i)| s == server && i == id))
}

/// Updates `rune.search.meta` for `(server, id)` only when the session already has a cached copy.
#[cfg(not(target_arch = "wasm32"))]
pub fn update_if_cached(host: &dyn RestoreHost, server: &ServerKey, id: &str, meta: SessionMeta) {
    if !host.persists() {
        return;
    }
    let server = host.normalize_peer_key(server).as_str().to_owned();
    let id = id.to_owned();
    host.with_storage(Box::new(move |s| {
        let store = s.clone();
        s.state().load(
            &[INDEX.0, search_meta::NAMESPACE],
            Some(Box::new(move || {
                let k = search_meta::key(&server, &id);
                if is_cached(&store, &server, &id, &k) {
                    store.state().set_json(search_meta::NAMESPACE, &k, &meta);
                }
            })),
        );
    }));
}

/// Updates only the `archived` flag in `rune.search.meta` when `(server, id)` already has stored
/// metadata.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_archived_if_cached(host: &dyn RestoreHost, server: &ServerKey, id: &str, archived: bool) {
    if !host.persists() {
        return;
    }
    let server = host.normalize_peer_key(server).as_str().to_owned();
    let k = search_meta::key(&server, id);
    host.with_storage(Box::new(move |s| {
        let store = s.clone();
        s.state().load(
            &[search_meta::NAMESPACE],
            Some(Box::new(move || {
                if let Some(mut meta) = store.state().json::<SessionMeta>(search_meta::NAMESPACE, &k)
                    && meta.archived != archived
                {
                    meta.archived = archived;
                    store.state().set_json(search_meta::NAMESPACE, &k, &meta);
                }
            })),
        );
    }));
}

/// Drops buffered and persisted `rune.copy` rows and their `rune.search.meta` entries for deleted
/// or missing sessions so full-text search cannot resurrect them.
#[cfg(not(target_arch = "wasm32"))]
pub fn forget_copies(host: &mut dyn RestoreHost, server: &ServerKey, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let norm = host.normalize_peer_key(server);
    let has_mem = {
        let c = &host.restore().copies;
        let hit = |k: &(ServerKey, String)| k.0 == norm && ids.iter().any(|id| id == &k.1);
        c.slots.keys().any(hit)
            || c.written.keys().any(hit)
            || c.written_sig.keys().any(hit)
            || c.last_write.keys().any(hit)
            || c.asked.iter().any(hit)
            || c.dirty_departed.borrow().iter().any(hit)
    };
    if has_mem {
        let c = &mut host.restore_mut().copies;
        let keep = |k: &(ServerKey, String)| !(k.0 == norm && ids.iter().any(|id| id == &k.1));
        c.slots.retain(|k, _| keep(k));
        c.written.retain(|k, _| keep(k));
        c.written_sig.retain(|k, _| keep(k));
        c.last_write.retain(|k, _| keep(k));
        c.asked.retain(keep);
        c.dirty_departed.get_mut().retain(keep);
    }
    if !host.persists() {
        return;
    }
    let server = norm.as_str().to_owned();
    let ids = ids.to_vec();
    host.with_storage(Box::new(move |s| {
        for id in &ids {
            s.caches().discard(&key(&server, id));
        }
        let store = s.clone();
        s.state().load(
            &[INDEX.0, search_meta::NAMESPACE],
            Some(Box::new(move || {
                let mut index: VecDeque<(String, String)> =
                    store.state().json(INDEX.0, INDEX.1).unwrap_or_default();
                let before = index.len();
                index.retain(|(s, i)| !(s == &server && ids.iter().any(|id| id == i)));
                if index.len() != before {
                    store.state().set_json(INDEX.0, INDEX.1, &index);
                }
                let mut cleared = false;
                for id in &ids {
                    let k = search_meta::key(&server, id);
                    if store.state().text(search_meta::NAMESPACE, &k).is_some() {
                        store.state().delete(search_meta::NAMESPACE, &k);
                        cleared = true;
                    }
                }
                if cleared {
                    store.commit_soon();
                }
            })),
        );
    }));
}

/// Drops all buffered and persisted `rune.copy` rows and their `rune.search.meta` entries for a
/// permanently removed server.
#[cfg(not(target_arch = "wasm32"))]
pub fn forget_server_copies(host: &mut dyn RestoreHost, server: &ServerKey) {
    let norm = host.normalize_peer_key(server);
    let has_mem = {
        let c = &host.restore().copies;
        c.slots.keys().any(|(s, _)| *s == norm)
            || c.written.keys().any(|(s, _)| *s == norm)
            || c.written_sig.keys().any(|(s, _)| *s == norm)
            || c.last_write.keys().any(|(s, _)| *s == norm)
            || c.asked.iter().any(|(s, _)| *s == norm)
            || c.dirty_departed.borrow().iter().any(|(s, _)| *s == norm)
    };
    if has_mem {
        let c = &mut host.restore_mut().copies;
        c.slots.retain(|(s, _), _| *s != norm);
        c.written.retain(|(s, _), _| *s != norm);
        c.written_sig.retain(|(s, _), _| *s != norm);
        c.last_write.retain(|(s, _), _| *s != norm);
        c.asked.retain(|(s, _)| *s != norm);
        c.dirty_departed.get_mut().retain(|(s, _)| *s != norm);
    }
    if !host.persists() {
        return;
    }
    let server = norm.as_str().to_owned();
    host.with_storage(Box::new(move |s| {
        let store = s.clone();
        s.state().load(
            &[INDEX.0, search_meta::NAMESPACE],
            Some(Box::new(move || {
                let mut index: VecDeque<(String, String)> =
                    store.state().json(INDEX.0, INDEX.1).unwrap_or_default();
                let before = index.len();
                index.retain(|(s, i)| {
                    if s == &server {
                        store.caches().discard(&key(s, i));
                        false
                    } else {
                        true
                    }
                });
                if index.len() != before {
                    store.state().set_json(INDEX.0, INDEX.1, &index);
                }
                let prefix = format!("{server}\n");
                let mut cleared = false;
                for k in store.state().keys(search_meta::NAMESPACE).unwrap_or_default() {
                    if k.starts_with(&prefix) {
                        store.state().delete(search_meta::NAMESPACE, &k);
                        cleared = true;
                    }
                }
                if cleared {
                    store.commit_soon();
                }
            })),
        );
    }));
}
