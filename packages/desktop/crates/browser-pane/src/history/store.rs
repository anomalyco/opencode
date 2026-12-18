//! Persistent SQLite browsing history store (`history.sqlite`) matching upstream
//! `packages/gui-plugins/src/browser/history/store.ts`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rune::time::{Instant, SystemTime, UNIX_EPOCH};
use rusqlite::{Connection, OptionalExtension, params};

use super::page::{FoundPage, MAX_INDEX_PAGES, MAX_PAGES, PageVisit, page_key, sanitize_page_title, sanitize_url};
use super::search::{PageIndex, Query, frequency, recency};
use super::wal::WalCheckpointer;

const FILE_NAME: &str = "history.sqlite";
const PRUNE_ROOM: usize = 500;
/// Extra hot rows buffered before trimming the in-memory `PageIndex` back to [`MAX_INDEX_PAGES`].
const INDEX_PRUNE_ROOM: usize = 500;
/// Minimum longest query word length (scalar values) before running a synchronous cold SQLite scan,
/// so 1-2 character omnibox typing never stalls the UI thread over 40k cold rows.
const MIN_COLD_QUERY_LEN: usize = 3;
/// Idle window without an omnibox search after which the in-memory `PageIndex` is released.
const INDEX_IDLE_TTL: Duration = Duration::from_secs(300);
/// Cap stored pages per host so a single page cannot flood `pushState` URLs and evict real history.
const MAX_PER_HOST: usize = 500;

/// Whether the loaded [`PageIndex`] holds every row in `history.sqlite` or only the hot window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Coverage {
    Complete,
    Partial,
}

/// Explicit lifecycle state for the lazy, bounded in-memory omnibox search index.
#[derive(Default)]
enum IndexState {
    #[default]
    Unloaded,
    Loaded {
        index: PageIndex,
        coverage: Coverage,
        last_searched: Instant,
    },
}

enum IndexEvent {
    Load { index: PageIndex, coverage: Coverage, now: Instant },
    Touch(Instant),
    MaybeExpire(Instant),
    SetCoverage(Coverage),
    Evict,
}

fn step_index(state: &mut IndexState, event: IndexEvent) {
    match event {
        IndexEvent::Load { index, coverage, now } => {
            *state = IndexState::Loaded { index, coverage, last_searched: now };
        }
        IndexEvent::Touch(now) => {
            if let IndexState::Loaded { last_searched, .. } = state {
                *last_searched = now;
            }
        }
        IndexEvent::MaybeExpire(now) => {
            if let IndexState::Loaded { last_searched, .. } = state
                && now.saturating_duration_since(*last_searched) >= INDEX_IDLE_TTL
            {
                *state = IndexState::Unloaded;
            }
        }
        IndexEvent::SetCoverage(next) => {
            if let IndexState::Loaded { coverage, .. } = state {
                *coverage = next;
            }
        }
        IndexEvent::Evict => {
            *state = IndexState::Unloaded;
        }
    }
}

#[allow(clippy::disallowed_methods)]
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Persistent SQLite history store holding up to [`MAX_PAGES`] web pages with a lazy, bounded
/// in-memory frecency index ([`MAX_INDEX_PAGES`] hot rows, auto-unloaded after idle TTL) and
/// `PRAGMA secure_delete = ON`.
pub struct HistoryStore {
    conn: Option<Connection>,
    path: PathBuf,
    index: IndexState,
    visits_since_prune: usize,
    wal: WalCheckpointer,
}

