//! Only the dirty entity key is written on a durability commit. Derive the text from the
//! committed entity on a later writer turn. Reading, replacing and acknowledging that exact
//! revision share a transaction, so deleting or resending cannot resurrect stale postings.
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, atomic::{AtomicBool, AtomicU64, Ordering}};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, params};

use crate::native::{boot_record::session_of, schema, sql};

const DIRTY: &str = "rune.search.dirty";
pub(super) const SNIPPET_BYTES: usize = 400;
const SNIPPET_ZSTD_LEVEL: i32 = 1;
/// Maximum retained capacity of `FtsScratch::compress_buf` between FTS5 batches
/// (`SNIPPET_BYTES` is 400 B, so normal compressed frames stay well under 1 KiB).
const MAX_COMPRESS_BUF_CAP: usize = 8 << 10;
/// Maximum byte length where an equal `snippet_zstd` guarantees the indexed text was not truncated
/// (`floor_char_boundary(400)` is always `>= 397` for any valid UTF-8 string longer than 400 B).
pub(super) const EXACT_SNIPPET_MAX: usize = SNIPPET_BYTES - 4;
/// Maximum dirty entities coalesced into one SQLite transaction per [`step`].
const BATCH_LIMIT: i64 = 16;
/// Soft cap on FTS5 row mutations (`DELETE` + `INSERT`) per transaction once at least one entity
/// has been processed, keeping initial large-session backfills responsive to urgent commands.
const MAX_BATCH_OPS: usize = 64;
/// Avoid rewriting an already-queued `rune.search.dirty` row during bursts (repeated draft saves
/// or fast outbox put+delete); refresh its `updated_at` at most once per minute (or from `<= 0`).
const DIRTY_TOUCH_COOLDOWN_MS: i64 = 60_000;

/// Reusable zstd contexts and output buffer lent to `FtsWriter` across FTS5 indexing batches so
/// consecutive transactions avoid repeated C heap allocations. Kept separate from `IndexEntries`
/// so `consume` can borrow cached hashes immutably while `FtsWriter` holds `&mut FtsScratch`.
#[derive(Default)]
struct FtsScratch {
    compressor: Option<zstd::bulk::Compressor<'static>>,
    compress_buf: Vec<u8>,
    decompressor: super::SnippetDecompressor,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum MsgKind { User, Assistant }

impl MsgKind {
    fn parse(s: &str) -> Option<Self> {
        match s { "user" => Some(Self::User), "assistant" => Some(Self::Assistant), _ => None }
    }
    fn as_str(self) -> &'static str {
        match self { Self::User => "user", Self::Assistant => "assistant" }
    }
}

#[derive(Default)]
struct SessionHashes {
    user: HashMap<String, u64>,
    assistant: HashMap<String, u64>,
}

impl SessionHashes {
    fn map(&self, k: MsgKind) -> &HashMap<String, u64> {
        match k { MsgKind::User => &self.user, MsgKind::Assistant => &self.assistant }
    }
    fn map_mut(&mut self, k: MsgKind) -> &mut HashMap<String, u64> {
        match k { MsgKind::User => &mut self.user, MsgKind::Assistant => &mut self.assistant }
    }
    fn count(&self) -> usize { self.user.len() + self.assistant.len() }
}

#[derive(Default)]
struct IndexEntries {
    singles: HashMap<String, u64>,
    sessions: HashMap<String, SessionHashes>,
}

/// In-memory hashes of already-indexed bodies and reusable zstd scratch state on the writer thread
/// so incremental updates (new turns appended to a session copy, or caret/attachment edits on a
/// draft whose words did not change) avoid deleting and re-inserting unchanged rows in
/// `search_fts` and `search_meta`, and consecutive batches reuse the same zstd contexts.
#[derive(Default)]
pub(crate) struct IndexCache {
    tuned: bool,
    yielded_last: bool,
    entries: IndexEntries,
    scratch: FtsScratch,
}

