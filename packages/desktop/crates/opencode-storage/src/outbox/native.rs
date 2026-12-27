//! The outbox's statements, run on the storage thread (`native::writer`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};

use super::{OutboxEntry, OutboxOp, OutboxRead, Written};
use crate::native::sql;

/// An outbox request with its builder run: what to commit (with its blobs and the documents it
/// clears), or what to read.
pub(crate) enum Prepared {
    Write(Box<Written>, Vec<(String, Arc<[u8]>)>, Vec<(String, u64)>),
    Read { server: String, adopt: Vec<String>, done: OutboxRead },
}

/// Runs a put's builder here, off the caller's thread.
pub(crate) fn prepare(op: OutboxOp) -> Prepared {
    match op {
        OutboxOp::Put(build) => {
            rune_core::marks::mark("outbox.taken");
            let put = build();
            rune_core::marks::mark("outbox.built");
            Prepared::Write(Box::new(Written::Put(put.row)), put.blobs, put.clear_documents)
        }
        OutboxOp::Update { server, id, update } => Prepared::Write(Box::new(Written::Update { server, id, update }), Vec::new(), Vec::new()),
        OutboxOp::Delete { server, id } => Prepared::Write(Box::new(Written::Delete { server, id }), Vec::new(), Vec::new()),
        OutboxOp::Read { server, adopt, done } => Prepared::Read { server, adopt, done },
    }
}

/// Whether deleting `(server, id)` may use an unsynced commit. Strictly limited to terminal
/// states (`Accepted`, already acknowledged, and `Failed`, which never auto-sends on reopen).
/// `Waiting`, `Sending`, `Unconfirmed`, missing rows, unknown states, and read errors stay on
/// Tier-0 `synchronous = FULL`.
pub(crate) fn delete_can_be_unsynced(c: &Connection, server: &str, id: &str) -> bool {
    let state: Option<String> = c
        .prepare_cached("SELECT state FROM outbox WHERE server = ?1 AND id = ?2")
        .and_then(|mut s| s.query_row([server, id], |r| r.get(0)).optional())
        .ok()
        .flatten();
    matches!(state.as_deref(), Some("Accepted" | "Failed"))
}

/// Logical bytes and side-table updates committed by [`write`], for write-budget counters.
#[derive(Default)]
pub(crate) struct WriteCounts {
    pub(crate) outbox_bytes: Option<usize>,
    pub(crate) blobs: usize,
    pub(crate) blob_bytes: usize,
    pub(crate) revs: usize,
}

