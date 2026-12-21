//! Write-behind coalescing buffers for the `wasm32` storage backend (`state`, `windows`,
//! `docs`, `previews`, `caches`) with per-key `QuotaExceededError` isolation and a synchronous
//! `localStorage` emergency draft journal for `pagehide` / `visibilitychange` durability.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use rune_core::machine::Attempt;
use serde_json::{Map, Value as JsonValue};
use wasm_bindgen::JsValue;

use crate::cache::{Doc, PostLoadGuard};
use crate::machine::draft_gc::DraftGcEvent;
use crate::machine::write_behind::{self as wb, WriteBehindEffect, WriteBehindEvent};
use crate::{FlushReason, Loaded, WindowFrame};

use super::idb::{BatchOutcome, Idb, QueuedIdb, bytes, classify_js_error, get, put, write_batch_isolated};

pub(super) fn pack_tagged(tag: i64, data: &[u8]) -> JsValue {
    let mut b = tag.to_le_bytes().to_vec();
    b.extend_from_slice(data);
    JsValue::from(js_sys::Uint8Array::from(&b[..]))
}

pub(super) fn unpack_tagged(v: &JsValue) -> Option<(i64, Vec<u8>)> {
    let b = bytes(v)?;
    if b.len() < 8 {
        return None;
    }
    Some((i64::from_le_bytes(b[..8].try_into().unwrap_or([0; 8])), b[8..].to_vec()))
}
use super::{FRAMES, Web, gc_event, later, lock_cache, now_ms};

pub(super) type StateKey = (String, String);
pub(super) type Value = Option<Arc<str>>;
pub(super) type StateValue = (Value, u64);
pub(super) type DocValue = (Value, u64);
pub(super) type TaggedValue = Option<(i64, Arc<[u8]>)>;

/// Coalescing delays on `wasm32`: `pagehide` and `visibilitychange` flush immediately.
pub(super) const STATE_MS: u64 = 2_000;
pub(super) const DOCS_MS: u64 = 3_000;
pub(super) const WINDOWS_MS: u64 = 2_000;
pub(super) const PREVIEWS_MS: u64 = 5_000;
pub(super) const CACHES_MS: u64 = 5_000;

/// Synchronous `localStorage` emergency journal for pending/in-flight drafts during `pagehide`.
const DRAFT_JOURNAL_KEY: &str = "rune.web.draft_journal";
const MAX_JOURNAL_BYTES: usize = 512 * 1024;

pub(super) fn has_any_pending(web: &Web) -> bool {
    wb::has_pending(&web.state)
        || wb::has_pending(&web.windows)
        || wb::has_pending(&web.docs)
        || wb::has_pending(&web.previews)
        || wb::has_pending(&web.caches)
}

pub(super) fn flush_all(web: &Rc<RefCell<Web>>, reason: FlushReason) -> usize {
    if matches!(reason, FlushReason::Close | FlushReason::Quit | FlushReason::Hide) {
        snapshot_draft_journal(web);
    }
    let mut rows = 0;
    rows += state_event(web, WriteBehindEvent::FlushRequested);
    rows += windows_event(web, WriteBehindEvent::FlushRequested);
    rows += docs_event(web, WriteBehindEvent::FlushRequested);
    rows += previews_event(web, WriteBehindEvent::FlushRequested);
    rows += caches_event(web, WriteBehindEvent::FlushRequested);
    rows
}

/// Exact UTF-8 byte length of a JSON-encoded string under `serde_json`'s `CompactFormatter`
/// (control bytes `0x00..=0x1F`, `"`, and `\\` are escaped; non-ASCII UTF-8 passes through verbatim).
fn json_str_wire_len(s: &str) -> usize {
    let extra = s.bytes().fold(0usize, |acc, b| {
        acc.saturating_add(match b {
            b'"' | b'\\' | 0x08..=0x0A | 0x0C | 0x0D => 1,
            0x00..=0x07 | 0x0B | 0x0E..=0x1F => 5,
            _ => 0,
        })
    });
    s.len().saturating_add(2).saturating_add(extra)
}