impl IndexCache {
    /// Releases in-memory body hashes and cached zstd contexts/scratch when the writer enters idle
    /// collection, reopens, or receives `Cmd::ShrinkMemory`, keeping `tuned` intact so subsequent
    /// batches skip pragma checks.
    pub(crate) fn clear_entries(&mut self) {
        if self.entries.singles.capacity() > 0 {
            self.entries.singles = HashMap::new();
        }
        if self.entries.sessions.capacity() > 0 {
            self.entries.sessions = HashMap::new();
        }
        self.scratch.compressor = None;
        if self.scratch.compress_buf.capacity() > 0 {
            self.scratch.compress_buf = Vec::new();
        }
        self.scratch.decompressor = super::SnippetDecompressor::Idle;
    }
}

enum CacheUpdate {
    Noop,
    Single(String, Option<u64>),
    Session { key: String, removed: Vec<(String, MsgKind)>, upserted: Vec<(String, MsgKind, u64)> },
    RemoveSession(String),
}

struct SingleEntity<'a> {
    dirty_key: &'a str,
    server: &'a str,
    session: &'a str,
    entity: &'a str,
    kind: &'a str,
    now: i64,
}

/// Allocates decreasing negative `search_meta`/`search_fts` rowids in memory for one transaction
/// and writes `state('rune.search', 'next_seq')` at most once right before commit.
#[derive(Default)]
struct SeqBatch {
    current: Option<i64>,
    last_now: Option<i64>,
}

impl SeqBatch {
    fn alloc(&mut self, tx: &Connection, now: i64) -> rusqlite::Result<i64> {
        let cur = match self.current {
            Some(v) => v,
            None => tx
                .prepare_cached("SELECT CAST(value AS INTEGER) FROM state WHERE name='rune.search' AND key='next_seq'")?
                .query_row([], |r| r.get(0))
                .optional()?
                .unwrap_or(0),
        };
        let next = cur.checked_sub(1).ok_or(rusqlite::Error::InvalidQuery)?;
        self.current = Some(next);
        self.last_now = Some(now);
        Ok(next)
    }

    fn flush(&self, tx: &Connection) -> rusqlite::Result<()> {
        if let (Some(val), Some(now)) = (self.current, self.last_now) {
            tx.prepare_cached(
                "INSERT INTO state(name,key,value,updated_at) VALUES('rune.search','next_seq',?1,?2)
                 ON CONFLICT(name,key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
            )?
            .execute(params![val.to_string(), now])?;
        }
        Ok(())
    }
}

struct FtsWriter<'tx, 'scratch> {
    tx: &'tx Connection,
    tuned: bool,
    seq: SeqBatch,
    ops: usize,
    scratch: &'scratch mut FtsScratch,
}

impl Drop for FtsWriter<'_, '_> {
    fn drop(&mut self) {
        self.scratch.compress_buf.clear();
        if self.scratch.compress_buf.capacity() > MAX_COMPRESS_BUF_CAP {
            self.scratch.compress_buf = Vec::new();
        }
        if matches!(self.scratch.decompressor, super::SnippetDecompressor::Failed) {
            self.scratch.decompressor = super::SnippetDecompressor::Idle;
        }
    }
}

impl<'tx, 'scratch> FtsWriter<'tx, 'scratch> {
    fn new(tx: &'tx Connection, tuned: bool, scratch: &'scratch mut FtsScratch) -> Self {
        Self {
            tx,
            tuned,
            seq: SeqBatch::default(),
            ops: 0,
            scratch,
        }
    }

    fn snippet_matches(&mut self, old_snip: &[u8], body: &str) -> bool {
        self.scratch
            .decompressor
            .decompress(old_snip)
            .is_some_and(|b| b == snippet_of(body).as_bytes())
    }

    fn snippet_matches_row(&mut self, id: i64, body: &str) -> rusqlite::Result<bool> {
        let tx = self.tx;
        let decompressor = &mut self.scratch.decompressor;
        let snippet = snippet_of(body).as_bytes();
        Ok(tx
            .prepare_cached("SELECT snippet_zstd FROM search_meta WHERE id = ?1")?
            .query_row([id], |r| Ok(decompressor.decompress(r.get_ref(0)?.as_blob()?).is_some_and(|b| b == snippet)))
            .optional()?
            .unwrap_or(false))
    }

    fn prepare_write(&mut self) -> rusqlite::Result<()> {
        if !self.tuned {
            super::ensure_tuned(self.tx)?;
            self.tuned = true;
        }
        Ok(())
    }

