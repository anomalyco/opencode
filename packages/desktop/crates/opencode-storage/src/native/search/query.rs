//! Queries share the exclusive connection. A surface keeps a single ticket across
//! keystrokes; its generation (not an interrupt on the connection) cancels old reads.

use std::collections::VecDeque;
use std::sync::{Arc, atomic::{AtomicU64, Ordering}};

use opencode_kit::model::preview;
use rusqlite::{Connection, OptionalExtension, params};
use crate::native::sql;
use crate::{Storage, StorageError};

#[derive(Default, Clone)]
pub struct SearchSurface(Arc<AtomicU64>);

#[derive(Clone, Default)]
pub struct Scope {
    pub server: Option<String>,
    pub session: Option<String>,
    pub include_archived: bool,
}

/// A row for `opencode_search::fulltext::rank`: newest first, at most [`LIMIT`].
pub struct Hit {
    pub server: String,
    pub session: String,
    /// The draft, outbox row or message it is.
    pub entity: String,
    /// `draft`, `outbox` (a queued prompt), `user`, `assistant`.
    pub kind: String,
    pub project_dir: String,
    pub parent_id: Option<String>,
    pub archived: bool,
    pub title: String,
    /// The stored snippet (the text's first 400 bytes), or a window around a deeper match.
    pub body: String,
    pub updated_ms: i64,
}

/// The newest rows a query answers with (SEARCH ranks them).
pub const LIMIT: i64 = 250;

/// Per-query caps when reading source rows to center snippets on matches past `SNIPPET_BYTES`,
/// keeping the shared storage writer responsive on broad queries.
const MAX_HYDRATE_SESSIONS: usize = 20;
const MAX_HYDRATE_SINGLES: usize = 20;
const MAX_HYDRATE_BLOB_BYTES: usize = 4 << 20;

/// Whether the saved history was completely indexed when the query ran. Independent of the
/// bounded number of rows returned. A live surface gets a final answer when backfill drains.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Coverage { Partial, Complete }

type OnceReply = Box<dyn FnOnce(u64, Result<Vec<Hit>, StorageError>) + Send>;
type LiveReply = Box<dyn Fn(u64, Result<(Coverage, Vec<Hit>), StorageError>) + Send>;

enum Reply {
    Once(OnceReply),
    Live(LiveReply),
}

pub(crate) struct Query {
    surface: SearchSurface,
    generation: u64,
    words: String,
    scope: Scope,
    reply: Reply,
}

impl SearchSurface {
    /// Cancels the pending select on close. Result receivers also compare their generation
    /// when applying an answer: the user may have typed again since it was sent.
    pub fn cancel(&self) { self.0.fetch_add(1, Ordering::AcqRel); }

    pub fn query(&self, storage: &Storage, words: String, scope: Scope, reply: impl FnOnce(u64, Result<Vec<Hit>, StorageError>) + Send + 'static) -> u64 {
        let generation = self.0.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        storage.inner.backend.query(Query { surface: self.clone(), generation, words, scope, reply: Reply::Once(Box::new(reply)) });
        generation
    }

    pub fn query_live(&self, storage: &Storage, words: String, scope: Scope, reply: impl Fn(u64, Result<(Coverage, Vec<Hit>), StorageError>) + Send + 'static) -> u64 {
        let generation = self.0.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        storage.inner.backend.query(Query { surface: self.clone(), generation, words, scope, reply: Reply::Live(Box::new(reply)) });
        generation
    }

    pub fn current(&self, generation: u64) -> bool { self.0.load(Ordering::Acquire) == generation }
}

#[derive(Default)]
pub(crate) struct Lane { ready: VecDeque<Query>, waiting: Vec<Query> }