/// Exact UTF-8 byte length of `serde_json::to_string(v)` without allocating.
/// Callers pass values decoded by `serde_json::from_str`, so nesting depth is already bounded.
fn json_val_wire_len(v: &JsonValue) -> usize {
    match v {
        JsonValue::Null => 4,
        JsonValue::Bool(true) => 4,
        JsonValue::Bool(false) => 5,
        JsonValue::String(s) => json_str_wire_len(s),
        JsonValue::Number(n) => {
            struct CountWriter(usize);
            impl fmt::Write for CountWriter {
                fn write_str(&mut self, s: &str) -> fmt::Result {
                    self.0 = self.0.saturating_add(s.len());
                    Ok(())
                }
            }
            let mut w = CountWriter(0);
            let Ok(()) = fmt::write(&mut w, format_args!("{n}")) else { return 0 };
            w.0
        }
        JsonValue::Array(a) => a.iter().fold(
            2usize.saturating_add(a.len().saturating_sub(1)),
            |acc, item| acc.saturating_add(json_val_wire_len(item)),
        ),
        JsonValue::Object(m) => m.iter().fold(
            2usize.saturating_add(m.len().saturating_sub(1)),
            |acc, (k, val)| {
                acc.saturating_add(json_str_wire_len(k))
                    .saturating_add(1)
                    .saturating_add(json_val_wire_len(val))
            },
        ),
    }
}

/// Synchronously snapshots all currently buffered or in-flight `Cmd::Doc` entries into
/// `localStorage` so closing or freezing the tab mid-IDB-transaction never loses typed drafts.
pub(super) fn snapshot_draft_journal(web: &Rc<RefCell<Web>>) {
    let (ls, pending): (Option<web_sys::Storage>, Vec<(String, Option<Arc<str>>)>) = {
        let w = web.borrow();
        let mut entries = Vec::new();
        wb::visit_entries(&w.docs, |k, (v, _)| {
            entries.push((k.clone(), v.clone()));
        });
        (w.ls.clone(), entries)
    };
    if pending.is_empty() {
        return;
    }
    let Some(ls) = ls else { return };
    let mut map: Map<String, JsonValue> = ls
        .get_item(DRAFT_JOURNAL_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Map<String, JsonValue>>(&raw).ok())
        .unwrap_or_default();
    let mut approx_bytes: usize = map.iter().fold(0usize, |acc, (k, v)| {
        acc.saturating_add(k.len()).saturating_add(json_val_wire_len(v))
    });
    for (k, v) in pending {
        let old_size = map.get(&k).map_or(0, |old| k.len().saturating_add(json_val_wire_len(old)));
        let new_size = k.len().saturating_add(v.as_deref().map_or(4, json_str_wire_len));
        let next_bytes = approx_bytes
            .saturating_sub(old_size)
            .saturating_add(new_size);
        if v.is_some() && next_bytes > MAX_JOURNAL_BYTES {
            continue;
        }
        approx_bytes = next_bytes;
        let val = match v {
            Some(text) => JsonValue::String(text.to_string()),
            None => JsonValue::Null,
        };
        map.insert(k, val);
    }
    if let Ok(encoded) = serde_json::to_string(&map)
        && ls.set_item(DRAFT_JOURNAL_KEY, &encoded).is_err()
    {
        let tombstones: Map<String, JsonValue> =
            map.into_iter().filter(|(_, v)| v.is_null()).collect();
        if !tombstones.is_empty()
            && let Ok(compact) = serde_json::to_string(&tombstones)
        {
            let _ = ls.set_item(DRAFT_JOURNAL_KEY, &compact);
        }
    }
}

