//! Statements shared by the boot read, the writer and the importer.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};

use crate::model::{OutboxAttachment, OutboxRow, WindowFrame};

/// Keeps `-wal` and `-shm` on disk when the last connection closes, so no launch deletes and
/// creates them again (each a new-file scan for antivirus on Windows).
#[allow(unsafe_code)]
pub fn persist_wal(conn: &Connection) {
    let mut on: std::ffi::c_int = 1;
    // SAFETY: `handle` is this live connection's `sqlite3*`; "main" is NUL-terminated; the
    // PERSIST_WAL op reads and writes one `int` through the pointer.
    unsafe {
        rusqlite::ffi::sqlite3_file_control(conn.handle(), c"main".as_ptr(), rusqlite::ffi::SQLITE_FCNTL_PERSIST_WAL, (&raw mut on).cast());
    }
}

/// A stored document's text with its chunks put back. Text without chunk refs comes back
/// byte for byte.
pub fn read_document(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    let Some(stored) = conn.prepare_cached("SELECT value FROM document WHERE key = ?1")?.query_row([key], |r| r.get::<_, String>(0)).optional()? else { return Ok(None) };
    Ok(Some(decode_text(conn, stored)))
}

pub fn decode_text(conn: &Connection, stored: String) -> String {
    if !stored.contains("\"kind\":\"text\"") {
        return stored;
    }
    let stored_len = stored.len();
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&stored) else { return stored };
    drop(stored);
    if let Some(text) = decode_to_string(conn, &value, stored_len) {
        return text;
    }
    let mut chunk = |id: &str| read_blob(conn, id).ok().flatten().and_then(|b| String::from_utf8(b).ok());
    crate::chunk::decode_in_place(&mut value, &mut chunk);
    value.to_string()
}

/// Cap speculative output pre-reservation before per-chunk UTF-8 validation so repeated references
/// to large invalid blobs cannot trigger huge allocations; valid larger documents grow normally.
const MAX_DECODE_PREALLOC: usize = 16 * 1024 * 1024;

fn decode_to_string(conn: &Connection, value: &serde_json::Value, stored_len: usize) -> Option<String> {
    let mut cap = stored_len.min(MAX_DECODE_PREALLOC);
    estimate_chunk_bytes(conn, value, &mut cap);
    let mut out = Vec::new();
    out.try_reserve_exact(cap).ok();
    write_decoded_json(conn, value, &mut out).ok()?;
    String::from_utf8(out).ok()
}

fn estimate_chunk_bytes(conn: &Connection, value: &serde_json::Value, total: &mut usize) {
    if *total >= MAX_DECODE_PREALLOC {
        return;
    }
    if let Some(ids) = crate::chunk::text_chunk_array(value) {
        if let Ok(mut stmt) = conn.prepare_cached("SELECT length(data) FROM blob WHERE id = ?1") {
            for id in ids.iter().filter_map(serde_json::Value::as_str) {
                if let Ok(Some(len)) = stmt.query_row([id], |r| r.get::<_, i64>(0)).optional()
                    && let Ok(n) = usize::try_from(len)
                {
                    *total = total.saturating_add(n).min(MAX_DECODE_PREALLOC);
                    if *total >= MAX_DECODE_PREALLOC {
                        return;
                    }
                }
            }
        }
        return;
    }
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                estimate_chunk_bytes(conn, item, total);
                if *total >= MAX_DECODE_PREALLOC {
                    return;
                }
            }
        }
        serde_json::Value::Object(map) => {
            for v in map.values() {
                estimate_chunk_bytes(conn, v, total);
                if *total >= MAX_DECODE_PREALLOC {
                    return;
                }
            }
        }
        _ => {}
    }
}