impl Lane {
    pub(crate) fn replace(&mut self, q: Query) {
        if !q.surface.current(q.generation) { return }
        self.ready.retain(|old| !Arc::ptr_eq(&old.surface.0, &q.surface.0));
        self.waiting.retain(|old| old.surface.current(old.generation) && !Arc::ptr_eq(&old.surface.0, &q.surface.0));
        self.ready.push_back(q);
    }
    pub(crate) fn pop(&mut self) -> Option<Query> { self.ready.pop_front() }
    pub(crate) fn wait(&mut self, q: Query) { if q.surface.current(q.generation) { self.waiting.push(q); } }
    pub(crate) fn indexing_finished(&mut self) -> bool {
        self.ready.extend(self.waiting.drain(..).filter(|q| q.surface.current(q.generation)));
        !self.ready.is_empty()
    }
}

pub(crate) enum Completion { Done, Yield(Query), AwaitIndex(Query) }

impl Query {
    pub(crate) fn unavailable(self, why: String) {
        if self.surface.current(self.generation) {
            match self.reply {
                Reply::Once(f) => f(self.generation, Err(StorageError(why))),
                Reply::Live(f) => f(self.generation, Err(StorageError(why))),
            }
        }
    }

    pub(crate) fn run(self, c: &mut Connection, writes: &Arc<AtomicU64>, admitted: u64, indexing: bool) -> Completion {
        let epoch = writes.clone();
        let surface = self.surface.clone();
        let generation = self.generation;
        if !surface.current(generation) { return Completion::Done }
        let result = c.progress_handler(200, Some(move || epoch.load(Ordering::Acquire) != admitted || !surface.current(generation)))
            .and_then(|()| self.select(c, writes, admitted));
        // The SELECT's rows and statement have both dropped. No connection-wide
        // sqlite3_interrupt call can race a subsequent write or commit.
        let removed = c.progress_handler(0, None::<fn() -> bool>);
        if self.surface.current(generation) {
            if removed.is_ok() && writes.load(Ordering::Acquire) != admitted { return Completion::Yield(self) }
            let result = removed.and(result).map_err(|e| StorageError(e.to_string()));
            match self.reply {
                Reply::Once(f) => f(generation, result),
                Reply::Live(ref f) => {
                    let partial = indexing && result.is_ok();
                    f(generation, result.map(|rows| (if partial { Coverage::Partial } else { Coverage::Complete }, rows)));
                    if partial { return Completion::AwaitIndex(self); }
                }
            }
        }
        Completion::Done
    }