/// Removes committed document keys from the `localStorage` emergency journal (skipping any key
/// that already has a newer pending write buffered in `web.docs`).
fn clear_draft_journal_keys(web: &Rc<RefCell<Web>>, committed: &[String]) {
    if committed.is_empty() {
        return;
    }
    let (ls, removable): (Option<web_sys::Storage>, Vec<&String>) = {
        let w = web.borrow();
        let keys = committed.iter().filter(|k| wb::peek(&w.docs, *k).is_none()).collect();
        (w.ls.clone(), keys)
    };
    if removable.is_empty() {
        return;
    }
    let Some(ls) = ls else { return };
    let Some(raw) = ls.get_item(DRAFT_JOURNAL_KEY).ok().flatten() else { return };
    let Ok(mut map) = serde_json::from_str::<Map<String, JsonValue>>(&raw) else {
        let _ = ls.remove_item(DRAFT_JOURNAL_KEY);
        return;
    };
    let mut changed = false;
    for k in removable {
        if map.remove(k).is_some() {
            changed = true;
        }
    }
    if !changed {
        return;
    }
    if map.is_empty() {
        let _ = ls.remove_item(DRAFT_JOURNAL_KEY);
    } else if let Ok(encoded) = serde_json::to_string(&map) {
        let _ = ls.set_item(DRAFT_JOURNAL_KEY, &encoded);
    }
}

/// Replays any emergency `pagehide` draft entries from `localStorage` belonging to this tab's
/// active window namespaces (or global docs), hydrating `cache.docs` immediately and returning
/// `(key, value, seq)` rows to commit durably once IndexedDB opens.
pub(super) fn replay_draft_journal(
    ls: Option<&web_sys::Storage>,
    active_namespaces: Option<&HashSet<String>>,
    cache: &mut crate::cache::Cache,
) -> Vec<(String, Option<Arc<str>>, u64)> {
    let Some(ls) = ls else { return Vec::new() };
    let Some(raw) = ls.get_item(DRAFT_JOURNAL_KEY).ok().flatten() else { return Vec::new() };
    let Ok(map) = serde_json::from_str::<Map<String, JsonValue>>(&raw) else { return Vec::new() };
    let mut replay = Vec::new();
    for (doc_key, val) in map {
        let owner_ns = doc_key.split_once(":draft:").map(|(ns, _)| ns);
        if let (Some(ns), Some(active)) = (owner_ns, active_namespaces)
            && ns.starts_with("opencode.window.browser.")
            && !active.contains(ns)
        {
            continue;
        }
        let value: Option<Arc<str>> = match val {
            JsonValue::String(s) => Some(Arc::from(s)),
            JsonValue::Null => None,
            _ => continue,
        };
        match &value {
            Some(v) => { cache.docs.insert(doc_key.clone(), Doc::Present(v.clone())); }
            None => { cache.docs.insert(doc_key.clone(), Doc::Absent); }
        }
        let seq = cache.mark_doc_dirty(&doc_key);
        replay.push((doc_key, value, seq));
    }
    replay
}

/// Flushes queued documents before a Tier-0 `OutboxOp::Put` and drops `clear_keys` from the
/// document buffer so a cleared draft can never be resurrected by a later write-behind retry.
pub(super) fn flush_docs_for_outbox(web: &Rc<RefCell<Web>>, clear_keys: &[(String, u64)]) {
    if !clear_keys.is_empty() {
        let drop_set: HashSet<String> = clear_keys.iter().map(|(k, _)| k.clone()).collect();
        let keys_vec: Vec<String> = drop_set.iter().cloned().collect();
        let _ = docs_event(web, WriteBehindEvent::Drop(Box::new(move |k, _| drop_set.contains(k))));
        clear_draft_journal_keys(web, &keys_vec);
    }
    let _ = docs_event(web, WriteBehindEvent::FlushRequested);
}

/// Closes IndexedDB-backed write-behind buffers when IDB permanently fails or closes so retry
/// timers never spin in Private Browsing.
pub(super) fn close_idb_buffers(web: &Rc<RefCell<Web>>) {
    let _ = docs_event(web, WriteBehindEvent::CloseRequested);
    let _ = previews_event(web, WriteBehindEvent::CloseRequested);
    let _ = caches_event(web, WriteBehindEvent::CloseRequested);
}

