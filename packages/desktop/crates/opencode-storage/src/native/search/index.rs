//! Only the dirty entity key is written on a durability commit. Derive the text from the
//! committed entity on a later writer turn. Reading, replacing and acknowledging that exact
//! revision share a transaction, so deleting or resending cannot resurrect stale postings.
use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::native::{boot_record::session_of, sql};

const DIRTY: &str = "rune.search.dirty";

/// In-memory hashes of already-indexed bodies on the writer thread so incremental updates (new
/// turns appended to a session copy, or caret/attachment edits on a draft whose words did not
/// change) avoid deleting and re-inserting unchanged rows in `search_fts` and `search_meta`.
#[derive(Default)]
pub(crate) struct IndexCache {
    singles: HashMap<String, Option<u64>>,
    sessions: HashMap<(String, String), HashMap<(String, String), u64>>,
}

enum CacheUpdate {
    Single(String, Option<u64>),
    Session((String, String), HashMap<(String, String), u64>),
    RemoveSession((String, String)),
}

struct SingleEntity<'a> {
    dirty_key: &'a str,
    server: &'a str,
    session: &'a str,
    entity: &'a str,
    kind: &'a str,
    now: i64,
}

pub(crate) fn mark(tx: &Connection, entity: &str, now: i64) -> rusqlite::Result<()> {
    tx.prepare_cached("INSERT INTO state(name,key,value,updated_at) VALUES ('rune.search.dirty',?1,'1',?2)
        ON CONFLICT(name,key) DO UPDATE SET value=CAST(value AS INTEGER)+1,updated_at=excluded.updated_at")?.execute(params![entity,now])?;
    Ok(())
}

pub(crate) fn draft(tx: &Connection, key: &str, now: i64) -> rusqlite::Result<bool> {
    if key.starts_with("opencode.window.") && key.contains(".dat:draft:") {
        mark(tx, &format!("d\n{key}"), now)?;
        return Ok(true);
    }
    Ok(false)
}

pub(crate) fn outbox(tx: &Connection, server: &str, id: &str, now: i64) -> rusqlite::Result<()> {
    mark(tx, &format!("o\n{server}\n{id}"), now)
}

fn words(doc: &str) -> Option<String> {
    let mut v = serde_json::from_str::<Value>(doc).ok()?;
    match v {
        Value::String(s) => Some(s),
        _ => v.get_mut("text").and_then(|t| t.take().as_str().map(str::to_owned)),
    }
}

fn snippet_of(body: &str) -> &str {
    &body[..body.floor_char_boundary(400.min(body.len()))]
}

fn snippet_matches(old_snip: &[u8], body: &str) -> bool {
    zstd::bulk::decompress(old_snip, 4096)
        .ok()
        .is_some_and(|b| b == snippet_of(body).as_bytes())
}

fn remove(c: &Connection, id: i64) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM search_fts WHERE rowid=?1")?.execute([id])?;
    c.prepare_cached("DELETE FROM search_meta WHERE id=?1")?.execute([id])?;
    Ok(())
}