impl HistoryStore {
    /// Opens or initializes `<directory>/history.sqlite`.
    pub fn open(directory: &Path) -> Result<Self, String> {
        fs::create_dir_all(directory).map_err(|e| format!("create history dir: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(directory, fs::Permissions::from_mode(0o700));
        }
        let path = directory.join(FILE_NAME);
        let conn = Connection::open(&path).map_err(|e| format!("open history db: {e}"))?;
        Self::init(conn, path)
    }

    /// Opens an in-memory history database (used by unattended fixture runs).
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| format!("open memory history db: {e}"))?;
        Self::init(conn, PathBuf::new())
    }

    fn init(conn: Connection, path: PathBuf) -> Result<Self, String> {
        let schema = "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 250;
            PRAGMA wal_autocheckpoint = 256;
            PRAGMA journal_size_limit = 1048576;
            PRAGMA secure_delete = ON;
            PRAGMA cache_size = -256;
            PRAGMA temp_store = MEMORY;
            PRAGMA mmap_size = 0;
            CREATE TABLE IF NOT EXISTS pages (
                id INTEGER PRIMARY KEY,
                key TEXT NOT NULL UNIQUE,
                url TEXT NOT NULL,
                title TEXT NOT NULL,
                visits INTEGER NOT NULL,
                typed INTEGER NOT NULL,
                visited INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_pages_visited ON pages(visited DESC, id DESC);
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            ) WITHOUT ROWID;
        ";
        conn.execute_batch(schema).map_err(|e| format!("init history schema: {e}"))?;
        let wal = WalCheckpointer::new(&path);
        Ok(Self { conn: Some(conn), path, index: IndexState::Unloaded, visits_since_prune: 0, wal })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn shrink_sqlite(&self) {
        if let Some(conn) = self.conn.as_ref() {
            conn.release_memory().ok();
        }
    }

    /// Drops the in-memory omnibox search index to reclaim RAM without touching `history.sqlite`.
    pub fn evict_index(&mut self) {
        step_index(&mut self.index, IndexEvent::Evict);
        self.shrink_sqlite();
    }

    /// Schedules an off-UI `PRAGMA wal_checkpoint(TRUNCATE)` when `history.sqlite-wal` has
    /// accumulated writes since the last truncation, without blocking the UI thread.
    pub fn checkpoint_idle(&mut self) {
        self.wal.checkpoint_idle(&self.path);
    }

    /// Approximate heap bytes currently held by the loaded omnibox `PageIndex` (`0` when unloaded).
    pub fn index_bytes(&self) -> usize {
        match &self.index {
            IndexState::Loaded { index, .. } => index.estimated_bytes(),
            IndexState::Unloaded => 0,
        }
    }

    /// Loads the hot in-memory index (up to [`MAX_INDEX_PAGES`] most recent pages) ahead of the
    /// first search, refreshes its idle deadline, and prunes `history.sqlite` if above [`MAX_PAGES`].
    pub fn prepare(&mut self) {
        let now = Instant::now();
        if matches!(self.index, IndexState::Unloaded) {
            self.load_index(now);
            if self.count() > MAX_PAGES {
                self.prune(PRUNE_ROOM);
            }
        } else {
            step_index(&mut self.index, IndexEvent::Touch(now));
        }
    }

    /// Returns how many web pages are currently stored.
    pub fn count(&self) -> usize {
        if let IndexState::Loaded { index, coverage: Coverage::Complete, .. } = &self.index {
            return index.size();
        }
        let Some(conn) = self.conn.as_ref() else { return 0 };
        conn.query_row("SELECT count(*) FROM pages", [], |r| r.get::<_, i64>(0))
            .map(|n| n.max(0) as usize)
            .unwrap_or(0)
    }

    /// Searches stored history for `text`, returning up to `limit` frecency-ranked pages.
    pub fn search(&mut self, text: &str, limit: usize) -> Vec<FoundPage> {
        self.prepare();
        let now = now_ms();
        let IndexState::Loaded { index: idx, coverage, .. } = &self.index else {
            return Vec::new();
        };
        let Some(conn) = self.conn.as_ref() else {
            return Vec::new();
        };
        let is_partial = *coverage == Coverage::Partial;
        idx.find_pages_with_cold(
            text,
            limit,
            now,
            |query, push| {
                if is_partial {
                    scan_cold_rows(conn, query, push);
                }
            },
            |id| {
                conn.query_row("SELECT url, title FROM pages WHERE id = ?1", [id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .optional()
                .ok()
                .flatten()
            },
            |host| {
                conn.query_row("SELECT url, title FROM pages WHERE key = ?1", [host], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .optional()
                .ok()
                .flatten()
            },
        )
    }

    /// Records a visit to `url`. Non-web/preview/credentialed URLs are silently ignored, and
    /// sensitive OAuth/SAML/auth query and fragment parameters are stripped before persistence.
    pub fn visit(&mut self, url: &str, title: &str, typed: bool) {
        step_index(&mut self.index, IndexEvent::MaybeExpire(Instant::now()));
        let clean_url = sanitize_url(url);
        let Some(key) = page_key(&clean_url) else { return };
        let clean_title = sanitize_page_title(title, url);
        let typed_inc: i64 = if typed { 1 } else { 0 };
        let now = now_ms();
        let Some(conn) = self.conn.as_ref() else { return };
        let row = conn
            .query_row(
                "INSERT INTO pages (key, url, title, visits, typed, visited) VALUES (?1, ?2, ?3, 1, ?4, ?5)
                 ON CONFLICT (key) DO UPDATE SET
                   url = excluded.url,
                   title = CASE WHEN excluded.title = '' THEN title ELSE excluded.title END,
                   visits = visits + 1,
                   typed = typed + excluded.typed,
                   visited = excluded.visited
                 RETURNING id, url, title, visits, typed, visited",
                params![key, clean_url.as_ref(), clean_title, typed_inc, now],
                row_to_visit,
            )
            .ok();
        if let Some((id, visit)) = row {
            self.cap_host(&key);
            let trimmed = if let IndexState::Loaded { index, .. } = &mut self.index {
                index.set(id, &visit);
                if index.size() > MAX_INDEX_PAGES + INDEX_PRUNE_ROOM {
                    index.trim_to(MAX_INDEX_PAGES, now);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if trimmed {
                step_index(&mut self.index, IndexEvent::SetCoverage(Coverage::Partial));
            }
            let complete_small = matches!(
                &self.index,
                IndexState::Loaded { index, coverage: Coverage::Complete, .. } if index.size() <= MAX_PAGES
            );
            if !complete_small {
                self.visits_since_prune += 1;
                if self.visits_since_prune >= PRUNE_ROOM {
                    self.visits_since_prune = 0;
                    if self.count() > MAX_PAGES {
                        self.prune(PRUNE_ROOM);
                    }
                }
            }
            self.wal.note_write(&self.path, 1);
        }
    }

    /// Keeps at most [`MAX_PER_HOST`] distinct pages for the host of `key`, pruning the oldest
    /// entries for that host first so one page cannot evict the user's browsing history.
    fn cap_host(&mut self, key: &str) {
        let host = key.split('/').next().unwrap_or("");
        if host.is_empty() {
            return;
        }
        let Some(conn) = self.conn.as_ref() else { return };
        let prefix = format!("{host}/");
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM pages WHERE key = ?1 OR (key >= ?2 AND key < ?3)",
                params![host, &prefix, format!("{host}0")],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let over = (count as usize).saturating_sub(MAX_PER_HOST);
        if over == 0 {
            return;
        }
        let mut stale: Vec<i64> = Vec::with_capacity(over);
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id FROM pages WHERE key = ?1 OR (key >= ?2 AND key < ?3)
             ORDER BY visited ASC, id ASC LIMIT ?4",
        ) && let Ok(rows) = stmt.query_map(
            params![host, &prefix, format!("{host}0"), over as i64],
            |r| r.get::<_, i64>(0),
        ) {
            for id in rows.flatten() {
                stale.push(id);
            }
        }
        for id in stale {
            if conn.execute("DELETE FROM pages WHERE id = ?1", [id]).is_ok()
                && let IndexState::Loaded { index, .. } = &mut self.index
            {
                index.remove(id);
            }
        }
    }

    /// Updates a stored page's title without incrementing visit counts.
    pub fn retitle(&mut self, url: &str, title: &str) {
        step_index(&mut self.index, IndexEvent::MaybeExpire(Instant::now()));
        let clean_url = sanitize_url(url);
        let Some(key) = page_key(&clean_url) else { return };
        let next = sanitize_page_title(title, url);
        if next.is_empty() {
            return;
        }
        let Some(conn) = self.conn.as_ref() else { return };
        let existing = conn
            .query_row(
                "SELECT id, url, title, visits, typed, visited FROM pages WHERE key = ?1",
                [&key],
                row_to_visit,
            )
            .optional()
            .ok()
            .flatten();
        let Some((id, mut visit)) = existing else { return };
        if visit.title == next {
            return;
        }
        if conn.execute("UPDATE pages SET title = ?1 WHERE id = ?2", params![&next, id]).is_ok() {
            visit.title = next;
            if let IndexState::Loaded { index, coverage, .. } = &mut self.index
                && (*coverage == Coverage::Complete || index.contains(id))
            {
                index.set(id, &visit);
            }
            self.wal.note_write(&self.path, 1);
        }
    }

    /// Merges imported pages from another browser (idempotent: takes `max(visits)`, `max(typed)`,
    /// `max(visited)`). Returns how many distinct web pages were imported.
    pub fn add(&mut self, pages: &[PageVisit]) -> Result<usize, String> {
        step_index(&mut self.index, IndexEvent::MaybeExpire(Instant::now()));
        let now = now_ms();
        let mut distinct: HashMap<String, PageVisit> = HashMap::new();
        for p in pages {
            let clean_url = sanitize_url(&p.url);
            let Some(key) = page_key(&clean_url) else { continue };
            if p.visits < 1 {
                continue;
            }
            let next = PageVisit {
                url: clean_url.into_owned(),
                title: sanitize_page_title(&p.title, &p.url),
                visits: p.visits,
                typed: p.typed.max(0).min(p.visits),
                visited: p.visited.clamp(0, now),
            };
            distinct
                .entry(key)
                .and_modify(|k| {
                    let use_next = next.visited >= k.visited;
                    if use_next {
                        k.url.clone_from(&next.url);
                        if !next.title.is_empty() {
                            k.title.clone_from(&next.title);
                        }
                    } else if k.title.is_empty() && !next.title.is_empty() {
                        k.title.clone_from(&next.title);
                    }
                    k.visits = k.visits.saturating_add(next.visits);
                    k.typed = k.typed.saturating_add(next.typed);
                    k.visited = k.visited.max(next.visited);
                })
                .or_insert(next);
        }
        let imported = distinct.len();
        let Some(conn) = self.conn.as_mut() else {
            return Err("history db closed".into());
        };
        let tx = conn.transaction().map_err(|e| format!("begin import tx: {e}"))?;
        let mut updated: Vec<(i64, PageVisit)> = Vec::with_capacity(imported);
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO pages (key, url, title, visits, typed, visited) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (key) DO UPDATE SET
                       url = CASE WHEN excluded.visited >= visited THEN excluded.url ELSE url END,
                       title = CASE WHEN excluded.title != '' AND (excluded.visited >= visited OR title = '') THEN excluded.title ELSE title END,
                       visits = max(visits, excluded.visits),
                       typed = max(typed, excluded.typed),
                       visited = max(visited, excluded.visited)
                     RETURNING id, url, title, visits, typed, visited",
                )
                .map_err(|e| format!("prepare merge: {e}"))?;
            for (key, page) in distinct {
                if let Ok(row) = stmt.query_row(
                    params![key, page.url, page.title, page.visits, page.typed, page.visited],
                    row_to_visit,
                ) {
                    updated.push(row);
                }
            }
        }
        tx.commit().map_err(|e| format!("commit import tx: {e}"))?;
        let mut shrank = false;
        let trimmed = match &mut self.index {
            IndexState::Loaded { .. } if updated.len() > MAX_INDEX_PAGES => {
                self.evict_index();
                shrank = true;
                false
            }
            IndexState::Loaded { index, .. } => {
                for (id, visit) in updated {
                    index.set(id, &visit);
                }
                if index.size() > MAX_INDEX_PAGES {
                    index.trim_to(MAX_INDEX_PAGES, now);
                    true
                } else {
                    false
                }
            }
            IndexState::Unloaded => false,
        };
        if trimmed {
            step_index(&mut self.index, IndexEvent::SetCoverage(Coverage::Partial));
        }
        if self.count() > MAX_PAGES {
            self.prune(0);
            shrank = true;
        }
        if !shrank {
            self.shrink_sqlite();
        }
        if imported > 0 {
            self.wal.note_write(&self.path, imported);
        }
        Ok(imported)
    }

    /// One-time migration of legacy `plugin.browser/history` JSON visits into `history.sqlite`.
    pub fn adopt(&mut self, legacy: &[(String, String)]) {
        let Some(conn) = self.conn.as_mut() else { return };
        let done = conn
            .query_row("SELECT 1 FROM meta WHERE key = 'adopted'", [], |r| r.get::<_, i64>(0))
            .optional()
            .ok()
            .flatten()
            .is_some();
        if done {
            return;
        }
        let now = now_ms();
        let Ok(tx) = conn.transaction() else { return };
        let mut added: Vec<(i64, PageVisit)> = Vec::new();
        if let Ok(mut stmt) = tx.prepare(
            "INSERT INTO pages (key, url, title, visits, typed, visited) VALUES (?1, ?2, ?3, 1, 0, ?4)
             ON CONFLICT (key) DO NOTHING
             RETURNING id, url, title, visits, typed, visited",
        ) {
            for (pos, (url, title)) in legacy.iter().enumerate() {
                let clean_url = sanitize_url(url);
                if let Some(key) = page_key(&clean_url)
                    && let Ok(Some(row)) = stmt
                        .query_row(
                            params![key, clean_url.as_ref(), sanitize_page_title(title, url), now - pos as i64],
                            row_to_visit,
                        )
                        .optional()
                {
                    added.push(row);
                }
            }
        }
        tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('adopted', '1')", []).ok();
        step_index(&mut self.index, IndexEvent::MaybeExpire(Instant::now()));
        if tx.commit().is_ok() {
            let added_count = added.len();
            let trimmed = match &mut self.index {
                IndexState::Loaded { .. } if added.len() > MAX_INDEX_PAGES => {
                    self.evict_index();
                    false
                }
                IndexState::Loaded { index, .. } => {
                    for (id, visit) in added {
                        index.set(id, &visit);
                    }
                    if index.size() > MAX_INDEX_PAGES {
                        index.trim_to(MAX_INDEX_PAGES, now);
                        true
                    } else {
                        false
                    }
                }
                IndexState::Unloaded => false,
            };
            if trimmed {
                step_index(&mut self.index, IndexEvent::SetCoverage(Coverage::Partial));
            }
            self.wal.note_write(&self.path, added_count.max(1));
        }
    }

    /// Removes one page from history (e.g. Shift+Delete in the address bar).
    pub fn remove(&mut self, url: &str) -> bool {
        step_index(&mut self.index, IndexEvent::MaybeExpire(Instant::now()));
        let clean_url = sanitize_url(url);
        let Some(key) = page_key(&clean_url) else { return false };
        let Some(conn) = self.conn.as_ref() else { return false };
        let id = conn
            .query_row("SELECT id FROM pages WHERE key = ?1", [&key], |r| r.get::<_, i64>(0))
            .optional()
            .ok()
            .flatten();
        let Some(id) = id else { return false };
        if conn.execute("DELETE FROM pages WHERE id = ?1", [id]).is_ok() {
            if let IndexState::Loaded { index, .. } = &mut self.index {
                index.remove(id);
            }
            self.reconcile_coverage();
            self.wal.note_write(&self.path, 1);
            return true;
        }
        false
    }

    /// Deletes every history row and reclaims freed pages (`PRAGMA secure_delete = ON` + `VACUUM`).
    pub fn clear(&mut self) -> Result<(), String> {
        let Some(conn) = self.conn.as_ref() else {
            return Err("history db closed".into());
        };
        conn.execute("DELETE FROM pages", []).map_err(|e| format!("clear history: {e}"))?;
        conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);").ok();
        self.visits_since_prune = 0;
        self.wal.note_cleared();
        self.evict_index();
        Ok(())
    }

    fn reconcile_coverage(&mut self) {
        let loaded_len = match &self.index {
            IndexState::Loaded { index, coverage: Coverage::Partial, .. } => index.size(),
            _ => return,
        };
        let Some(conn) = self.conn.as_ref() else { return };
        let db_count = conn
            .query_row("SELECT count(*) FROM pages", [], |r| r.get::<_, i64>(0))
            .map(|n| n.max(0) as usize)
            .unwrap_or(usize::MAX);
        if db_count == loaded_len {
            step_index(&mut self.index, IndexEvent::SetCoverage(Coverage::Complete));
        } else if db_count <= MAX_INDEX_PAGES {
            // Remaining rows fit completely in RAM; unload so the next search reloads as Complete.
            step_index(&mut self.index, IndexEvent::Evict);
        }
    }

    fn load_index(&mut self, now: Instant) {
        let mut idx = PageIndex::default();
        let mut coverage = Coverage::Complete;
        let limit = (MAX_INDEX_PAGES + 1) as i64;
        if let Some(conn) = self.conn.as_ref()
            && let Ok(mut stmt) = conn.prepare(
            "SELECT id, url, title, visits, typed, visited FROM pages ORDER BY visited DESC, id DESC LIMIT ?1",
        ) && let Ok(rows) = stmt.query_map([limit], row_to_visit)
        {
            for (id, visit) in rows.flatten() {
                if idx.size() >= MAX_INDEX_PAGES {
                    coverage = Coverage::Partial;
                    break;
                }
                idx.set(id, &visit);
            }
        }
        idx.shrink_to_fit();
        step_index(&mut self.index, IndexEvent::Load { index: idx, coverage, now });
        self.shrink_sqlite();
    }

    fn prune(&mut self, room: usize) {
        let keep = MAX_PAGES.saturating_sub(room);
        let now = now_ms();
        let Some(conn) = self.conn.as_mut() else { return };
        let mut scored: Vec<(i64, f64, i64)> = Vec::new();
        if let Ok(mut stmt) = conn.prepare("SELECT id, visits, typed, visited FROM pages")
            && let Ok(rows) = stmt.query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
            })
        {
            for (id, visits, typed, visited) in rows.flatten() {
                scored.push((id, frequency(visits, typed) * recency(visited, now), visited));
            }
        }
        if scored.len() <= keep {
            conn.release_memory().ok();
            return;
        }
        // Partition the lowest `drop_count` in O(n), then sort only those (the index drops them in
        // this order) instead of sorting every page. The id tie-break makes the order total, so
        // the cut is deterministic when scores and visit times tie.
        let cmp = |a: &(i64, f64, i64), b: &(i64, f64, i64)| {
            a.1.total_cmp(&b.1)
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.0.cmp(&b.0))
        };
        let drop_count = scored.len() - keep;
        if drop_count < scored.len() {
            scored.select_nth_unstable_by(drop_count, cmp);
            scored.truncate(drop_count);
        }
        scored.sort_unstable_by(cmp);
        let drop_ids: Vec<i64> = scored.into_iter().map(|(id, _, _)| id).collect();
        let committed = if let Ok(tx) = conn.transaction() {
            if let Ok(mut stmt) = tx.prepare("DELETE FROM pages WHERE id = ?1") {
                for id in &drop_ids {
                    stmt.execute([id]).ok();
                }
            }
            tx.commit().is_ok()
        } else {
            false
        };
        if committed {
            self.visits_since_prune = 0;
            if let IndexState::Loaded { index, .. } = &mut self.index {
                for id in drop_ids {
                    index.remove(id);
                }
            }
            self.reconcile_coverage();
            self.wal.note_write(&self.path, drop_count);
        }
        self.shrink_sqlite();
    }
}