pub(super) fn settle_closed_docs(web: &Rc<RefCell<Web>>, attempt: Attempt) {
    let _ = docs_event(web, WriteBehindEvent::WriteSucceeded { attempt });
}

pub(super) fn settle_closed_previews(web: &Rc<RefCell<Web>>, attempt: Attempt) {
    let _ = previews_event(web, WriteBehindEvent::WriteSucceeded { attempt });
}

pub(super) fn settle_closed_caches(web: &Rc<RefCell<Web>>, attempt: Attempt) {
    let _ = caches_event(web, WriteBehindEvent::WriteSucceeded { attempt });
}

pub(super) fn handle_batch_failure(
    web: &Rc<RefCell<Web>>,
    store_name: &'static str,
    (msg, is_quota): (String, bool),
    entries: Vec<(String, Option<JsValue>)>,
    cb: impl FnOnce(BatchOutcome) + 'static,
) {
    crate::note_write(Some((msg.clone(), is_quota)));
    if !is_quota {
        cb(BatchOutcome::Failed(msg));
        return;
    }
    if entries.len() <= 1 {
        if let Some((k, _)) = entries.first() {
            web_sys::console::warn_1(&format!("opencode-storage: skipping {store_name}:{k} after quota error: {msg}").into());
        }
        cb(BatchOutcome::IsolatedQuota { committed: HashSet::new() });
        return;
    }
    let remaining = Rc::new(RefCell::new((entries.len(), HashSet::<String>::new(), Some(cb))));
    for (k, v) in entries {
        let rem = remaining.clone();
        let key_name = k.clone();
        put(web, store_name, &k, v.as_ref(), move |res| {
            let done = {
                let mut g = rem.borrow_mut();
                match res {
                    Ok(()) => { g.1.insert(key_name); }
                    Err(e) => web_sys::console::warn_1(&format!("opencode-storage: skipping {store_name}:{key_name}: {e}").into()),
                }
                g.0 -= 1;
                if g.0 == 0 {
                    Some((std::mem::take(&mut g.1), g.2.take()))
                } else {
                    None
                }
            };
            if let Some((committed, Some(cb))) = done {
                cb(BatchOutcome::IsolatedQuota { committed });
            }
        });
    }
}

fn rehydrate_keys(c: &mut crate::cache::Cache, ls: &web_sys::Storage, name: &str, keys: Vec<String>) {
    let (mut found, mut absent) = (BTreeMap::new(), Vec::new());
    for key in keys {
        match ls.get_item(&[name, ":", key.as_str()].concat()) {
            Ok(Some(v)) => { found.insert(key, Arc::<str>::from(v)); }
            Ok(None) => absent.push(key),
            Err(_) => {}
        }
    }
    c.rehydrate_web(name, found, &absent);
}

pub(super) fn load_state(web: &Rc<RefCell<Web>>, names: Vec<String>, done: Option<Loaded>) {
    let (ls, cache) = {
        let w = web.borrow();
        (w.ls.clone(), w.cache.clone())
    };
    let has_done = done.is_some();
    let mut pinned = Vec::new();
    {
        let mut c = lock_cache(&cache);
        for name in names {
            c.loading_state.remove(&name);
            let keys = c.evicted_state_keys(&name);
            if keys.is_empty() {
                if has_done && crate::is_lazy_plugin_namespace(&name) {
                    c.pin_state_load(&name, PostLoadGuard::None);
                    pinned.push(name);
                }
                continue;
            }
            if let Some(ls) = &ls {
                rehydrate_keys(&mut c, ls, &name, keys);
                if crate::is_lazy_plugin_namespace(&name) {
                    c.pin_state_load(&name, PostLoadGuard::JustLoaded);
                    pinned.push(name);
                }
            }
        }
    }
    if let Some(done) = done {
        done();
    }
    if !pinned.is_empty() {
        let mut c = lock_cache(&cache);
        for name in &pinned {
            c.finish_state_load(name);
        }
    }
}