fn write_decoded_json(conn: &Connection, value: &serde_json::Value, out: &mut Vec<u8>) -> serde_json::Result<()> {
    if let Some(ids) = crate::chunk::text_chunk_array(value) {
        out.push(b'"');
        if let Ok(mut stmt) = conn.prepare_cached("SELECT data FROM blob WHERE id = ?1") {
            for id in ids.iter().filter_map(serde_json::Value::as_str) {
                drop(stmt.query_row([id], |r| {
                    let bytes = r.get_ref(0)?.as_blob()?;
                    if let Ok(s) = std::str::from_utf8(bytes) {
                        write_json_str_body(out, s);
                    }
                    Ok(())
                }));
            }
        }
        out.push(b'"');
        return Ok(());
    }
    match value {
        serde_json::Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_decoded_json(conn, item, out)?;
            }
            out.push(b']');
            Ok(())
        }
        serde_json::Value::Object(map) => {
            out.push(b'{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                out.push(b'"');
                write_json_str_body(out, k);
                out.push(b'"');
                out.push(b':');
                write_decoded_json(conn, v, out)?;
            }
            out.push(b'}');
            Ok(())
        }
        other => serde_json::to_writer(out, other),
    }
}

fn write_json_str_body(out: &mut Vec<u8>, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc: &[u8] = match b {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            0x08 => b"\\b",
            0x0c => b"\\f",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\t' => b"\\t",
            0x00..=0x1f => {
                out.extend_from_slice(&bytes[start..i]);
                out.extend_from_slice(&[b'\\', b'u', b'0', b'0', HEX[usize::from(b >> 4)], HEX[usize::from(b & 15)]]);
                start = i + 1;
                continue;
            }
            _ => continue,
        };
        out.extend_from_slice(&bytes[start..i]);
        out.extend_from_slice(esc);
        start = i + 1;
    }
    out.extend_from_slice(&bytes[start..]);
}

fn parse_chunkable(text: &str) -> Option<serde_json::Value> {
    if text.len() < crate::chunk::TEXT_THRESHOLD
        || !(text.starts_with('{') || text.starts_with('['))
        || !may_have_long_json_string(text, crate::chunk::TEXT_THRESHOLD)
    {
        return None;
    }
    serde_json::from_str(text).ok()
}

/// `text` as stored: JSON whose long strings became chunks (returned for `blob`), or the text
/// as it is.
pub fn encode_text(text: &str) -> (String, Vec<(String, Vec<u8>)>) {
    let mut chunks = Vec::new();
    let Some(mut value) = parse_chunkable(text) else { return (text.to_owned(), chunks) };
    if !crate::chunk::encode_in_place(&mut value, &mut chunks) {
        drop(value);
        return (text.to_owned(), chunks);
    }
    (value.to_string(), chunks)
}

/// Like [`encode_text`], returning `Cow::Borrowed(text)` when nothing is chunked and streaming
/// each distinct chunk slice directly to `on_chunk` without allocating intermediate `Vec<u8>`
/// buffers or cloning the parsed JSON tree.
pub fn encode_text_with<'a>(
    text: &'a str,
    on_chunk: &mut impl FnMut(&str, &[u8]) -> rusqlite::Result<()>,
) -> rusqlite::Result<Cow<'a, str>> {
    let Some(mut value) = parse_chunkable(text) else { return Ok(Cow::Borrowed(text)) };
    if !crate::chunk::try_encode_in_place(&mut value, on_chunk)? {
        return Ok(Cow::Borrowed(text));
    }
    Ok(Cow::Owned(value.to_string()))
}

/// Conservative zero-allocation pre-scan for [`encode_text`]: returns `true` only when `text`
/// contains a closed JSON string literal whose raw span between quotes is at least `min_bytes`.
/// Every decoded UTF-16 code unit occupies at least one raw byte in valid UTF-8 JSON (1-3 bytes
/// unescaped for BMP, 4 bytes for a 2-unit surrogate pair, 2-6 bytes escaped, 12 bytes for an
/// escaped surrogate pair), and `"` / `\` never appear inside multi-byte UTF-8 sequences, so
/// `false` guarantees `crate::chunk::encode` emits no chunks.
fn may_have_long_json_string(text: &str, min_bytes: usize) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }
        let start = i + 1;
        i = start;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => i += 2,
                b'"' => {
                    if i - start >= min_bytes {
                        return true;
                    }
                    i += 1;
                    break;
                }
                _ => i += 1,
            }
        }
    }
    false
}

