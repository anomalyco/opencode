//! What the writer's commits apply, and how it reports on itself.

use std::collections::HashMap;
use std::time::Instant;

use rune_core::machine::Attempt;
use rusqlite::Connection;

use super::{Batch, stats};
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
            for ((name, key), value) in rows {
                let before = tx.total_changes();
                sql::put_state(tx, name, key, value.as_deref(), now)?;
                if tx.total_changes() != before {
                    stats::record_state(name.len() + key.len() + value.as_deref().map_or(0, str::len));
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
            for (key, (value, rev)) in rows {
                let (changed, doc_bytes) = match value {
                    None => (sql::put_document(tx, key, None)?, key.len()),
                    Some(text) => {
                        let (stored, chunks) = sql::encode_text(text);
                        for (id, data) in &chunks {
                            if touched.get(id).is_some_and(|t| now - t < BLOB_GRACE_MS / 2) {
                                continue;
                            }
                            if sql::insert_blob(tx, id, data, now)? {
                                stats::record_blob(data.len());
                            } else {
                                sql::touch_blob(tx, id, now)?;
                                stats::record_blob(0);
                            }
                            fresh.push(id.clone());
                        }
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
        eprintln!("opencode-storage: {what} took {us} us on the storage thread");
    }
}

pub(super) fn cmd_name(cmd: &Cmd) -> &'static str {
    match cmd {
        Cmd::State { .. } => "a state row",
        Cmd::ClearState { .. } => "clearing a namespace",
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
    }
}

/// A write's outcome for `write_trouble`: SQLite's own `SQLITE_FULL`, or the OS saying the disk
/// has no space (Windows' ERROR_DISK_FULL / ERROR_HANDLE_DISK_FULL, ENOSPC) under an I/O error.
pub(super) fn note<T>(result: &rusqlite::Result<T>) {
    crate::note_write(result.as_ref().err().map(|e| {
        let why = e.to_string();
        let lower = why.to_lowercase();
        let full = matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::DiskFull)
            || lower.contains("disk is full")
            || lower.contains("not enough space")
            || lower.contains("no space left")
            || lower.contains("os error 112")
            || lower.contains("os error 39");
        (why, full)
    }));
}