    fn remove(&mut self, id: i64) -> rusqlite::Result<()> {
        self.prepare_write()?;
        self.tx.prepare_cached("DELETE FROM search_fts WHERE rowid=?1")?.execute([id])?;
        self.tx.prepare_cached("DELETE FROM search_meta WHERE id=?1")?.execute([id])?;
        self.ops += 1;
        Ok(())
    }

    fn insert(&mut self, server: &str, session: &str, entity: &str, kind: &str, body: &str, now: i64) -> rusqlite::Result<()> {
        if body.is_empty() {
            return Ok(());
        }
        self.prepare_write()?;
        let id = self.seq.alloc(self.tx, now)?;
        let src = snippet_of(body).as_bytes();
        let bound = zstd::zstd_safe::compress_bound(src.len());
        self.scratch.compress_buf.clear();
        self.scratch.compress_buf.reserve(bound);
        let compressor = match &mut self.scratch.compressor {
            Some(c) => c,
            slot => slot.insert(
                zstd::bulk::Compressor::new(SNIPPET_ZSTD_LEVEL)
                    .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?,
            ),
        };
        let written = compressor
            .compress_to_buffer(src, &mut self.scratch.compress_buf)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let compressed = &self.scratch.compress_buf[..written];
        self.tx
            .prepare_cached("INSERT INTO search_meta(id,server,session_id,project_dir,message_id,kind,archived,updated_ms,title,snippet_zstd) VALUES (?1,?2,?3,'',?4,?5,0,?6,'',?7)")?
            .execute(params![id, server, session, entity, kind, now, compressed])?;
        self.tx
            .prepare_cached("INSERT INTO search_fts(rowid,title,body) VALUES(?1,'',?2)")?
            .execute(params![id, body])?;
        self.ops += 1;
        Ok(())
    }

    fn flush_seq(&self) -> rusqlite::Result<()> {
        self.seq.flush(self.tx)
    }
}

pub(crate) fn mark(tx: &Connection, entity: &str, now: i64) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO state(name,key,value,updated_at) VALUES (?1,?2,'1',?3)
         ON CONFLICT(name,key) DO UPDATE SET value=CAST(value AS INTEGER)+1,updated_at=excluded.updated_at
         WHERE (state.updated_at<=0 AND excluded.updated_at>state.updated_at)
            OR excluded.updated_at<state.updated_at
            OR (state.updated_at>0 AND excluded.updated_at-state.updated_at>=?4)",
    )?
    .execute(params![DIRTY, entity, now, DIRTY_TOUCH_COOLDOWN_MS])?;
    Ok(())
}

fn clear_dirty(tx: &Connection, entity: &str) -> rusqlite::Result<()> {
    tx.prepare_cached("DELETE FROM state WHERE name=?1 AND key=?2")?
        .execute(params![DIRTY, entity])?;
    Ok(())
}

pub(super) fn schema_ready(tx: &Connection) -> rusqlite::Result<bool> {
    Ok(schema::user_version(tx)? >> schema::FLAG_BITS == schema::SCHEMA_VERSION)
}

/// Returns `true` when the already-committed draft document in `tx` is provably identical in
/// searchable text to `search_meta` (or both are absent/empty), so no dirty row is needed.
fn draft_unchanged(tx: &Connection, key: &str, tab: &str) -> rusqlite::Result<bool> {
    if !schema_ready(tx)? {
        return Ok(false);
    }
    let stored: Option<String> = tx
        .prepare_cached("SELECT value FROM document WHERE key = ?1")?
        .query_row([key], |r| r.get(0))
        .optional()?;
    let body = match stored.as_deref() {
        None => None,
        // Skip blob fetches on the durability commit path; `consume` decodes and hashes chunked text.
        Some(raw) if raw.contains("\"kind\":\"text\"") => return Ok(false),
        Some(raw) => words(raw).filter(|s| !s.is_empty()),
    };
    if body.as_deref().is_some_and(|s| s.len() > EXACT_SNIPPET_MAX) {
        return Ok(false);
    }
    let (server, session) = session_of(tab).unwrap_or(("", tab));
    let old_snip: Option<Vec<u8>> = tx
        .prepare_cached("SELECT snippet_zstd FROM search_meta WHERE server=?1 AND session_id=?2 AND message_id=?3 AND kind='draft'")?
        .query_row(params![server, session, key], |r| r.get(0))
        .optional()?;
    Ok(match (old_snip.as_deref(), body.as_deref()) {
        (None, None) => true,
        (Some(snip), Some(text)) => snippet_matches(snip, text),
        _ => false,
    })
}

