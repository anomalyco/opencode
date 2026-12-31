//! What the writer's commits apply, and how it reports on itself.

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rune_core::machine::Attempt;
use rusqlite::Connection;

use super::{Batch, stats};
use crate::cache::Cache;
use crate::native::sql;
use crate::Cmd;
use crate::machine::draft_gc::BLOB_GRACE_MS;
use crate::machine::write_behind::WriteBehindEvent;

/// One batch's rows. Documents' long strings become chunks here (never on the caller's thread);
/// a chunk this run touched within half the grace period isn't touched again. Returns `true` when
/// any search-indexed entity (draft or session copy) actually changed on disk.
pub(super) fn apply(tx: &Connection, batch: &Batch, now: i64, touched: &HashMap<String, i64>, fresh: &mut Vec<String>) -> rusqlite::Result<bool> {
    let mut search_dirty = false;
    match batch {
        Batch::State(_, rows) => {
            for ((name, key), (value, _)) in rows {
                let before = tx.total_changes();
                sql::put_state(tx, name, key, value.as_deref(), now)?;
                if tx.total_changes() != before {
                    stats::record_state(name.len() + key.len() + value.as_deref().map_or(0, str::len));
                    if name == crate::native::search::meta::NAMESPACE {
                        crate::native::search::meta::sync_rows(tx, key, value.as_deref())?;
                    }
                }
            }
        }
        Batch::Windows(_, rows) => {
            for (id, frame) in rows {
                let before = tx.total_changes();
                sql::put_window(tx, id, frame.as_ref(), now)?;
                if tx.total_changes() != before {
                    stats::record_window(id.len() + usize::from(frame.is_some()) * 36);
                }
            }
        }
        Batch::Docs(_, rows) => {
            for (key, (value, rev, _)) in rows {
                let (changed, doc_bytes) = match value {
                    None => (sql::put_document(tx, key, None)?, key.len()),
                    Some(text) => {
                        let stored = sql::encode_text_with(text, &mut |id, data| {
                            if touched.get(id).is_some_and(|t| now - t < BLOB_GRACE_MS / 2) {
                                return Ok(());
                            }
                            if sql::insert_blob(tx, id, data, now)? {
                                stats::record_blob(data.len());
                            } else {
                                sql::touch_blob(tx, id, now)?;
                                stats::record_blob(0);
                            }
                            fresh.push(id.to_owned());
                            Ok(())
                        })?;
                        let len = key.len() + stored.len();
                        (sql::put_document(tx, key, Some(&stored))?, len)
                    }
                };
                if changed {
                    stats::record_doc(doc_bytes);
                }
                // Write `draft_rev` after `put_document` inside the same transaction so a rev row
                // never outruns its document. Always advance `draft_rev` when `*rev > 0` (even on
                // an A -> B -> A revert within `DOCS_MS` where `document.value` matches) so an
                // older mmap page cannot resurrect over the reverted text after a power cut;
                // `put_rev`'s `WHERE excluded.rev > draft_rev.rev` still skips redundant writes.
                if *rev > 0 && crate::native::journal::put_rev(tx, key, *rev)? {
                    stats::record_draft_rev();
                }
                if changed && crate::native::search::index::draft(tx, key, now)? {
                    search_dirty = true;
                }
            }
        }
        Batch::Previews(_, rows) => {
            for ((server, session), value) in rows {
                let (changed, bytes) = match value {
                    Some((at, data)) => (
                        tx.prepare_cached("INSERT INTO session_preview (server, session, updated_at, data) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (server, session) DO UPDATE SET updated_at = excluded.updated_at, data = excluded.data WHERE session_preview.data != excluded.data")?
                            .execute(rusqlite::params![server, session, at, &**data])?,
                        server.len() + session.len() + data.len(),
                    ),
                    None => (
                        tx.prepare_cached("DELETE FROM session_preview WHERE server = ?1 AND session = ?2")?.execute([server, session])?,
                        server.len() + session.len(),
                    ),
                };
                if changed > 0 {
                    stats::record_preview(bytes);
                }
            }
        }
        Batch::Caches(_, rows) => {
            for (key, value) in rows {
                let (changed, bytes) = match value {
                    Some((version, data)) => (
                        tx.prepare_cached("INSERT INTO cache (key, version, data, touched_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (key) DO UPDATE SET version = excluded.version, data = excluded.data, touched_at = excluded.touched_at WHERE cache.version != excluded.version OR cache.data != excluded.data")?
                            .execute(rusqlite::params![key, version, &**data, now])?,
                        key.len() + data.len(),
                    ),
                    None => (
                        tx.prepare_cached("DELETE FROM cache WHERE key = ?1")?.execute([key])?,
                        key.len(),
                    ),
                };
                if changed > 0 {
                    stats::record_cache(key, bytes);
                    if key.starts_with("rune.copy\n") {
                        crate::native::search::index::mark(tx, key, now)?;
                        search_dirty = true;
                    }
                }
            }
        }
    }
    Ok(search_dirty)
}