pub(super) fn load_docs(web: &Rc<RefCell<Web>>, keys: Vec<String>, done: Option<Loaded>) {
    let left = Rc::new(RefCell::new((keys.len(), Vec::<String>::new(), done)));
    if keys.is_empty()
        && let Some(done) = left.borrow_mut().2.take()
    {
        done();
    }
    for key in keys {
        let (cache, left) = (web.borrow().cache.clone(), left.clone());
        let k = key.clone();
        get(web, "documents", &key, move |v| {
            let mut pinned = false;
            if let Some(text) = v.as_string() {
                let mut c = lock_cache(&cache);
                if matches!(c.docs.get(&k), Some(Doc::Stored)) {
                    c.pin_doc_load(&k);
                    c.docs.insert(k.clone(), Doc::Present(text.into()));
                    pinned = true;
                }
            }
            let (finished_done, finished_pins) = {
                let mut l = left.borrow_mut();
                if pinned {
                    l.1.push(k);
                }
                l.0 -= 1;
                if l.0 == 0 { (l.2.take(), std::mem::take(&mut l.1)) } else { (None, Vec::new()) }
            };
            if let Some(done) = finished_done {
                done();
            }
            if !finished_pins.is_empty() {
                let mut c = lock_cache(&cache);
                for key in &finished_pins {
                    c.finish_doc_load(key);
                }
            }
        });
    }
}

pub(super) fn ls_set_classified(web: &Rc<RefCell<Web>>, key: &str, value: Option<&str>) -> Result<(), (String, bool)> {
    let w = web.borrow();
    let Some(ls) = &w.ls else { return Ok(()) };
    value
        .map_or_else(|| ls.remove_item(key), |v| ls.set_item(key, v))
        .map_err(|e| classify_js_error(&e))
}

/// Steps the `localStorage` state buffer; isolates failing keys so deletes always land and a
/// single `QuotaExceededError` never wedges `WriteBehind`.
pub(super) fn state_event(web: &Rc<RefCell<Web>>, event: WriteBehindEvent<StateKey, StateValue>) -> usize {
    let effects: Vec<_> = {
        let mut w = web.borrow_mut();
        let Web { seq, state, .. } = &mut *w;
        wb::step(seq, state, event, STATE_MS).into_iter().collect()
    };
    let mut written = 0;
    for effect in effects {
        match effect {
            WriteBehindEffect::ArmTimer { attempt, delay_ms } => {
                let again = web.clone();
                later(delay_ms, move || { state_event(&again, WriteBehindEvent::TimerFired { attempt }); });
            }
            WriteBehindEffect::WriteBatch { attempt, batch } => {
                written += batch.len();
                let outcome = write_state_isolated(web, &batch);
                let next = match outcome {
                    LsOutcome::AllOk => {
                        crate::note_write(None);
                        WriteBehindEvent::WriteSucceeded { attempt }
                    }
                    LsOutcome::IsolatedQuota(msg) => {
                        crate::note_write(Some((msg, true)));
                        WriteBehindEvent::WriteSucceeded { attempt }
                    }
                    LsOutcome::Transient { error, succeeded } => {
                        crate::note_write(Some((error.clone(), false)));
                        if !succeeded.is_empty() {
                            let _ = state_event(web, WriteBehindEvent::Drop(Box::new(move |k, _| succeeded.contains(k))));
                        }
                        WriteBehindEvent::WriteFailed { attempt, error }
                    }
                };
                written += state_event(web, next);
            }
            WriteBehindEffect::ReportError(e) => {
                web_sys::console::warn_1(&format!("opencode-storage: state write failed, retrying: {e}").into());
            }
            WriteBehindEffect::CancelTimer | WriteBehindEffect::RejectClosed => {}
        }
    }
    written
}

enum LsOutcome<K> {
    AllOk,
    IsolatedQuota(String),
    Transient { error: String, succeeded: HashSet<K> },
}