pub(crate) fn draft(tx: &Connection, key: &str, now: i64) -> rusqlite::Result<bool> {
    let Some((_, tab)) = key.strip_prefix("opencode.window.").and_then(|rest| rest.split_once(".dat:draft:")) else {
        return Ok(false);
    };
    let dirty_key = format!("d\n{key}");
    // Never let a corrupt derived `search_meta` page fail Tier-0 outbox sends or draft saves,
    // unless SQLite already rolled back the enclosing transaction (e.g. IOERR / NOMEM).
    let same = match draft_unchanged(tx, key, tab) {
        Err(e) if tx.is_autocommit() => return Err(e),
        r => r.unwrap_or(false),
    };
    if same {
        clear_dirty(tx, &dirty_key)?;
        return Ok(false);
    }
    mark(tx, &dirty_key, now)?;
    Ok(true)
}

pub(crate) fn outbox(tx: &Connection, server: &str, id: &str, now: i64) -> rusqlite::Result<()> {
    mark(tx, &format!("o\n{server}\n{id}"), now)
}

/// Streams a draft JSON document without building a `serde_json::Value` DOM: returns a top-level
/// string or the last top-level `"text"` string (borrowing when unescaped), and `None` otherwise.
pub(super) fn words(doc: &str) -> Option<Cow<'_, str>> {
    use std::cell::Cell;
    use std::fmt;
    use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
    use serde_json::Value;

    // Reserved sentinel honored by `serde_json::Value` when the workspace's `raw_value` feature is
    // enabled; if any decoded map key matches it (including escapes), abort and fall back to `Value`.
    const RAW_VALUE_TOKEN: &str = "$serde_json::private::RawValue";

    #[cold]
    #[inline(never)]
    fn words_value_cold(doc: &str) -> Option<Cow<'_, str>> {
        let mut v = serde_json::from_str::<Value>(doc).ok()?;
        match v {
            Value::String(s) => Some(Cow::Owned(s)),
            _ => v.get_mut("text").and_then(|t| match t.take() {
                Value::String(s) => Some(Cow::Owned(s)),
                _ => None,
            }),
        }
    }

    enum DraftKey {
        Text,
        Other,
    }

    struct DraftKeySeed<'s>(&'s Cell<bool>);
    impl<'de> DeserializeSeed<'de> for DraftKeySeed<'_> {
        type Value = DraftKey;
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            struct V<'s>(&'s Cell<bool>);
            impl Visitor<'_> for V<'_> {
                type Value = DraftKey;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("a string key") }
                fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                    if v == RAW_VALUE_TOKEN {
                        self.0.set(true);
                        return Err(E::custom(""));
                    }
                    Ok(if v == "text" { DraftKey::Text } else { DraftKey::Other })
                }
            }
            d.deserialize_str(V(self.0))
        }
    }

    // Mirrors `boot_packet::parse_recent_tab`: uses `deserialize_any` rather than `IgnoredAny` so
    // skipped fields still reject out-of-range numbers and lone surrogates like `Value`.
    struct StrictIgnored<'s>(&'s Cell<bool>);
    impl<'de> DeserializeSeed<'de> for StrictIgnored<'_> {
        type Value = ();
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            struct V<'s>(&'s Cell<bool>);
            impl<'de> Visitor<'de> for V<'_> {
                type Value = ();
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
                fn visit_unit<E: de::Error>(self) -> Result<(), E> { Ok(()) }
                fn visit_none<E: de::Error>(self) -> Result<(), E> { Ok(()) }
                fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> { Ok(()) }
                fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> { Ok(()) }
                fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> { Ok(()) }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> { Ok(()) }
                fn visit_str<E: de::Error>(self, _: &str) -> Result<(), E> { Ok(()) }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                    while seq.next_element_seed(StrictIgnored(self.0))?.is_some() {}
                    Ok(())
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                    while map.next_entry_seed(DraftKeySeed(self.0), StrictIgnored(self.0))?.is_some() {}
                    Ok(())
                }
            }
            d.deserialize_any(V(self.0))
        }
    }

    struct OptionalText<'s>(&'s Cell<bool>);
    impl<'de> DeserializeSeed<'de> for OptionalText<'_> {
        type Value = Option<Cow<'de, str>>;
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            struct V<'s>(&'s Cell<bool>);
            impl<'de> Visitor<'de> for V<'_> {
                type Value = Option<Cow<'de, str>>;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
                fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
                fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
                fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(None) }
                fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(None) }
                fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(None) }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(None) }
                fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> { Ok(Some(Cow::Borrowed(v))) }
                fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(Some(Cow::Owned(v.to_owned()))) }
                fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> { Ok(Some(Cow::Owned(v))) }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    while seq.next_element_seed(StrictIgnored(self.0))?.is_some() {}
                    Ok(None)
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    while map.next_entry_seed(DraftKeySeed(self.0), StrictIgnored(self.0))?.is_some() {}
                    Ok(None)
                }
            }
            d.deserialize_any(V(self.0))
        }
    }

    struct DraftTextVisitor<'s>(&'s Cell<bool>);
    impl<'de> Visitor<'de> for DraftTextVisitor<'_> {
        type Value = Option<Cow<'de, str>>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON") }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(None) }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> { Ok(Some(Cow::Borrowed(v))) }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(Some(Cow::Owned(v.to_owned()))) }
        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> { Ok(Some(Cow::Owned(v))) }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element_seed(StrictIgnored(self.0))?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut text = None;
            while let Some(key) = map.next_key_seed(DraftKeySeed(self.0))? {
                match key {
                    DraftKey::Text => text = map.next_value_seed(OptionalText(self.0))?,
                    DraftKey::Other => map.next_value_seed(StrictIgnored(self.0))?,
                }
            }
            Ok(text)
        }
    }

    let saw_raw = Cell::new(false);
    let mut de = serde_json::Deserializer::from_str(doc);
    match de.deserialize_any(DraftTextVisitor(&saw_raw)) {
        Ok(res) if de.end().is_ok() => res,
        _ if saw_raw.get() => words_value_cold(doc),
        _ => None,
    }
}