impl Drop for HistoryStore {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.wal.close_off_ui(conn);
        }
    }
}

fn scan_cold_rows(conn: &Connection, query: &Query, push: &mut dyn FnMut(i64, &PageVisit)) {
    let max_chars = query.words.iter().map(|w| w.chars().count()).max().unwrap_or(0);
    if max_chars < MIN_COLD_QUERY_LEN {
        return;
    }
    let ascii_needle = query
        .words
        .iter()
        .filter(|w| w.is_ascii())
        .map(|w| w.trim_end_matches('/'))
        .filter(|w| w.len() >= MIN_COLD_QUERY_LEN)
        .max_by_key(|w| w.len());
    if let Some(needle) = ascii_needle {
        // Filter against canonical `key` (strips `http(s)://` and `www.`) so scheme chars never match every row.
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, url, title, visits, typed, visited FROM pages
             WHERE instr(lower(key), ?1) > 0 OR instr(lower(title), ?1) > 0",
        ) && let Ok(rows) = stmt.query_map([needle], row_to_visit)
        {
            for (id, visit) in rows.flatten() {
                push(id, &visit);
            }
        }
    } else if let Ok(mut stmt) =
        conn.prepare("SELECT id, url, title, visits, typed, visited FROM pages")
        && let Ok(rows) = stmt.query_map([], row_to_visit)
    {
        for (id, visit) in rows.flatten() {
            push(id, &visit);
        }
    }
}

fn row_to_visit(row: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, PageVisit)> {
    Ok((
        row.get(0)?,
        PageVisit {
            url: row.get(1)?,
            title: row.get(2)?,
            visits: row.get(3)?,
            typed: row.get(4)?,
            visited: row.get(5)?,
        },
    ))
}