fn insert(c: &Connection, server: &str, session: &str, entity: &str, kind: &str, body: &str, now: i64) -> rusqlite::Result<()> {
    if body.is_empty() {
        return Ok(());
    }
    let id: i64 = c.prepare_cached("INSERT INTO state(name,key,value,updated_at) VALUES('rune.search','next_seq','-1',?1)
        ON CONFLICT(name,key) DO UPDATE SET value=CAST(value AS INTEGER)-1,updated_at=excluded.updated_at RETURNING CAST(value AS INTEGER)")?.query_row([now], |r| r.get(0))?;
    let snippet = snippet_of(body);
    let compressed = zstd::bulk::compress(snippet.as_bytes(), 1).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    c.prepare_cached("INSERT INTO search_meta(id,server,session_id,project_dir,message_id,kind,archived,updated_ms,title,snippet_zstd) VALUES (?1,?2,?3,'',?4,?5,0,?6,'',?7)")?
        .execute(params![id, server, session, entity, kind, now, compressed])?;
    c.prepare_cached("INSERT INTO search_fts(rowid,title,body) VALUES(?1,'',?2)")?.execute(params![id, body])?;
    Ok(())
}

/// One entity per admission. False means empty: block until another commit, no idle polling.
/// What one indexing step did.
pub(crate) enum Step {
    /// The queue is empty.
    Empty,
    /// A write or a flush came first: the step was rolled back, to be done again later.
    Yielded,
    /// `key` was indexed: its read and index, and its commit, in µs.
    Done { key: String, work_us: u128, commit_us: u128 },
}

/// One entity, as a step the writer's own work comes before: a command queued meanwhile
/// (`urgent` moves) interrupts it between SQLite's instructions (it's derivable; it's done again).
pub(crate) fn step(c: &mut Connection, urgent: &std::sync::Arc<std::sync::atomic::AtomicU64>, cache: &mut IndexCache) -> rusqlite::Result<Step> {
    let admitted = urgent.load(std::sync::atomic::Ordering::Acquire);
    let watch = urgent.clone();
    c.progress_handler(1000, Some(move || watch.load(std::sync::atomic::Ordering::Acquire) != admitted))?;
    let t = std::time::Instant::now();
    let r = consume(c, cache);
    c.progress_handler(0, None::<fn() -> bool>)?;
    match r {
        Ok(Some((key, work))) => Ok(Step::Done { key, work_us: work.as_micros(), commit_us: (t.elapsed() - work).as_micros() }),
        Ok(None) => Ok(Step::Empty),
        Err(rusqlite::Error::SqliteFailure(f, _)) if f.code == rusqlite::ErrorCode::OperationInterrupted => Ok(Step::Yielded),
        Err(e) => Err(e),
    }
}

fn replace_single(
    tx: &Connection,
    cache: &IndexCache,
    meta: SingleEntity<'_>,
    old: Option<(i64, Vec<u8>)>,
    body: Option<String>,
) -> rusqlite::Result<CacheUpdate> {
    let body = body.filter(|s| !s.is_empty());
    let hash = body.as_deref().map(|s| twox_hash::XxHash3_64::oneshot(s.as_bytes()));
    let unchanged = match (&old, &body) {
        (None, None) => true,
        (Some((_, old_snip)), Some(text)) => {
            cache.singles.get(meta.dirty_key) == Some(&hash)
                || (text.len() <= 400 && snippet_matches(old_snip, text))
        }
        _ => false,
    };
    if !unchanged {
        if let Some((id, _)) = old {
            remove(tx, id)?;
        }
        if let Some(text) = &body {
            insert(tx, meta.server, meta.session, meta.entity, meta.kind, text, meta.now)?;
        }
    }
    Ok(CacheUpdate::Single(meta.dirty_key.to_owned(), hash))
}

fn consume(c: &mut Connection, cache: &mut IndexCache) -> rusqlite::Result<Option<(String, std::time::Duration)>> {
    let started = std::time::Instant::now();
    let tx = c.transaction()?;
    let item: Option<(String, String, i64)> = tx
        .prepare_cached("SELECT key,value,updated_at FROM state WHERE name=?1 ORDER BY key LIMIT 1")?
        .query_row([DIRTY], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((key, revision, now)) = item else { return Ok(None) };
    let update = if let Some(doc) = key.strip_prefix("d\n") && let Some((_, tab)) = doc.split_once(".dat:draft:") {
        let (server, session) = session_of(tab).unwrap_or(("", tab));
        let old: Option<(i64, Vec<u8>)> = tx
            .prepare_cached("SELECT id, snippet_zstd FROM search_meta WHERE server=?1 AND session_id=?2 AND message_id=?3 AND kind='draft'")?
            .query_row(params![server, session, doc], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let body = sql::read_document(&tx, doc)?.as_deref().and_then(words);
        let meta = SingleEntity { dirty_key: &key, server, session, entity: doc, kind: "draft", now };
        replace_single(&tx, cache, meta, old, body)?
    } else if let Some((server, id)) = key.strip_prefix("o\n").and_then(|s| s.split_once('\n')) {
        let old: Option<(i64, Vec<u8>)> = tx
            .prepare_cached("SELECT id, snippet_zstd FROM search_meta WHERE server=?1 AND message_id=?2 AND kind='outbox'")?
            .query_row(params![server, id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        // A queued prompt is the user's words.
        let row = sql::read_outbox_row(&tx, server, id)?;
        let session = row.as_ref().map(|r| r.session.as_str()).unwrap_or("");
        let body = row.as_ref().and_then(|r| words(&r.draft_json));
        let meta = SingleEntity { dirty_key: &key, server, session, entity: id, kind: "outbox", now };
        replace_single(&tx, cache, meta, old, body)?
    } else if let Some((server, session)) = key.strip_prefix("rune.copy\n").and_then(|s| s.split_once('\n')) {
        use opencode_kit::model::{Message, Part, preview};
        let existing: HashMap<(String, String), (i64, Vec<u8>)> = tx
            .prepare_cached("SELECT id, message_id, kind, snippet_zstd FROM search_meta WHERE server=?1 AND session_id=?2 AND kind IN ('user','assistant')")?
            .query_map([server, session], |r| Ok(((r.get(1)?, r.get(2)?), (r.get(0)?, r.get(3)?))))?
            .collect::<rusqlite::Result<_>>()?;
        let bytes: Option<Vec<u8>> = tx
            .prepare_cached("SELECT data FROM cache WHERE key=?1 AND version BETWEEN ?2 AND ?3")?
            .query_row(params![key, preview::MIN_VERSION, preview::VERSION], |r| r.get(0))
            .optional()?;
        let session_key = (server.to_owned(), session.to_owned());
        if let Some(messages) = bytes.and_then(|b| preview::decode_for_search(&b)) {
            let mut desired: Vec<(String, &'static str, String, u64)> = Vec::with_capacity(messages.len());
            let mut seen_pos: HashMap<(String, &'static str), usize> = HashMap::with_capacity(messages.len());
            for msg in messages {
                // SEARCH's kinds (`opencode_search::fulltext::Kind`): what the user wrote, what came back.
                let (kind, body) = match &msg {
                    Message::User { text, .. } | Message::Note { text, .. } => ("user", text.clone()),
                    Message::Assistant(a) => ("assistant", a.parts.iter().filter_map(|p| match p { Part::Text { text } => Some(text.as_str()), _ => None }).collect::<Vec<_>>().join("\n")),
                    Message::Compaction(c) => ("assistant", c.summary.clone()),
                    Message::Notice(_) => continue,
                };
                if body.is_empty() {
                    continue;
                }
                let hash = twox_hash::XxHash3_64::oneshot(body.as_bytes());
                let mk = (msg.id().to_owned(), kind);
                if let Some(&pos) = seen_pos.get(&mk) {
                    desired[pos] = (mk.0, kind, body, hash);
                } else {
                    seen_pos.insert(mk.clone(), desired.len());
                    desired.push((mk.0, kind, body, hash));
                }
            }
            let desired_keys: HashSet<(&str, &str)> = desired.iter().map(|(id, k, _, _)| (id.as_str(), *k)).collect();
            for ((msg_id, kind), (row_id, _)) in &existing {
                if !desired_keys.contains(&(msg_id.as_str(), kind.as_str())) {
                    remove(&tx, *row_id)?;
                }
            }
            let prev = cache.sessions.get(&session_key);
            let last_idx = desired.len().saturating_sub(1);
            let mut next_hashes: HashMap<(String, String), u64> = HashMap::with_capacity(desired.len());
            for (idx, (msg_id, kind, body, hash)) in desired.into_iter().enumerate() {
                let lookup_key = (msg_id, kind.to_owned());
                let unchanged = existing.get(&lookup_key).is_some_and(|(_, old_snip)| {
                    prev.and_then(|m| m.get(&lookup_key)) == Some(&hash)
                        || ((body.len() <= 400 || idx < last_idx) && snippet_matches(old_snip, &body))
                });
                if !unchanged {
                    if let Some((old_id, _)) = existing.get(&lookup_key) {
                        remove(&tx, *old_id)?;
                    }
                    insert(&tx, server, session, &lookup_key.0, kind, &body, now)?;
                }
                next_hashes.insert(lookup_key, hash);
            }
            CacheUpdate::Session(session_key, next_hashes)
        } else {
            for (_, (row_id, _)) in existing {
                remove(&tx, row_id)?;
            }
            CacheUpdate::RemoveSession(session_key)
        }
    } else {
        return Err(rusqlite::Error::InvalidQuery);
    };
    tx.prepare_cached("DELETE FROM state WHERE name=?1 AND key=?2 AND value=?3")?.execute(params![DIRTY, key, revision])?;
    let work = started.elapsed();
    tx.commit()?;
    match update {
        CacheUpdate::Single(k, h) => {
            cache.singles.insert(k, h);
        }
        CacheUpdate::Session(k, m) => {
            cache.sessions.insert(k, m);
        }
        CacheUpdate::RemoveSession(k) => {
            cache.sessions.remove(&k);
        }
    }
    Ok(Some((key, work)))
}