fn write_state_isolated(web: &Rc<RefCell<Web>>, batch: &IndexMap<StateKey, StateValue>) -> LsOutcome<StateKey> {
    let mut entries: Vec<(&StateKey, &StateValue)> = batch.iter().collect();
    entries.sort_by_key(|(_, (v, _))| u8::from(v.is_some()));
    let mut succeeded = HashSet::new();
    let mut quota_err: Option<String> = None;
    let mut transient_err: Option<String> = None;
    let cache = web.borrow().cache.clone();
    for (k @ (name, key), (value, seq)) in entries {
        let ls_key = [name.as_str(), ":", key.as_str()].concat();
        match ls_set_classified(web, &ls_key, value.as_deref()) {
            Ok(()) => {
                if *seq > 0 {
                    lock_cache(&cache).clear_state_dirty(name, key, *seq);
                }
                succeeded.insert(k.clone());
            }
            Err((msg, true)) => {
                web_sys::console::warn_1(&format!("opencode-storage: skipping {ls_key} after quota error: {msg}").into());
                if quota_err.is_none() {
                    quota_err = Some(msg);
                }
            }
            Err((msg, false)) => {
                if transient_err.is_none() {
                    transient_err = Some(msg);
                }
            }
        }
    }
    if let Some(error) = transient_err {
        LsOutcome::Transient { error, succeeded }
    } else if let Some(msg) = quota_err {
        LsOutcome::IsolatedQuota(msg)
    } else {
        LsOutcome::AllOk
    }
}

pub(super) fn windows_event(web: &Rc<RefCell<Web>>, event: WriteBehindEvent<String, Option<WindowFrame>>) -> usize {
    let effects: Vec<_> = {
        let mut w = web.borrow_mut();
        let Web { seq, windows, .. } = &mut *w;
        wb::step(seq, windows, event, WINDOWS_MS).into_iter().collect()
    };
    let mut written = 0;
    for effect in effects {
        match effect {
            WriteBehindEffect::ArmTimer { attempt, delay_ms } => {
                let again = web.clone();
                later(delay_ms, move || { windows_event(&again, WriteBehindEvent::TimerFired { attempt }); });
            }
            WriteBehindEffect::WriteBatch { attempt, batch } => {
                written += batch.len();
                let mut entries: Vec<(&String, &Option<WindowFrame>)> = batch.iter().collect();
                entries.sort_by_key(|(_, f)| u8::from(f.is_some()));
                let mut succeeded = HashSet::new();
                let mut quota_err: Option<String> = None;
                let mut transient_err: Option<String> = None;
                for (id, frame) in entries {
                    let ls_key = [FRAMES, ":", id.as_str()].concat();
                    let json = frame.map(|f| f.to_json().to_string());
                    match ls_set_classified(web, &ls_key, json.as_deref()) {
                        Ok(()) => { succeeded.insert(id.clone()); }
                        Err((msg, true)) => {
                            web_sys::console::warn_1(&format!("opencode-storage: skipping {ls_key} after quota error: {msg}").into());
                            if quota_err.is_none() { quota_err = Some(msg); }
                        }
                        Err((msg, false)) => {
                            if transient_err.is_none() { transient_err = Some(msg); }
                        }
                    }
                }
                let next = if let Some(error) = transient_err {
                    crate::note_write(Some((error.clone(), false)));
                    if !succeeded.is_empty() {
                        let _ = windows_event(web, WriteBehindEvent::Drop(Box::new(move |k, _| succeeded.contains(k))));
                    }
                    WriteBehindEvent::WriteFailed { attempt, error }
                } else if let Some(msg) = quota_err {
                    crate::note_write(Some((msg, true)));
                    WriteBehindEvent::WriteSucceeded { attempt }
                } else {
                    crate::note_write(None);
                    WriteBehindEvent::WriteSucceeded { attempt }
                };
                written += windows_event(web, next);
            }
            WriteBehindEffect::ReportError(e) => {
                web_sys::console::warn_1(&format!("opencode-storage: window write failed, retrying: {e}").into());
            }
            WriteBehindEffect::CancelTimer | WriteBehindEffect::RejectClosed => {}
        }
    }
    written
}