fn snippet_of(body: &str) -> &str {
    &body[..body.floor_char_boundary(SNIPPET_BYTES.min(body.len()))]
}

fn snippet_matches(old_snip: &[u8], body: &str) -> bool {
    zstd::bulk::decompress(old_snip, super::SNIPPET_DECOMPRESS_CAP)
        .ok()
        .is_some_and(|b| b == snippet_of(body).as_bytes())
}

/// What one batched indexing step did. `Empty` means block until another commit (no idle polling).
pub(crate) enum Step {
    /// The queue is empty.
    Empty,
    /// A write or a flush came first: the step was rolled back, to be done again later.
    Yielded,
    /// One or more dirty entities were indexed: their read/index time and commit time, in µs.
    Done { key: String, work_us: u128, commit_us: u128 },
}

enum Outcome {
    Empty,
    Yielded,
    Done { key: String, work: Duration, interrupted: bool },
}

/// Up to [`BATCH_LIMIT`] dirty entities in one transaction (or `1` immediately after a yield so
/// steady activity cannot starve indexing). When a writer command is queued (`urgent` moves)
/// between entities, any already-finished entities commit rather than rolling back; mid-statement
/// interrupts roll back cleanly via the progress handler.
pub(crate) fn step(c: &mut Connection, urgent: &Arc<AtomicU64>, cache: &mut IndexCache) -> rusqlite::Result<Step> {
    let admitted = urgent.load(Ordering::Acquire);
    let watch = urgent.clone();
    let disarm = Arc::new(AtomicBool::new(false));
    let disarm_cb = disarm.clone();
    c.progress_handler(1000, Some(move || !disarm_cb.load(Ordering::Acquire) && watch.load(Ordering::Acquire) != admitted))?;
    let t = Instant::now();
    let r = consume(c, urgent, admitted, &disarm, cache);
    c.progress_handler(0, None::<fn() -> bool>)?;
    match r {
        Ok(Outcome::Done { key, work, interrupted }) => {
            cache.yielded_last = interrupted;
            Ok(Step::Done {
                key,
                work_us: work.as_micros(),
                commit_us: t.elapsed().saturating_sub(work).as_micros(),
            })
        }
        Ok(Outcome::Empty) => {
            cache.yielded_last = false;
            Ok(Step::Empty)
        }
        Ok(Outcome::Yielded) => {
            cache.yielded_last = true;
            Ok(Step::Yielded)
        }
        Err(rusqlite::Error::SqliteFailure(f, _)) if f.code == rusqlite::ErrorCode::OperationInterrupted => {
            cache.yielded_last = true;
            Ok(Step::Yielded)
        }
        Err(e) => Err(e),
    }
}