pub fn read_blob(conn: &Connection, id: &str) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.prepare_cached("SELECT data FROM blob WHERE id = ?1")?.query_row([id], |r| r.get(0)).optional()
}

/// Stores a blob once; an existing one keeps its bytes. True when it was new.
pub fn insert_blob(conn: &Connection, id: &str, data: &[u8], now_ms: i64) -> rusqlite::Result<bool> {
    Ok(conn.prepare_cached("INSERT INTO blob (id, data, touched_at) VALUES (?1, ?2, ?3) ON CONFLICT (id) DO NOTHING")?.execute(params![id, data, now_ms])? > 0)
}

pub fn touch_blob(conn: &Connection, id: &str, now_ms: i64) -> rusqlite::Result<()> {
    conn.prepare_cached("UPDATE blob SET touched_at = ?2 WHERE id = ?1")?.execute(params![id, now_ms]).map(drop)
}

pub fn put_state(conn: &Connection, name: &str, key: &str, value: Option<&str>, now_ms: i64) -> rusqlite::Result<()> {
    match value {
        Some(v) => conn
            .prepare_cached("INSERT INTO state (name, key, value, updated_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (name, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at WHERE state.value != excluded.value")?
            .execute(params![name, key, v, now_ms])
            .map(drop),
        None => conn.prepare_cached("DELETE FROM state WHERE name = ?1 AND key = ?2")?.execute(params![name, key]).map(drop),
    }
}

pub fn read_namespace(conn: &Connection, name: &str) -> rusqlite::Result<BTreeMap<String, Arc<str>>> {
    let mut stmt = conn.prepare_cached("SELECT key, value FROM state WHERE name = ?1")?;
    let rows = stmt.query_map([name], |r| Ok((r.get::<_, String>(0)?, Arc::<str>::from(r.get::<_, String>(1)?))))?;
    rows.collect()
}

pub fn read_state_row(conn: &Connection, name: &str, key: &str) -> rusqlite::Result<Option<Arc<str>>> {
    conn.prepare_cached("SELECT value FROM state WHERE name = ?1 AND key = ?2")?
        .query_row([name, key], |r| r.get::<_, String>(0).map(Arc::<str>::from))
        .optional()
}