pub(super) fn docs_event(web: &Rc<RefCell<Web>>, event: WriteBehindEvent<String, DocValue>) -> usize {
    let effects: Vec<_> = {
        let mut w = web.borrow_mut();
        let Web { seq, docs, .. } = &mut *w;
        wb::step(seq, docs, event, DOCS_MS).into_iter().collect()
    };
    let mut written = 0;
    for effect in effects {
        match effect {
            WriteBehindEffect::ArmTimer { attempt, delay_ms } => {
                let again = web.clone();
                later(delay_ms, move || { docs_event(&again, WriteBehindEvent::TimerFired { attempt }); });
            }
            WriteBehindEffect::WriteBatch { attempt, batch } => {
                written += batch.len();
                write_docs_batch(web, attempt, batch);
            }
            WriteBehindEffect::ReportError(e) => {
                web_sys::console::warn_1(&format!("opencode-storage: document write failed, retrying: {e}").into());
            }
            WriteBehindEffect::CancelTimer | WriteBehindEffect::RejectClosed => {}
        }
    }
    written
}

pub(super) fn write_docs_batch(web: &Rc<RefCell<Web>>, attempt: Attempt, batch: IndexMap<String, DocValue>) {
    {
        let mut w = web.borrow_mut();
        match &mut w.idb {
            Idb::Opening(q) => {
                q.push(QueuedIdb::Docs(attempt, batch));
                return;
            }
            Idb::Failed | Idb::Closing => {
                drop(w);
                let _ = docs_event(web, WriteBehindEvent::WriteSucceeded { attempt });
                return;
            }
            Idb::Open(_) => {}
        }
    }
    let all_keys: Vec<String> = batch.keys().cloned().collect();
    let seqs: Vec<(String, u64)> = batch.iter().filter(|(_, (_, seq))| *seq > 0).map(|(k, (_, seq))| (k.clone(), *seq)).collect();
    let entries: Vec<(String, Option<JsValue>)> = batch
        .into_iter()
        .map(|(k, (v, _))| (k, v.map(|s| JsValue::from_str(&s))))
        .collect();
    let done_web = web.clone();
    write_batch_isolated(web, "documents", entries, move |outcome| {
        let cache = done_web.borrow().cache.clone();
        match outcome {
            BatchOutcome::Committed => {
                let mut g = lock_cache(&cache);
                for (k, seq) in &seqs {
                    g.clear_doc_dirty(k, *seq);
                }
                drop(g);
                gc_event(&done_web, DraftGcEvent::DocumentsWritten { at_ms: now_ms() });
                let _ = docs_event(&done_web, WriteBehindEvent::WriteSucceeded { attempt });
                clear_draft_journal_keys(&done_web, &all_keys);
            }
            BatchOutcome::IsolatedQuota { committed } => {
                let mut g = lock_cache(&cache);
                for (k, seq) in &seqs {
                    if committed.contains(k) {
                        g.clear_doc_dirty(k, *seq);
                    }
                }
                drop(g);
                if !committed.is_empty() {
                    gc_event(&done_web, DraftGcEvent::DocumentsWritten { at_ms: now_ms() });
                }
                let committed_vec: Vec<String> = committed.into_iter().collect();
                let _ = docs_event(&done_web, WriteBehindEvent::WriteSucceeded { attempt });
                clear_draft_journal_keys(&done_web, &committed_vec);
            }
            BatchOutcome::Failed(error) => {
                let _ = docs_event(&done_web, WriteBehindEvent::WriteFailed { attempt, error });
            }
        }
    });
}

pub(super) fn previews_event(web: &Rc<RefCell<Web>>, event: WriteBehindEvent<String, TaggedValue>) -> usize {
    let effects: Vec<_> = {
        let mut w = web.borrow_mut();
        let Web { seq, previews, .. } = &mut *w;
        wb::step(seq, previews, event, PREVIEWS_MS).into_iter().collect()
    };
    let mut written = 0;
    for effect in effects {
        match effect {
            WriteBehindEffect::ArmTimer { attempt, delay_ms } => {
                let again = web.clone();
                later(delay_ms, move || { previews_event(&again, WriteBehindEvent::TimerFired { attempt }); });
            }
            WriteBehindEffect::WriteBatch { attempt, batch } => {
                written += batch.len();
                write_previews_batch(web, attempt, batch);
            }
            WriteBehindEffect::ReportError(e) => {
                web_sys::console::warn_1(&format!("opencode-storage: preview write failed, retrying: {e}").into());
            }
            WriteBehindEffect::CancelTimer | WriteBehindEffect::RejectClosed => {}
        }
    }
    written
}