fn replace_single(
    writer: &mut FtsWriter<'_, '_>,
    entries: &IndexEntries,
    meta: SingleEntity<'_>,
    old: Option<(i64, Vec<u8>)>,
    body: Option<&str>,
) -> rusqlite::Result<CacheUpdate> {
    let body = body.filter(|s| !s.is_empty());
    let hash = body.map(|s| twox_hash::XxHash3_64::oneshot(s.as_bytes()));
    let unchanged = match (&old, body, hash) {
        (None, None, _) => true,
        (Some((_, old_snip)), Some(text), Some(h)) => {
            entries.singles.get(meta.dirty_key) == Some(&h)
                || (text.len() <= EXACT_SNIPPET_MAX && writer.snippet_matches(old_snip, text))
        }
        _ => false,
    };
    if !unchanged {
        if let Some((id, _)) = old {
            writer.remove(id)?;
        }
        if let Some(text) = body {
            writer.insert(meta.server, meta.session, meta.entity, meta.kind, text, meta.now)?;
        }
    }
    Ok(CacheUpdate::Single(meta.dirty_key.to_owned(), hash))
}

#[derive(Clone, Copy)]
struct DesiredEntry {
    id: (usize, usize),
    kind: MsgKind,
    hash: u64,
    body: Option<(usize, usize)>,
}