    fn select(&self, c: &Connection, writes: &AtomicU64, admitted: u64) -> rusqlite::Result<Vec<Hit>> {
        let Some(query) = opencode_search::tokenizer::fts_query(&self.words) else { return Ok(Vec::new()) };
        // One static statement text: the row cap is bound (`?5`) rather than formatted in, so
        // each keystroke's query builds no SQL string before the statement cache lookup.
        let mut stmt = c.prepare_cached("SELECT m.server,m.session_id,m.message_id,m.kind,m.project_dir,m.title,m.snippet_zstd,m.updated_ms,m.parent_id,m.archived
            FROM search_fts JOIN search_meta m ON m.id=search_fts.rowid WHERE search_fts MATCH ?1
            AND (?2 IS NULL OR m.server=?2) AND (?3 IS NULL OR m.session_id=?3)
            AND (?4 OR NOT m.archived) ORDER BY search_fts.rowid LIMIT ?5")?;
        let mut decompressor = super::SnippetDecompressor::default();
        let mut hits: Vec<Hit> = stmt.query_map(params![query,self.scope.server,self.scope.session,self.scope.include_archived,LIMIT], |r| {
            let packed: Vec<u8> = r.get(6)?;
            let body = decompressor
                .decompress(&packed)
                .and_then(|b| std::str::from_utf8(b).ok())
                .map(str::to_owned)
                .unwrap_or_default();
            Ok(Hit { server: r.get(0)?, session: r.get(1)?, entity: r.get(2)?, kind: r.get(3)?, project_dir: r.get(4)?, parent_id: r.get(8)?, archived: r.get::<_, i64>(9)? != 0, title: r.get(5)?, body, updated_ms: r.get(7)? })
        })?.collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        self.hydrate_deep_snippets(c, &mut hits, writes, admitted)?;
        Ok(hits)
    }

    /// `search_fts` is contentless and `search_meta.snippet_zstd` keeps only the first
    /// `SNIPPET_BYTES` of each body. For possibly truncated hits whose stored prefix misses the
    /// query, replace `body` with a `SNIPPET_BYTES`-character window around the first match read
    /// from the committed source row, grouped by session and bounded per query.
    fn hydrate_deep_snippets(&self, c: &Connection, hits: &mut [Hit], writes: &AtomicU64, admitted: u64) -> rusqlite::Result<()> {
        use opencode_search::fulltext::window;
        use super::index::{EXACT_SNIPPET_MAX, SNIPPET_BYTES, words};

        let mut singles: Vec<usize> = Vec::new();
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for (i, hit) in hits.iter().enumerate() {
            if hit.body.len() <= EXACT_SNIPPET_MAX || window(&hit.body, &self.words, 1).is_some() {
                continue;
            }
            match hit.kind.as_str() {
                "draft" | "outbox" if singles.len() < MAX_HYDRATE_SINGLES => singles.push(i),
                "user" | "assistant" => {
                    if let Some(group) = groups.iter_mut().find(|g| hits[g[0]].server == hit.server && hits[g[0]].session == hit.session) {
                        group.push(i);
                    } else if groups.len() < MAX_HYDRATE_SESSIONS {
                        groups.push(vec![i]);
                    }
                }
                _ => {}
            }
        }
        if singles.is_empty() && groups.is_empty() {
            return Ok(());
        }
        let cancelled = || writes.load(Ordering::Acquire) != admitted || !self.surface.current(self.generation);
        for i in singles {
            if cancelled() {
                return Ok(());
            }
            let raw = if hits[i].kind == "draft" {
                sql::read_document(c, &hits[i].entity)?
            } else {
                sql::read_outbox_row(c, &hits[i].server, &hits[i].entity)?.map(|r| r.draft_json)
            };
            if let Some(raw) = raw
                && let Some(text) = words(&raw)
                && let Some(win) = window(&text, &self.words, SNIPPET_BYTES)
            {
                hits[i].body = win.to_owned();
            }
        }
        if groups.is_empty() {
            return Ok(());
        }
        let mut stmt = c.prepare_cached("SELECT data FROM cache WHERE key=?1 AND version BETWEEN ?2 AND ?3")?;
        let mut key_buf = String::new();
        let mut found: Vec<(usize, String)> = Vec::new();
        let mut hydrated = 0usize;
        let mut blob_bytes = 0usize;
        for group in groups {
            if cancelled() {
                return Ok(());
            }
            let first = &hits[group[0]];
            key_buf.clear();
            key_buf.push_str("rune.copy\n");
            key_buf.push_str(&first.server);
            key_buf.push('\n');
            key_buf.push_str(&first.session);
            found.clear();
            let outcome = stmt
                .query_row(params![key_buf.as_str(), preview::MIN_VERSION, preview::VERSION], |r| {
                    let bytes = r.get_ref(0)?.as_blob()?;
                    if hydrated > 0 && blob_bytes.saturating_add(bytes.len()) > MAX_HYDRATE_BLOB_BYTES {
                        return Ok(None);
                    }
                    let valid = preview::for_each_search_body(bytes, &mut |msg_id, is_user, body| {
                        if cancelled() {
                            return;
                        }
                        let want_kind = if is_user { "user" } else { "assistant" };
                        for &idx in &group {
                            if hits[idx].kind == want_kind && hits[idx].entity == msg_id {
                                if let Some(win) = window(body, &self.words, SNIPPET_BYTES) {
                                    found.push((idx, win.to_owned()));
                                }
                                break;
                            }
                        }
                    });
                    Ok(Some((bytes.len(), valid)))
                })
                .optional()?;
            match outcome {
                None => continue,
                Some(None) => break,
                Some(Some((len, valid))) => {
                    hydrated += 1;
                    blob_bytes = blob_bytes.saturating_add(len);
                    if valid {
                        for (idx, win) in found.drain(..) {
                            hits[idx].body = win;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