/// Atomic SQLite compare-and-set on `state(name, key)` inside an active `BEGIN IMMEDIATE`
/// transaction: reads the committed row, checks `can_claim`, and performs an explicit conditional
/// write (`INSERT OR IGNORE` when absent, `UPDATE ... WHERE value = ?` when replacing), winning
/// only when SQLite reports `changes == 1`.
pub fn claim_state_cas(
    tx: &Connection,
    name: &str,
    key: &str,
    value: &str,
    now_ms: i64,
    can_claim: impl FnOnce(Option<&str>) -> bool,
) -> rusqlite::Result<crate::StateClaim> {
    let existing = read_state_row(tx, name, key)?;
    if !can_claim(existing.as_deref()) {
        return Ok(crate::StateClaim::Rejected(existing));
    }
    let changed = match existing.as_deref() {
        None => tx
            .prepare_cached(
                "INSERT OR IGNORE INTO state (name, key, value, updated_at) VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![name, key, value, now_ms])?,
        Some(prev) => tx
            .prepare_cached(
                "UPDATE state SET value = ?3, updated_at = ?4 WHERE name = ?1 AND key = ?2 AND value = ?5",
            )?
            .execute(params![name, key, value, now_ms, prev])?,
    };
    if changed == 1 {
        Ok(crate::StateClaim::Claimed)
    } else {
        Ok(crate::StateClaim::Rejected(read_state_row(tx, name, key)?))
    }
}

/// Atomically deletes `state(name, key)` inside an active `BEGIN IMMEDIATE` transaction only
/// when its committed `value` still matches `expected`. Returns `true` iff `changes == 1`.
pub fn release_state_claim_cas(
    tx: &Connection,
    name: &str,
    key: &str,
    expected: &str,
) -> rusqlite::Result<bool> {
    let changed = tx
        .prepare_cached("DELETE FROM state WHERE name = ?1 AND key = ?2 AND value = ?3")?
        .execute(params![name, key, expected])?;
    Ok(changed == 1)
}

pub fn put_document(conn: &Connection, key: &str, value: Option<&str>) -> rusqlite::Result<bool> {
    let changed = match value {
        Some(v) => conn
            .prepare_cached("INSERT INTO document (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value WHERE document.value != excluded.value")?
            .execute(params![key, v])?,
        None => conn.prepare_cached("DELETE FROM document WHERE key = ?1")?.execute([key])?,
    };
    Ok(changed > 0)
}

pub fn put_window(conn: &Connection, id: &str, frame: Option<&WindowFrame>, now_ms: i64) -> rusqlite::Result<()> {
    let Some(f) = frame else {
        return conn.prepare_cached("DELETE FROM window_state WHERE id = ?1")?.execute([id]).map(drop);
    };
    let d = f.display;
    conn.prepare_cached(
        "INSERT INTO window_state (id, x, y, width, height, maximized, full_screen, display_x, display_y, display_w, display_h, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) ON CONFLICT (id) DO UPDATE SET x = excluded.x, y = excluded.y, width = excluded.width, \
         height = excluded.height, maximized = excluded.maximized, full_screen = excluded.full_screen, display_x = excluded.display_x, \
         display_y = excluded.display_y, display_w = excluded.display_w, display_h = excluded.display_h, updated_at = excluded.updated_at \
         WHERE window_state.x IS NOT excluded.x OR window_state.y IS NOT excluded.y OR window_state.width IS NOT excluded.width \
            OR window_state.height IS NOT excluded.height OR window_state.maximized IS NOT excluded.maximized \
            OR window_state.full_screen IS NOT excluded.full_screen OR window_state.display_x IS NOT excluded.display_x \
            OR window_state.display_y IS NOT excluded.display_y OR window_state.display_w IS NOT excluded.display_w \
            OR window_state.display_h IS NOT excluded.display_h",
    )?
    .execute(params![id, f.x, f.y, f.width, f.height, f.maximized, f.full_screen, d.map(|d| d[0]), d.map(|d| d[1]), d.map(|d| d[2]), d.map(|d| d[3]), now_ms])
    .map(drop)
}

macro_rules! outbox_columns {
    () => {
        "server, id, seq, session, state, operation_json, draft_json, prompt_json, attachment_blobs_json, paths_json, inbox, why, after_check, restored, durable, legacy_json"
    };
}

const PUT_OUTBOX_UPSERT_SQL: &str = concat!(
    "INSERT INTO outbox (",
    outbox_columns!(),
    ", updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17) ON CONFLICT (server, id) \
     DO UPDATE SET seq = excluded.seq, session = excluded.session, state = excluded.state, operation_json = excluded.operation_json, \
     draft_json = excluded.draft_json, prompt_json = excluded.prompt_json, attachment_blobs_json = excluded.attachment_blobs_json, \
     paths_json = excluded.paths_json, inbox = excluded.inbox, why = excluded.why, after_check = excluded.after_check, \
     restored = excluded.restored, durable = excluded.durable, legacy_json = excluded.legacy_json, updated_at = excluded.updated_at \
     WHERE outbox.seq IS NOT excluded.seq OR outbox.session IS NOT excluded.session OR outbox.state IS NOT excluded.state \
        OR outbox.operation_json IS NOT excluded.operation_json OR outbox.draft_json IS NOT excluded.draft_json \
        OR outbox.prompt_json IS NOT excluded.prompt_json OR outbox.attachment_blobs_json IS NOT excluded.attachment_blobs_json \
        OR outbox.paths_json IS NOT excluded.paths_json OR outbox.inbox IS NOT excluded.inbox OR outbox.why IS NOT excluded.why \
        OR outbox.after_check IS NOT excluded.after_check OR outbox.restored IS NOT excluded.restored \
        OR outbox.durable IS NOT excluded.durable OR outbox.legacy_json IS NOT excluded.legacy_json"
);

const PUT_OUTBOX_IGNORE_SQL: &str = concat!(
    "INSERT INTO outbox (",
    outbox_columns!(),
    ", updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17) ON CONFLICT (server, id) DO NOTHING"
);

const READ_OUTBOX_ROW_SQL: &str = concat!(
    "SELECT ",
    outbox_columns!(),
    " FROM outbox WHERE server = ?1 AND id = ?2"
);

const READ_OUTBOX_SERVER_SQL: &str = concat!(
    "SELECT ",
    outbox_columns!(),
    " FROM outbox WHERE server = ?1 ORDER BY seq"
);

const READ_OUTBOX_ALL_SQL: &str = concat!(
    "SELECT ",
    outbox_columns!(),
    " FROM outbox ORDER BY server, seq"
);

/// `upsert`: replace an existing row (a state change); otherwise keep it (the importer).
pub fn put_outbox(conn: &Connection, row: &OutboxRow, now_ms: i64, upsert: bool) -> rusqlite::Result<bool> {
    let sql = if upsert { PUT_OUTBOX_UPSERT_SQL } else { PUT_OUTBOX_IGNORE_SQL };
    let attachments = serde_json::to_string(&row.attachments).unwrap_or_else(|_| "[]".into());
    let n = conn.prepare_cached(sql)?.execute(params![
        row.server,
        row.id,
        row.seq,
        row.session,
        row.state,
        row.operation_json,
        row.draft_json,
        row.prompt_json,
        attachments,
        row.paths_json,
        row.inbox,
        row.why,
        row.after_check,
        row.restored,
        row.durable,
        row.legacy_json,
        now_ms
    ])?;
    Ok(n > 0)
}

pub fn delete_outbox(conn: &Connection, server: &str, id: &str) -> rusqlite::Result<()> {
    conn.prepare_cached("DELETE FROM outbox WHERE server = ?1 AND id = ?2")?.execute([server, id]).map(drop)
}

fn outbox_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<OutboxRow> {
    let attachments: String = r.get(8)?;
    Ok(OutboxRow {
        server: r.get(0)?,
        id: r.get(1)?,
        seq: r.get(2)?,
        session: r.get(3)?,
        state: r.get(4)?,
        operation_json: r.get(5)?,
        draft_json: r.get(6)?,
        prompt_json: r.get(7)?,
        attachments: serde_json::from_str::<Vec<OutboxAttachment>>(&attachments).unwrap_or_default(),
        paths_json: r.get(9)?,
        inbox: r.get(10)?,
        why: r.get(11)?,
        after_check: r.get(12)?,
        restored: r.get(13)?,
        durable: r.get(14)?,
        legacy_json: r.get(15)?,
    })
}

pub fn read_outbox_row(conn: &Connection, server: &str, id: &str) -> rusqlite::Result<Option<OutboxRow>> {
    conn.prepare_cached(READ_OUTBOX_ROW_SQL)?.query_row([server, id], outbox_from).optional()
}

/// One server's rows, oldest first.
pub fn read_outbox_server(conn: &Connection, server: &str) -> rusqlite::Result<Vec<OutboxRow>> {
    conn.prepare_cached(READ_OUTBOX_SERVER_SQL)?.query_map([server], outbox_from)?.collect()
}

pub fn read_outbox(conn: &Connection) -> rusqlite::Result<BTreeMap<String, Vec<OutboxRow>>> {
    let mut stmt = conn.prepare_cached(READ_OUTBOX_ALL_SQL)?;
    let rows = stmt.query_map([], outbox_from)?;
    let mut out: BTreeMap<String, Vec<OutboxRow>> = BTreeMap::new();
    for row in rows {
        let row = row?;
        out.entry(row.server.clone()).or_default().push(row);
    }
    Ok(out)
}

/// Materializes every referenced blob id once into the in-memory `temp._gc_refs` B-tree:
/// document image parts and text chunk lists (Desktop's `drafts.ts:169-179`), outbox attachments,
/// and `blob:` files of outbox prompts, walking `json_tree(document.value)` once instead of four
/// times per sweep.
const POPULATE_GC_REFS_SQL: &str = "
    WITH blob_nodes(val) AS MATERIALIZED (
        SELECT node.value FROM document, json_tree(document.value) AS node
        WHERE json_valid(document.value) AND node.key = 'blob' AND node.type = 'object'
    )
    INSERT OR IGNORE INTO temp._gc_refs (id)
    SELECT id FROM (
        SELECT json_extract(val, '$.id') AS id FROM blob_nodes
        WHERE json_type(val, '$.id') = 'text'
        UNION ALL SELECT chunk.value FROM blob_nodes, json_each(val, '$.ids') AS chunk
        WHERE json_type(val, '$.ids') = 'array'
        UNION ALL SELECT json_extract(item.value, '$.blob') FROM outbox, json_each(outbox.attachment_blobs_json) AS item
        UNION ALL SELECT substr(json_extract(f.value, '$.uri'), 6) FROM outbox, json_each(outbox.prompt_json, '$.files') AS f
        WHERE json_valid(outbox.prompt_json) AND json_extract(f.value, '$.uri') LIKE 'blob:%'
    ) WHERE id IS NOT NULL";

const DELETE_ORPHAN_BLOBS_SQL: &str = "DELETE FROM blob WHERE rowid IN (SELECT rowid FROM blob WHERE touched_at < ?1 AND id NOT IN (SELECT id FROM temp._gc_refs) ORDER BY touched_at LIMIT ?2)";

const OLDEST_ORPHAN_BLOB_SQL: &str = "SELECT touched_at FROM blob WHERE id NOT IN (SELECT id FROM temp._gc_refs) ORDER BY touched_at LIMIT 1";
const OLDEST_IN_GRACE_ORPHAN_BLOB_SQL: &str = "SELECT touched_at FROM blob WHERE touched_at >= ?1 AND id NOT IN (SELECT id FROM temp._gc_refs) ORDER BY touched_at LIMIT 1";

/// How many blobs one sweep drops at most: a sweep is one writer turn, and a profile with
/// thousands of orphans shouldn't hold the writer (or a quit behind it) for seconds.
const COLLECT_BATCH: i64 = 64;

/// Drops blobs nothing references and nothing touched since `before_ms`, oldest first, at most
/// [`COLLECT_BATCH`]; returns `(oldest_orphan_ms, deleted_count)` (`collectBlobs`, `drafts.ts:183-195`).
pub fn collect_blobs(conn: &Connection, before_ms: i64) -> rusqlite::Result<(Option<i64>, usize)> {
    let tx = conn.unchecked_transaction()?;
    if !tx.prepare_cached("SELECT EXISTS (SELECT 1 FROM blob)")?.query_row([], |r| r.get::<_, bool>(0))? {
        return Ok((None, 0));
    }
    // Materialize referenced ids once in `temp._gc_refs` (`PRAGMA temp_store = MEMORY`,
    // `NOT NULL` primary key) so `DELETE` and `SELECT oldest` share one `json_tree` scan and a
    // `NULL` id can never turn `NOT IN` into unknown. Walked in `touched_at` order (`blob_by_touch`).
    tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS _gc_refs (id TEXT PRIMARY KEY) WITHOUT ROWID; DELETE FROM temp._gc_refs;")?;
    tx.prepare_cached(POPULATE_GC_REFS_SQL)?.execute([])?;
    let deleted = tx.prepare_cached(DELETE_ORPHAN_BLOBS_SQL)?.execute(params![before_ms, COLLECT_BATCH])?;
    // `draft_gc` needs the oldest remaining orphan's `touched_at` to arm the next wake timer
    // (`oldest + BLOB_GRACE_MS + 1`), so this query cannot be skipped when `deleted < COLLECT_BATCH`.
    // Below the batch cap no expired orphan (`touched_at < before_ms`) remains, so bound the scan
    // to `touched_at >= before_ms` to skip re-walking older referenced blobs.
    let oldest = if deleted < COLLECT_BATCH as usize {
        tx.prepare_cached(OLDEST_IN_GRACE_ORPHAN_BLOB_SQL)?.query_row([before_ms], |r| r.get::<_, i64>(0)).optional()?
    } else {
        tx.prepare_cached(OLDEST_ORPHAN_BLOB_SQL)?.query_row([], |r| r.get::<_, i64>(0)).optional()?
    };
    tx.prepare_cached("DELETE FROM temp._gc_refs")?.execute([])?;
    tx.commit()?;
    Ok((oldest, deleted))
}