fn index_session(
    writer: &mut FtsWriter<'_, '_>,
    entries: &IndexEntries,
    key: &str,
    server: &str,
    session: &str,
    now: i64,
) -> rusqlite::Result<CacheUpdate> {
    use opencode_kit::model::preview;
    let tx = writer.tx;
    let prev = entries.sessions.get(key);
    let hint = prev.map_or(0, SessionHashes::count);
    let mut existing_buf = String::with_capacity(hint.saturating_mul(36));
    let mut existing_rows: Vec<(usize, usize, MsgKind, i64)> = Vec::with_capacity(hint.saturating_add(usize::from(hint > 0)));
    {
        let mut stmt = tx.prepare_cached(
            "SELECT id, message_id, kind FROM search_meta WHERE server=?1 AND session_id=?2 AND kind IN ('user','assistant')",
        )?;
        let mut rows = stmt.query([server, session])?;
        while let Some(r) = rows.next()? {
            let Some(kind) = MsgKind::parse(r.get_ref(2)?.as_str()?) else { continue };
            let start = existing_buf.len();
            existing_buf.push_str(r.get_ref(1)?.as_str()?);
            existing_rows.push((start, existing_buf.len(), kind, r.get(0)?));
        }
    }
    let mut existing: HashMap<(&str, MsgKind), i64> = HashMap::with_capacity(existing_rows.len());
    for &(start, end, kind, row_id) in &existing_rows {
        existing.insert((&existing_buf[start..end], kind), row_id);
    }
    let mut id_buf = String::with_capacity(if existing_buf.is_empty() { 0 } else { existing_buf.len().saturating_add(64) });
    let mut body_buf = String::new();
    let mut desired: Vec<DesiredEntry> = Vec::with_capacity(if existing_rows.is_empty() { 0 } else { existing_rows.len().saturating_add(1) });
    let valid = tx
        .prepare_cached("SELECT data FROM cache WHERE key=?1 AND version BETWEEN ?2 AND ?3")?
        .query_row(params![key, preview::MIN_VERSION, preview::VERSION], |r| {
            let bytes = r.get_ref(0)?.as_blob()?;
            Ok(preview::for_each_search_body(bytes, &mut |msg_id, is_user, body| {
                if body.is_empty() { return; }
                let kind = if is_user { MsgKind::User } else { MsgKind::Assistant };
                let hash = twox_hash::XxHash3_64::oneshot(body.as_bytes());
                let warm_hit = existing.contains_key(&(msg_id, kind))
                    && prev.and_then(|m| m.map(kind).get(msg_id)) == Some(&hash);
                let id_start = id_buf.len();
                id_buf.push_str(msg_id);
                let body = (!warm_hit).then(|| {
                    let start = body_buf.len();
                    body_buf.push_str(body);
                    (start, body_buf.len())
                });
                desired.push(DesiredEntry { id: (id_start, id_buf.len()), kind, hash, body });
            }))
        })
        .optional()?
        .unwrap_or(false);
    if !valid {
        for row_id in existing.into_values() { writer.remove(row_id)?; }
        return Ok(if prev.is_some() { CacheUpdate::RemoveSession(key.to_owned()) } else { CacheUpdate::Noop });
    }
    let mut seen_pos: HashMap<(&str, MsgKind), usize> = HashMap::with_capacity(desired.len());
    let mut unique_len = 0usize;
    for i in 0..desired.len() {
        let item = desired[i];
        let mk = (&id_buf[item.id.0..item.id.1], item.kind);
        if let Some(&pos) = seen_pos.get(&mk) {
            desired[pos] = item;
        } else {
            seen_pos.insert(mk, unique_len);
            desired[unique_len] = item;
            unique_len += 1;
        }
    }
    desired.truncate(unique_len);
    for (&mk, &row_id) in &existing {
        if !seen_pos.contains_key(&mk) { writer.remove(row_id)?; }
    }
    let mut removed = Vec::new();
    if let Some(prev_map) = prev {
        for kind in [MsgKind::User, MsgKind::Assistant] {
            for id in prev_map.map(kind).keys() {
                if !seen_pos.contains_key(&(id.as_str(), kind)) { removed.push((id.clone(), kind)); }
            }
        }
    }
    let last_idx = desired.len().saturating_sub(1);
    let mut upserted = Vec::with_capacity(if prev.is_none() { desired.len() } else { 0 });
    let before_ops = writer.ops;
    for (idx, item) in desired.into_iter().enumerate() {
        let Some((bs, be)) = item.body else { continue };
        let msg_id = &id_buf[item.id.0..item.id.1];
        let body = &body_buf[bs..be];
        let old_id = existing.get(&(msg_id, item.kind)).copied();
        let unchanged = match old_id {
            Some(row_id) => (body.len() <= EXACT_SNIPPET_MAX || idx < last_idx) && writer.snippet_matches_row(row_id, body)?,
            None => false,
        };
        if !unchanged {
            if let Some(row_id) = old_id { writer.remove(row_id)?; }
            writer.insert(server, session, msg_id, item.kind.as_str(), body, now)?;
        }
        if prev.and_then(|m| m.map(item.kind).get(msg_id)) != Some(&item.hash) {
            upserted.push((msg_id.to_owned(), item.kind, item.hash));
        }
    }
    if writer.ops > before_ops { super::meta::apply_to_session(writer.tx, server, session)?; }
    if prev.is_some() && removed.is_empty() && upserted.is_empty() {
        return Ok(CacheUpdate::Noop);
    }
    Ok(CacheUpdate::Session { key: key.to_owned(), removed, upserted })
}