pub(super) fn write_previews_batch(web: &Rc<RefCell<Web>>, attempt: Attempt, batch: IndexMap<String, TaggedValue>) {
    {
        let mut w = web.borrow_mut();
        match &mut w.idb {
            Idb::Opening(q) => {
                q.push(QueuedIdb::Previews(attempt, batch));
                return;
            }
            Idb::Failed | Idb::Closing => {
                drop(w);
                let _ = previews_event(web, WriteBehindEvent::WriteSucceeded { attempt });
                return;
            }
            Idb::Open(_) => {}
        }
    }
    let entries: Vec<(String, Option<JsValue>)> = batch
        .into_iter()
        .map(|(k, v)| (k, v.map(|(at, data)| pack_tagged(at, &data))))
        .collect();
    let done_web = web.clone();
    write_batch_isolated(web, "previews", entries, move |outcome| {
        let ev = match outcome {
            BatchOutcome::Committed | BatchOutcome::IsolatedQuota { .. } => WriteBehindEvent::WriteSucceeded { attempt },
            BatchOutcome::Failed(error) => WriteBehindEvent::WriteFailed { attempt, error },
        };
        let _ = previews_event(&done_web, ev);
    });
}

pub(super) fn caches_event(web: &Rc<RefCell<Web>>, event: WriteBehindEvent<String, TaggedValue>) -> usize {
    let effects: Vec<_> = {
        let mut w = web.borrow_mut();
        let Web { seq, caches, .. } = &mut *w;
        wb::step(seq, caches, event, CACHES_MS).into_iter().collect()
    };
    let mut written = 0;
    for effect in effects {
        match effect {
            WriteBehindEffect::ArmTimer { attempt, delay_ms } => {
                let again = web.clone();
                later(delay_ms, move || { caches_event(&again, WriteBehindEvent::TimerFired { attempt }); });
            }
            WriteBehindEffect::WriteBatch { attempt, batch } => {
                written += batch.len();
                write_caches_batch(web, attempt, batch);
            }
            WriteBehindEffect::ReportError(e) => {
                web_sys::console::warn_1(&format!("opencode-storage: cache write failed, retrying: {e}").into());
            }
            WriteBehindEffect::CancelTimer | WriteBehindEffect::RejectClosed => {}
        }
    }
    written
}

pub(super) fn write_caches_batch(web: &Rc<RefCell<Web>>, attempt: Attempt, batch: IndexMap<String, TaggedValue>) {
    {
        let mut w = web.borrow_mut();
        match &mut w.idb {
            Idb::Opening(q) => {
                q.push(QueuedIdb::Caches(attempt, batch));
                return;
            }
            Idb::Failed | Idb::Closing => {
                drop(w);
                let _ = caches_event(web, WriteBehindEvent::WriteSucceeded { attempt });
                return;
            }
            Idb::Open(_) => {}
        }
    }
    let entries: Vec<(String, Option<JsValue>)> = batch
        .into_iter()
        .map(|(k, v)| (k, v.map(|(ver, data)| pack_tagged(ver, &data))))
        .collect();
    let done_web = web.clone();
    write_batch_isolated(web, "caches", entries, move |outcome| {
        let ev = match outcome {
            BatchOutcome::Committed | BatchOutcome::IsolatedQuota { .. } => WriteBehindEvent::WriteSucceeded { attempt },
            BatchOutcome::Failed(error) => WriteBehindEvent::WriteFailed { attempt, error },
        };
        let _ = caches_event(&done_web, ev);
    });
}