/// Commits a write inside the caller's transaction. A blob already stored (a draft held the
/// same image) isn't written again; an update of a row that isn't there is an error.
pub(crate) fn write(c: &Connection, w: &Written, blobs: &[(String, Arc<[u8]>)], clear: &[(String, u64)], now_ms: i64) -> rusqlite::Result<WriteCounts> {
    let mut counts = WriteCounts::default();
    match w {
        Written::Put(row) => {
            crate::native::search::index::outbox(c, &row.server, &row.id, now_ms)?;
            rune_core::marks::mark("outbox.sql");
            for (key, rev) in clear {
                sql::put_document(c, key, None)?;
                crate::native::search::index::draft(c, key, now_ms)?;
                if *rev > 0 && crate::native::journal::put_rev(c, key, *rev)? {
                    counts.revs += 1;
                }
            }
            for (id, data) in blobs {
                // `rusqlite` binds `&[u8]` with `SQLITE_TRANSIENT`, so the cached PK probe avoids copying already-stored draft blobs inside `BEGIN IMMEDIATE`.
                if !blob_stored(c, id)? && sql::insert_blob(c, id, data, now_ms)? {
                    counts.blobs += 1;
                    counts.blob_bytes += data.len();
                }
            }
            if sql::put_outbox(c, row, now_ms, true)? {
                counts.outbox_bytes = Some(
                    row.server.len()
                        + row.id.len()
                        + row.session.len()
                        + row.state.len()
                        + row.operation_json.len()
                        + row.draft_json.len()
                        + row.prompt_json.as_ref().map_or(0, String::len)
                        + row.paths_json.len()
                        + row.why.len()
                        + row.after_check.as_ref().map_or(0, String::len)
                        + row.legacy_json.as_ref().map_or(0, String::len),
                );
            }
            rune_core::marks::mark("outbox.sql.done");
            Ok(counts)
        }
        Written::Update { server, id, update } => {
            let n = c
                .prepare_cached(
                    "UPDATE outbox SET state = ?3, why = ?4, after_check = ?5, restored = ?6, operation_json = ?7, updated_at = ?8 \
                     WHERE server = ?1 AND id = ?2 \
                       AND (state IS NOT ?3 OR why IS NOT ?4 OR after_check IS NOT ?5 OR restored IS NOT ?6 OR operation_json IS NOT ?7)",
                )?
                .execute(params![server, id, update.state, update.why, update.after_check, update.restored, update.operation_json, now_ms])?;
            if n == 0 {
                if !c.prepare_cached("SELECT 1 FROM outbox WHERE server = ?1 AND id = ?2")?.exists([server, id])? {
                    return Err(rusqlite::Error::QueryReturnedNoRows);
                }
                return Ok(counts);
            }
            counts.outbox_bytes = Some(
                update.state.len()
                    + update.why.len()
                    + update.after_check.as_ref().map_or(0, String::len)
                    + update.operation_json.len(),
            );
            Ok(counts)
        }
        Written::Delete { server, id } => {
            crate::native::search::index::outbox(c, server, id, now_ms)?;
            let before = c.total_changes();
            sql::delete_outbox(c, server, id)?;
            if c.total_changes() != before {
                counts.outbox_bytes = Some(server.len() + id.len());
            }
            Ok(counts)
        }
    }
}

fn blob_stored(c: &Connection, id: &str) -> rusqlite::Result<bool> {
    c.prepare_cached("SELECT 1 FROM blob WHERE id = ?1")?.exists([id])
}

/// Whether rows wait under any of the `adopt` names.
pub(crate) fn has_adoptees(c: &Connection, adopt: &[String]) -> rusqlite::Result<bool> {
    for name in adopt {
        if c.prepare_cached("SELECT 1 FROM outbox WHERE server = ?1")?.exists([name])? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Rows kept under the `adopt` names become `server`'s; one it holds already keeps its own.
pub(crate) fn adopt(c: &Connection, server: &str, adopt: &[String], now_ms: i64) -> rusqlite::Result<()> {
    for name in adopt {
        let rows = sql::read_outbox_server(c, name)?;
        for mut row in rows {
            server.clone_into(&mut row.server);
            sql::put_outbox(c, &row, now_ms, false)?;
        }
        c.prepare_cached("DELETE FROM outbox WHERE server = ?1")?.execute([name])?;
    }
    Ok(())
}

/// Server `server`'s rows, oldest first, with the bytes of every blob they name.
pub(crate) fn read(c: &Connection, server: &str) -> rusqlite::Result<Vec<OutboxEntry>> {
    let rows = sql::read_outbox_server(c, server)?;
    let mut out = Vec::with_capacity(rows.len());
    let mut loaded: HashMap<String, Arc<[u8]>> = HashMap::new();
    for row in rows {
        let prompt = row
            .prompt_json
            .as_deref()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok());
        let mut blobs = Vec::new();
        {
            let mut seen: HashSet<&str> = HashSet::with_capacity(row.attachments.len());
            let prompt_ids = prompt
                .as_ref()
                .and_then(|p| p["files"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|f| f["uri"].as_str()?.strip_prefix("blob:"));
            for id in row
                .attachments
                .iter()
                .filter_map(|a| a.blob.as_deref())
                .chain(prompt_ids)
            {
                if !seen.insert(id) {
                    continue;
                }
                let data = if let Some(d) = loaded.get(id) {
                    d.clone()
                } else if let Some(bytes) = sql::read_blob(c, id)? {
                    let d = Arc::<[u8]>::from(bytes);
                    loaded.insert(id.to_owned(), d.clone());
                    d
                } else {
                    continue;
                };
                blobs.push((id.to_owned(), data));
            }
        }
        out.push(OutboxEntry { row, blobs });
    }
    Ok(out)
}