fn index_entity(writer: &mut FtsWriter<'_, '_>, entries: &IndexEntries, key: &str, now: i64) -> rusqlite::Result<CacheUpdate> {
    let tx = writer.tx;
    if let Some(doc) = key.strip_prefix("d\n") && let Some((_, tab)) = doc.split_once(".dat:draft:") {
        let (server, session) = session_of(tab).unwrap_or(("", tab));
        let old: Option<(i64, Vec<u8>)> = tx
            .prepare_cached("SELECT id, snippet_zstd FROM search_meta WHERE server=?1 AND session_id=?2 AND message_id=?3 AND kind='draft'")?
            .query_row(params![server, session, doc], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let stored = sql::read_document(tx, doc)?;
        let body = stored.as_deref().and_then(words);
        let meta = SingleEntity { dirty_key: key, server, session, entity: doc, kind: "draft", now };
        replace_single(writer, entries, meta, old, body.as_deref())
    } else if let Some((server, id)) = key.strip_prefix("o\n").and_then(|s| s.split_once('\n')) {
        let old: Option<(i64, Vec<u8>)> = tx
            .prepare_cached("SELECT id, snippet_zstd FROM search_meta WHERE server=?1 AND message_id=?2 AND kind='outbox'")?
            .query_row(params![server, id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        // A queued prompt is the user's words.
        let row = sql::read_outbox_row(tx, server, id)?;
        let session = row.as_ref().map(|r| r.session.as_str()).unwrap_or("");
        let body = row.as_ref().and_then(|r| words(&r.draft_json));
        let meta = SingleEntity { dirty_key: key, server, session, entity: id, kind: "outbox", now };
        replace_single(writer, entries, meta, old, body.as_deref())
    } else if let Some((server, session)) = key.strip_prefix("rune.copy\n").and_then(|s| s.split_once('\n')) {
        index_session(writer, entries, key, server, session, now)
    } else {
        Err(rusqlite::Error::InvalidQuery)
    }
}

fn consume(c: &mut Connection, urgent: &AtomicU64, admitted: u64, disarm: &AtomicBool, cache: &mut IndexCache) -> rusqlite::Result<Outcome> {
    let started = Instant::now();
    let limit = if cache.yielded_last { 1 } else { BATCH_LIMIT };
    let tx = c.transaction()?;
    let items: Vec<(String, String, i64)> = tx
        .prepare_cached("SELECT key,value,updated_at FROM state WHERE name=?1 ORDER BY key LIMIT ?2")?
        .query_map(params![DIRTY, limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if items.is_empty() {
        return Ok(Outcome::Empty);
    }
    let mut first_key: Option<String> = None;
    let mut processed: usize = 0;
    let mut interrupted = false;
    let mut updates = Vec::with_capacity(items.len());
    let mut writer = FtsWriter::new(&tx, cache.tuned, &mut cache.scratch);
    for (key, revision, now) in items {
        if processed > 0 && writer.ops >= MAX_BATCH_OPS {
            break;
        }
        if urgent.load(Ordering::Acquire) != admitted {
            if processed == 0 {
                return Ok(Outcome::Yielded);
            }
            interrupted = true;
            break;
        }
        let update = index_entity(&mut writer, &cache.entries, &key, now)?;
        tx.prepare_cached("DELETE FROM state WHERE name=?1 AND key=?2 AND value=?3")?
            .execute(params![DIRTY, &key, &revision])?;
        if first_key.is_none() {
            first_key = Some(key);
        }
        processed += 1;
        updates.push(update);
    }
    if interrupted {
        // Keep the progress handler from aborting FTS5 xCommit on already-completed entities.
        disarm.store(true, Ordering::Release);
    }
    writer.flush_seq()?;
    let tuned = writer.tuned;
    drop(writer);
    let work = started.elapsed();
    tx.commit()?;
    cache.tuned = tuned;
    for update in updates {
        match update {
            CacheUpdate::Single(k, Some(h)) => {
                cache.entries.singles.insert(k, h);
            }
            CacheUpdate::Single(k, None) => {
                cache.entries.singles.remove(&k);
            }
            CacheUpdate::Noop => {}
            CacheUpdate::Session { key, removed, upserted } => {
                let entry = cache.entries.sessions.entry(key).or_default();
                for (id, kind) in removed {
                    entry.map_mut(kind).remove(&id);
                }
                for (id, kind, hash) in upserted {
                    entry.map_mut(kind).insert(id, hash);
                }
            }
            CacheUpdate::RemoveSession(k) => {
                cache.entries.sessions.remove(&k);
            }
        }
    }
    let key = match (first_key, processed) {
        (Some(k), 1) => k,
        (Some(k), n) => format!("{k} (+{} more)", n - 1),
        (None, _) => return Ok(Outcome::Empty),
    };
    Ok(Outcome::Done { key, work, interrupted })
}
