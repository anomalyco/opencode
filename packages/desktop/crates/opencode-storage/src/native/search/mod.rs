//! Search only becomes available after actual frame presentation. A migration failure
//! rolls back without taking the authoritative stores offline.
mod tokenizer;
pub(crate) mod index;
pub(crate) mod query;
pub use query::{Coverage, Hit, Scope, SearchSurface};

#[derive(Default)]
pub(crate) enum State { #[default] BeforeFrame, Ready(Work), Unavailable(String) }

pub(crate) enum Work { Pending, Cooling, Drained }

impl State {
    /// Marks search work dirty and coalesces background indexing until the cooldown timer fires
    /// (or an active search query promotes it). Returns `true` when the writer should arm the timer.
    pub(crate) fn changed(&mut self) -> bool {
        match self {
            Self::Ready(work @ (Work::Drained | Work::Cooling)) => {
                *work = Work::Cooling;
                true
            }
            _ => false,
        }
    }

    /// Promotes cooled dirty work to `Pending` (timer fired or active search query arrived).
    pub(crate) fn promote(&mut self) {
        if let Self::Ready(work @ Work::Cooling) = self {
            *work = Work::Pending;
        }
    }

    pub(crate) fn has_work(&self) -> bool {
        matches!(self, Self::Ready(Work::Pending | Work::Cooling))
    }
}

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::schema::{self, FLAG_BITS, FLAG_MASK};

/// FTS5 segment-merge parameters (`automerge=8`, `crisismerge=32` halve incremental merge write
/// amplification versus the `4`/`16` defaults while keeping the 4× ratio intact). `pgsz` is
/// intentionally left at SQLite's default (`4050` in modern FTS5): four ~4065 B leaf rows pack
/// cleanly into one 16 KiB SQLite page, whereas `4096` (~4111 B/row) drops to 3 leaves/page.
const FTS_TUNING: [(&str, i64); 2] = [
    ("automerge", 8),
    ("crisismerge", 32),
];

/// Applies [`FTS_TUNING`] via FTS5's special `(search_fts, rank)` configuration-command syntax
/// only when `search_fts_config` differs, so already-tuned databases write zero SQLite pages.
///
/// Called inside the schema-2 migration transaction in [`initialize`], and lazily once per
/// connection inside [`index::step`]'s first FTS5 write transaction for existing schema-2
/// profiles (so `initialize` never writes WAL frames when `user_version` is unchanged and idle
/// opens remain zero-write).
pub(super) fn ensure_tuned(c: &Connection) -> rusqlite::Result<()> {
    let mut missing = [false; FTS_TUNING.len()];
    {
        let mut read = c.prepare_cached("SELECT CAST(v AS INTEGER) FROM search_fts_config WHERE k = ?1")?;
        for (slot, &(key, target)) in missing.iter_mut().zip(&FTS_TUNING) {
            let current = read.query_row([key], |r| r.get::<_, Option<i64>>(0)).optional()?.flatten();
            *slot = current != Some(target);
        }
    }
    for (needs, &(key, target)) in missing.into_iter().zip(&FTS_TUNING) {
        if needs {
            c.prepare_cached("INSERT INTO search_fts(search_fts, rank) VALUES (?1, ?2)")?
                .execute(params![key, target])?;
        }
    }
    Ok(())
}

/// Whose the file is, for schema 2: made by this open, or found (an existing profile, which is
/// this build's when it has its journal).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Made,
    Found,
}

/// Registers the tokenizer and brings the file to schema 2; false when it stays at 1 (a profile
/// from before the journal, the switch off: `schema::upgrade_existing`).
pub(crate) fn initialize(c: &mut Connection, now: i64, origin: Origin) -> rusqlite::Result<bool> {
    tokenizer::register(c)?;
    let version = schema::user_version(c)?;
    if version >> FLAG_BITS == schema::SCHEMA_VERSION { return Ok(true) }
    if version >> FLAG_BITS != schema::BASE_SCHEMA { return Err(rusqlite::Error::InvalidQuery) }
    if origin == Origin::Found && super::journal::location(c)?.is_none() && !schema::upgrade_existing() { return Ok(false) }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Schema 2's tables at version 1: an older build opened the file since and set its version
    // back. Its writes aren't indexed, so the derived tables go and are made again.
    let again: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'search_meta')", [], |r| r.get(0))?;
    if again {
        tx.execute_batch("DROP TABLE IF EXISTS search_fts; DROP TABLE IF EXISTS search_meta; DROP INDEX IF EXISTS blob_by_touch; DELETE FROM migration WHERE id = '20261114000000_storage-search';")?;
    }
    tx.execute_batch(include_str!("migrate.sql"))?;
    ensure_tuned(&tx)?;
    tx.execute("INSERT INTO migration(id,time_completed) VALUES ('20261114000000_storage-search',?1)", [now])?;
    tx.pragma_update(None, "user_version", (schema::SCHEMA_VERSION << FLAG_BITS) | (version & FLAG_MASK))?;
    tx.commit()?;
    Ok(true)
}