/// How a batch's write went, as its machine's event.
pub(super) fn settled<K, V>(attempt: Attempt, error: &Option<String>) -> WriteBehindEvent<K, V> {
    match error {
        None => WriteBehindEvent::WriteSucceeded { attempt },
        Some(e) => WriteBehindEvent::WriteFailed { attempt, error: e.clone() },
    }
}

/// A storage-thread step that held the writer (and so every write and a quit behind it) for long:
/// said on stderr, with what it was.
pub(super) fn slow(what: &str, since: Instant) {
    let us = since.elapsed().as_micros();
    if us >= 250_000 {
        writeln!(std::io::stderr(), "opencode-storage: {what} took {us} us on the storage thread").ok();
    }
}

pub(super) fn cmd_name(cmd: &Cmd) -> &'static str {
    match cmd {
        Cmd::State { .. } => "a state row",
        Cmd::ClearState { .. } => "clearing a namespace",
        Cmd::GetState { .. } => "reading a state row",
        Cmd::ClaimState { .. } => "claiming a state row",
        Cmd::ReleaseStateClaim { .. } => "releasing a state claim",
        Cmd::Doc { .. } => "a document",
        Cmd::Blob { .. } => "a blob",
        Cmd::Window { .. } => "a window frame",
        Cmd::PluginRecord { .. } => "a plugin record",
        Cmd::Outbox { .. } => "an outbox change",
        Cmd::LoadState { .. } => "loading namespaces",
        Cmd::LoadDocs { .. } => "loading documents",
        Cmd::LoadOutbox { .. } => "loading the outbox",
        Cmd::GetBlob { .. } => "reading a blob",
        Cmd::Preview { .. } => "a session preview",
        Cmd::GetPreview { .. } => "reading a session preview",
        Cmd::Cache { .. } => "a cache row",
        Cmd::GetCache { .. } => "reading a cache row",
        Cmd::CommitSoon => "a kill-safe commit request",
        Cmd::ShrinkMemory => "releasing SQLite page cache memory",
    }
}

/// Clears dirty-write pins in `cache` for documents and lazy plugin state rows whose latest
/// generation landed in `batches`, leaving any row superseded by a newer concurrent write pinned.
pub(super) fn clear_committed_dirty(cache: &Mutex<Cache>, batches: &[Batch]) {
    let mut doc_gens: Vec<(&str, u64)> = Vec::new();
    let mut state_gens: Vec<(&str, &str, u64)> = Vec::new();
    for batch in batches {
        match batch {
            Batch::Docs(_, rows) => {
                for (key, (_, _, seq)) in rows {
                    if *seq > 0 {
                        doc_gens.push((key.as_str(), *seq));
                    }
                }
            }
            Batch::State(_, rows) => {
                for ((name, key), (_, seq)) in rows {
                    if *seq > 0 {
                        state_gens.push((name.as_str(), key.as_str(), *seq));
                    }
                }
            }
            _ => {}
        }
    }
    if doc_gens.is_empty() && state_gens.is_empty() {
        return;
    }
    let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for (key, seq) in doc_gens {
        guard.clear_doc_dirty(key, seq);
    }
    for (name, key, seq) in state_gens {
        guard.clear_state_dirty(name, key, seq);
    }
}

