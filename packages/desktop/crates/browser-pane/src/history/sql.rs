//! SQLite statement helpers, row decoding, and cold-row sequential scan for [`super::HistoryStore`].

use rusqlite::{Connection, Params, Row, ToSql, params};

use super::page::PageVisit;
use super::search::{ColdFilter, ColdRow, Query};

/// Minimum longest query word length (scalar values) before running a synchronous cold SQLite scan,
/// so 1-2 character omnibox typing never stalls the UI thread over 40k cold rows.
const MIN_COLD_QUERY_LEN: usize = 3;

/// Inclusive `(visited, id)` upper bound on rows in `pages` that may sit outside `PageIndex`.
pub(super) type ColdCutoff = (i64, i64);

/// Whether the loaded `PageIndex` holds every row in `history.sqlite` or only a subset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Coverage {
    Complete,
    /// Every row in `pages` with `(visited, id) > cold_max` is indexed in `PageIndex` as of
    /// `PRAGMA data_version == data_version` (invalidated if another connection commits).
    Partial { cold_max: ColdCutoff, data_version: i64 },
    /// Partial without a contiguous recency cutoff (e.g. external write, decode/write error).
    PartialUnbounded,
}

pub(super) fn query_row_cached<T, P, F>(conn: &Connection, sql: &str, params: P, f: F) -> rusqlite::Result<T>
where
    P: Params,
    F: FnOnce(&Row<'_>) -> rusqlite::Result<T>,
{
    conn.prepare_cached(sql)?.query_row(params, f)
}

pub(super) fn execute_cached<P: Params>(conn: &Connection, sql: &str, params: P) -> rusqlite::Result<usize> {
    conn.prepare_cached(sql)?.execute(params)
}

pub(super) fn data_version(conn: &Connection) -> Option<i64> {
    query_row_cached(conn, "PRAGMA data_version", [], |r| r.get(0)).ok()
}

pub(super) fn row_to_visit(row: &Row<'_>) -> rusqlite::Result<(i64, PageVisit)> {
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

const COLD_ASCII: &str = "SELECT id, url, title, visits, typed, visited FROM pages WHERE instr(lower(key), ?1) > 0 OR instr(lower(title), ?1) > 0";
const COLD_ASCII_CUT: &str = "SELECT id, url, title, visits, typed, visited FROM pages NOT INDEXED WHERE (visited, id) <= (?2, ?3) AND (instr(lower(key), ?1) > 0 OR instr(lower(title), ?1) > 0)";
const COLD_EXACT: &str = "SELECT id, url, title, visits, typed, visited FROM pages WHERE instr(key, ?1) > 0 OR instr(title, ?1) > 0";
const COLD_EXACT_CUT: &str = "SELECT id, url, title, visits, typed, visited FROM pages NOT INDEXED WHERE (visited, id) <= (?2, ?3) AND (instr(key, ?1) > 0 OR instr(title, ?1) > 0)";
const COLD_ALL: &str = "SELECT id, url, title, visits, typed, visited FROM pages";
const COLD_ALL_CUT: &str = "SELECT id, url, title, visits, typed, visited FROM pages NOT INDEXED WHERE (visited, id) <= (?1, ?2)";

pub(super) fn scan_cold_rows(conn: &Connection, coverage: Coverage, query: &Query, push: &mut dyn FnMut(ColdRow<'_>)) -> bool {
    if coverage == Coverage::Complete || query.words.iter().map(|w| w.chars().count()).max().unwrap_or(0) < MIN_COLD_QUERY_LEN {
        return false;
    }
    let (cutoff, degraded) = match coverage {
        Coverage::Partial { cold_max, data_version: ver } if data_version(conn) == Some(ver) => (Some(cold_max), false),
        Coverage::Partial { .. } => (None, true),
        Coverage::PartialUnbounded | Coverage::Complete => (None, false),
    };
    // Filter against canonical `key` (strips `http(s)://` and `www.`) so scheme chars never match
    // every row. Bounded queries use `NOT INDEXED` so SQLite evaluates `(visited, id) <= (v, id)`
    // before `lower`/`instr` on a single sequential table scan; with `cache_size = -256` and
    // `mmap_size = 0`, walking non-covering `idx_pages_visited` over up to 40k cold rows thrashes
    // random rowid lookups (especially after `HashMap`-ordered imports in `add`).
    match (query.cold_filter(MIN_COLD_QUERY_LEN), cutoff) {
        (ColdFilter::AsciiLower(n), Some((v, id))) => run_cold_query(conn, COLD_ASCII_CUT, params![n, v, id], push),
        (ColdFilter::AsciiLower(n), None) => run_cold_query(conn, COLD_ASCII, params![n], push),
        (ColdFilter::Exact(n), Some((v, id))) => run_cold_query(conn, COLD_EXACT_CUT, params![n, v, id], push),
        (ColdFilter::Exact(n), None) => run_cold_query(conn, COLD_EXACT, params![n], push),
        (ColdFilter::None, Some((v, id))) => run_cold_query(conn, COLD_ALL_CUT, params![v, id], push),
        (ColdFilter::None, None) => run_cold_query(conn, COLD_ALL, &[], push),
    }
    degraded
}

fn run_cold_query(conn: &Connection, sql: &str, bind: &[&dyn ToSql], push: &mut dyn FnMut(ColdRow<'_>)) {
    let Ok(mut stmt) = conn.prepare_cached(sql) else { return };
    let Ok(mut rows) = stmt.query(bind) else { return };
    while let Ok(Some(row)) = rows.next() {
        if let Ok(id) = row.get::<_, i64>(0)
            && let Some(url) = row.get_ref(1).ok().and_then(|v| v.as_str().ok())
            && let Some(title) = row.get_ref(2).ok().and_then(|v| v.as_str().ok())
            && let Ok(visits) = row.get::<_, i64>(3)
            && let Ok(typed) = row.get::<_, i64>(4)
            && let Ok(visited) = row.get::<_, i64>(5)
        {
            push(ColdRow { id, url, title, visits, typed, visited });
        }
    }
}