/// Hydrates lazy namespaces from SQLite while pinning lazy plugin namespaces against concurrent
/// `trim_cold` until `done` runs (and keeping initial loads resident until `items()` consumes them).
pub(super) fn load_state(
    cache: &Mutex<Cache>,
    names: Vec<String>,
    done: Option<crate::Loaded>,
    mut read: impl FnMut(&str) -> rusqlite::Result<BTreeMap<String, Arc<str>>>,
) {
    use crate::cache::PostLoadGuard;
    let mut pinned = Vec::new();
    let has_done = done.is_some();
    for name in names {
        let needs = {
            let guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.needs_load(&name)
        };
        if !needs {
            let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.loading_state.remove(&name);
            if has_done && crate::is_lazy_plugin_namespace(&name) {
                guard.pin_state_load(&name, PostLoadGuard::None);
                pinned.push(name);
            }
            continue;
        }
        match read(&name) {
            Ok(rows) => {
                let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let initial = guard.hydrate(&name, rows);
                guard.loading_state.remove(&name);
                if crate::is_lazy_plugin_namespace(&name) {
                    let after = if initial { PostLoadGuard::AwaitingItems } else { PostLoadGuard::JustLoaded };
                    guard.pin_state_load(&name, after);
                    pinned.push(name);
                }
            }
            Err(_) => {
                let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.loading_state.remove(&name);
            }
        }
    }
    if let Some(done) = done {
        done();
    }
    if !pinned.is_empty() {
        let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for name in &pinned {
            guard.finish_state_load(name);
        }
    }
}

/// Hydrates `keys` from SQLite while pinning them against concurrent `trim_cold` until `done` runs.
pub(super) fn load_docs(
    cache: &Mutex<Cache>,
    keys: Vec<String>,
    done: Option<crate::Loaded>,
    mut read: impl FnMut(&str) -> rusqlite::Result<Option<String>>,
) {
    let mut pinned = Vec::new();
    for key in keys {
        let is_stored = {
            let guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            matches!(guard.docs.get(&key), Some(crate::cache::Doc::Stored))
        };
        if !is_stored {
            continue;
        }
        if let Ok(Some(text)) = read(&key) {
            let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // A write since the request already put the newer text in memory.
            if matches!(guard.docs.get(&key), Some(crate::cache::Doc::Stored)) {
                guard.pin_doc_load(&key);
                guard.docs.insert(key.clone(), crate::cache::Doc::Present(text.into()));
                pinned.push(key);
            }
        }
    }
    if let Some(done) = done {
        done();
    }
    if !pinned.is_empty() {
        let mut guard = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for key in &pinned {
            guard.finish_doc_load(key);
        }
    }
}

/// Releases SQLite's idle page-cache memory and refreshes the non-blocking page-cache estimate.
pub(super) fn shrink_memory(conn: &Connection, sqlite_bytes: &std::sync::atomic::AtomicUsize) {
    conn.release_memory().ok();
    conn.execute_batch("PRAGMA shrink_memory").ok();
    sqlite_bytes.store(query_sqlite_memory_estimate(conn), std::sync::atomic::Ordering::Relaxed);
}

/// Safe pragma-based estimate of SQLite's resident page-cache footprint (zero `unsafe`): bounded
/// by `min(page_count * page_size, cache_size_bytes)`.
pub(super) fn query_sqlite_memory_estimate(conn: &Connection) -> usize {
    let page_size: i64 = conn.pragma_query_value(None, "page_size", |r| r.get(0)).unwrap_or(0);
    let page_count: i64 = conn.pragma_query_value(None, "page_count", |r| r.get(0)).unwrap_or(0);
    let cache_size: i64 = conn.pragma_query_value(None, "cache_size", |r| r.get(0)).unwrap_or(0);
    let ps = u64::try_from(page_size.max(0)).unwrap_or(0);
    let pc = u64::try_from(page_count.max(0)).unwrap_or(0);
    let db_bytes = ps.saturating_mul(pc);
    let cache_cap = if cache_size < 0 {
        u64::try_from(cache_size.saturating_neg()).unwrap_or(0).saturating_mul(1024)
    } else {
        u64::try_from(cache_size).unwrap_or(0).saturating_mul(ps)
    };
    usize::try_from(db_bytes.min(cache_cap)).unwrap_or(usize::MAX)
}

/// Whether `e` signals an out-of-space failure: SQLite's own `SQLITE_FULL`, or the OS reporting
/// no space left (Windows `ERROR_DISK_FULL` / `ERROR_HANDLE_DISK_FULL`, POSIX `ENOSPC`) under an
/// I/O error.
pub(super) fn is_disk_full(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::DiskFull)
        || {
            let lower = e.to_string().to_lowercase();
            lower.contains("disk is full")
                || lower.contains("not enough space")
                || lower.contains("no space left")
                || lower.contains("os error 112")
                || lower.contains("os error 39")
        }
}

/// A write's outcome for `write_trouble`.
pub(super) fn note<T>(result: &rusqlite::Result<T>) {
    crate::note_write(result.as_ref().err().map(|e| (e.to_string(), is_disk_full(e))));
}
