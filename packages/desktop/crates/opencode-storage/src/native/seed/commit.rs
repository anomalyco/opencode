//! Atomic commit, bounded retry counter, and blank-default clearing for the Official Desktop
//! first-run seed (`crates/opencode-storage/src/native/seed`).

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::Value;

use super::{
    ATTEMPTS_KEY, Collected, MAX_SEED_ATTEMPTS, META_NS, SETTINGS_LOGICAL_FRAME_KEY,
    SETTINGS_WINDOW_ID, SeedBundle, SeedFailure, SeedOutcome, merge,
};
use crate::native::{boot_record, schema, sql};

/// Ensures the target SQLite database and existing sidecar files are owner-only (`0o600`) on
/// Unix before committing migrated credentials (covers both fresh creation and retry launches).
#[cfg(unix)]
fn ensure_private_db_files(conn: &Connection) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt as _};
    use std::path::Path;
    // Connection::path returns None for non-UTF-8 paths, which still need private permissions.
    let bytes: Vec<u8> = conn.query_row("SELECT coalesce(CAST(file AS BLOB), x'') FROM pragma_database_list WHERE name = 'main'", [], |r| r.get(0))
        .map_err(|e| format!("locate Rune database: {e}"))?;
    if bytes.is_empty() { return Ok(()) }
    let db = Path::new(OsStr::from_bytes(&bytes));
    for suffix in ["", "-wal", "-shm"] {
        let p = super::snapshot::sidecar(db, suffix);
        let meta = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("stat {}: {e}", p.display())),
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!("{}: refusing to seed non-regular database file", p.display()));
        }
        if meta.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("chmod 0600 {}: {e}", p.display()))?;
            let after = std::fs::symlink_metadata(&p)
                .map_err(|e| format!("re-stat {}: {e}", p.display()))?;
            if after.permissions().mode() & 0o077 != 0 {
                return Err(format!("{}: database file permissions remain group/world accessible", p.display()));
            }
        }
    }
    Ok(())
}

/// Presence marks a retry, including zero permanent failures after an OS lock.
pub(crate) fn prior_attempts(conn: &Connection) -> rusqlite::Result<Option<u32>> {
    conn.query_row(
        "SELECT value FROM state WHERE name = ?1 AND key = ?2",
        [META_NS, ATTEMPTS_KEY],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map(|value| value.map(|s| s.parse().unwrap_or(0)))
}

fn record_attempt(conn: &mut Connection, settle_flags: u32, now_ms: i64, failure: SeedFailure) -> SeedOutcome {
    let (why, permanent) = match failure {
        SeedFailure::Transient(why) => (why, false),
        SeedFailure::Invalid(why) => (why, true),
    };
    let result = (|| -> rusqlite::Result<(u32, bool)> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let next = prior_attempts(&tx)?.unwrap_or(0).saturating_add(u32::from(permanent));
        let exhausted = permanent && next >= MAX_SEED_ATTEMPTS;
        if exhausted {
            tx.execute("DELETE FROM state WHERE name = ?1 AND key = ?2", [META_NS, ATTEMPTS_KEY])?;
            schema::set_flags(&tx, settle_flags)?;
        } else {
            tx.execute(
                "INSERT INTO state (name, key, value, updated_at) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (name, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                (META_NS, ATTEMPTS_KEY, next.to_string(), now_ms),
            )?;
        }
        tx.commit()?;
        Ok((next, exhausted))
    })();
    let settled = matches!(result, Ok((_, true)));
    let suffix = match result {
        Ok((next, true)) => format!("giving up after {next} content failures; official Desktop data untouched"),
        Ok((next, false)) if permanent => format!("content failure {next}/{MAX_SEED_ATTEMPTS}; will retry on next launch"),
        Ok(_) => "temporary failure; will retry on next launch".into(),
        Err(e) => format!("could not record retry marker: {e}; will retry"),
    };
    let report = format!("seed from Desktop deferred ({why}); {suffix}");
    SeedOutcome::Failed { settled, reason: why, report }
}

/// Remove a prior launch's blank Home window only when the import supplies replacements.
fn clear_blank_retry_defaults(tx: &Transaction<'_>, bundle: &SeedBundle) -> rusqlite::Result<()> {
    let json_empty_arr = |ns: &str, key: &str| -> rusqlite::Result<bool> {
        let raw: Option<String> = tx
            .query_row("SELECT value FROM state WHERE name = ?1 AND key = ?2", [ns, key], |r| r.get(0))
            .optional()?;
        Ok(match raw {
            None => true,
            Some(s) => serde_json::from_str::<Value>(&s).ok().and_then(|v| v.as_array().map(Vec::is_empty)) == Some(true),
        })
    };
    if bundle.window_count > 0 {
        let win_ids: Option<Vec<String>> = tx
            .query_row(
                "SELECT value FROM state WHERE name = 'opencode.settings' AND key = 'windowIds'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok());
        if let Some(ids) = win_ids
            && ids.len() == 1
        {
            let ns = crate::window_namespace(&ids[0]);
            let tabs_empty = json_empty_arr(&ns, "tabs")?;
            let closed_empty = json_empty_arr(&ns, "tabs.closed")?;
            let closed_drafts_empty = json_empty_arr(&ns, "rune.closedDrafts")?;
            let snoozed_empty = json_empty_arr(&ns, "rune.snoozedTabs")?;
            let no_url = tx
                .query_row("SELECT value FROM state WHERE name = ?1 AND key = 'lastActiveUrl'", [&ns], |r| r.get::<_, String>(0))
                .optional()?
                .is_none_or(|u| u == "\"/\"" || u == "null");
            let has_draft_doc = tx
                .query_row(
                    "SELECT 1 FROM document WHERE key >= ?1 AND key < ?2 LIMIT 1",
                    [format!("{ns}:draft:"), format!("{ns}:draft;")],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if tabs_empty && closed_empty && closed_drafts_empty && snoozed_empty && no_url && !has_draft_doc {
                tx.execute("DELETE FROM state WHERE name = 'opencode.settings' AND key = 'windowIds'", [])?;
                tx.execute("DELETE FROM state WHERE name = ?1", [&ns])?;
                tx.execute("DELETE FROM window_state WHERE id = ?1", [&ids[0]])?;
                let snap_empty = tx
                    .query_row(
                        "SELECT value FROM state WHERE name = 'opencode.global.dat' AND key = 'navigation.list-snapshot'",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .is_some_and(|v| {
                        v.get("keys").is_none_or(|k| k.as_array().is_some_and(Vec::is_empty))
                            && v.get("sessions").is_none_or(|s| s.as_array().is_some_and(Vec::is_empty))
                    });
                if snap_empty {
                    tx.execute("DELETE FROM state WHERE name = 'opencode.global.dat' AND key = 'navigation.list-snapshot'", [])?;
                }
            }
        }
    }
    Ok(())
}

/// Writes what [`super::collect`] read inside ONE atomic transaction (migrated rows, drafts,
/// blobs, frames, boot record, and `settle_flags` commit together). Never swallows commit errors.
pub(crate) fn commit(conn: &mut Connection, collected: Collected, settle_flags: u32, now_ms: i64) -> SeedOutcome {
    let (dir, mut bundle) = match collected {
        Collected::NoSource => {
            let res = (|| -> rusqlite::Result<bool> {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if prior_attempts(&tx)?.is_some() {
                    // A previously seen profile can disappear while a redirected home is offline.
                    return Ok(false);
                }
                schema::set_flags(&tx, settle_flags)?;
                tx.commit()?;
                Ok(true)
            })();
            return match res {
                Ok(true) => SeedOutcome::NoSource,
                Ok(false) => record_attempt(conn, settle_flags, now_ms, SeedFailure::Transient("previous Desktop profile is unavailable".into())),
                Err(e) => {
                    let why = format!("couldn't settle empty seed: {e}");
                    SeedOutcome::Failed { settled: false, reason: why.clone(), report: why }
                }
            };
        }
        Collected::Failed(why) => return record_attempt(conn, settle_flags, now_ms, why),
        Collected::Bundle { dir, bundle } => (dir, *bundle),
    };

    #[cfg(unix)]
    if let Err(why) = ensure_private_db_files(conn) {
        return record_attempt(conn, settle_flags, now_ms, SeedFailure::Transient(why));
    }

    type CommitRows = (Vec<(String, String, String)>, bool);
    let commit = (|| -> rusqlite::Result<CommitRows> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let is_retry = prior_attempts(&tx)?.is_some();
        if is_retry {
            clear_blank_retry_defaults(&tx, &bundle)?;
        }
        let import_windows = !is_retry || merge::windows(&tx, &mut bundle)?;

        let mut inserted = Vec::new();
        for (key, value) in &bundle.global_docs {
            let (stored, chunks) = sql::encode_text(value);
            for (cid, cdata) in &chunks {
                sql::insert_blob(&tx, cid, cdata, now_ms)?;
            }
            tx.execute("INSERT INTO document (key, value) VALUES (?1, ?2) ON CONFLICT DO NOTHING", (key, stored))?;
        }
        for (name, key, value) in &bundle.global_rows {
            if tx.execute(
                "INSERT INTO state (name, key, value, updated_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
                (name, key, value, now_ms),
            )? > 0
            {
                inserted.push((name.clone(), key.clone(), value.clone()));
            } else if is_retry && merge::supported(name, key) {
                let current: String = tx.query_row("SELECT value FROM state WHERE name = ?1 AND key = ?2", (name, key), |r| r.get(0))?;
                if let Some(merged) = merge::global(name, key, &current, value)
                    && merged != current
                {
                    tx.execute("UPDATE state SET value = ?3, updated_at = ?4 WHERE name = ?1 AND key = ?2", (name, key, &merged, now_ms))?;
                    inserted.push((name.clone(), key.clone(), merged));
                }
            }
        }
        if let Some(sf) = &bundle.settings_frame
            && tx.query_row("SELECT 1 FROM window_state WHERE id = ?1", [SETTINGS_WINDOW_ID], |_| Ok(())).optional()?.is_none()
        {
            sql::put_window(&tx, SETTINGS_WINDOW_ID, Some(sf), now_ms)?;
            tx.execute(
                "INSERT INTO state (name, key, value, updated_at) VALUES ('opencode.settings', ?1, 'true', ?2) ON CONFLICT (name, key) DO UPDATE SET value = 'true', updated_at = excluded.updated_at",
                (SETTINGS_LOGICAL_FRAME_KEY, now_ms),
            )?;
            inserted.push(("opencode.settings".into(), SETTINGS_LOGICAL_FRAME_KEY.into(), "true".into()));
        }
        if import_windows {
            for (id, data) in &bundle.window_blobs {
                sql::insert_blob(&tx, id, data, now_ms)?;
            }
            for (key, value) in &bundle.window_docs {
                let (stored, chunks) = sql::encode_text(value);
                for (cid, cdata) in &chunks {
                    sql::insert_blob(&tx, cid, cdata, now_ms)?;
                }
                tx.execute("INSERT INTO document (key, value) VALUES (?1, ?2) ON CONFLICT DO NOTHING", (key, stored))?;
            }
            for (name, key, value) in &bundle.window_rows {
                if tx.execute(
                    "INSERT INTO state (name, key, value, updated_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
                    (name, key, value, now_ms),
                )? > 0
                {
                    inserted.push((name.clone(), key.clone(), value.clone()));
                }
            }
            for (id, frame) in &bundle.frames {
                if tx.query_row("SELECT 1 FROM window_state WHERE id = ?1", [id], |_| Ok(())).optional()?.is_none() {
                    sql::put_window(&tx, id, Some(frame), now_ms)?;
                }
            }
        }
        tx.execute("DELETE FROM state WHERE name = ?1 AND key = ?2", [META_NS, ATTEMPTS_KEY])?;
        boot_record::rebuild(&tx)?;
        schema::set_flags(&tx, settle_flags)?;

        // Opt-in crash-recovery proof hook (strictly requires RUNE_DIRS_ROOT).
        if std::env::var_os("RUNE_DIRS_ROOT").is_some_and(|v| !v.is_empty())
            && std::env::var_os("RUNE_TEST_SEED_CRASH_BEFORE_COMMIT").is_some_and(|v| v == "1")
        {
            std::process::exit(99);
        }

        tx.commit()?;
        Ok((inserted, import_windows))
    })();

    match commit {
        Ok((inserted, imported_windows)) => {
            let dropped = if imported_windows { bundle.dropped_drafts } else { 0 };
            let mut report = bundle.notes;
            report.push(format!(
                "seeded {} state rows, {} docs, {} blobs, {} frames ({} windows, settings_frame={}, imported_windows={}, {} dropped drafts) from {}",
                inserted.len(),
                bundle.global_docs.len() + if imported_windows { bundle.window_docs.len() } else { 0 },
                if imported_windows { bundle.window_blobs.len() } else { 0 },
                if imported_windows { bundle.frames.len() } else { 0 },
                bundle.window_count,
                bundle.settings_frame.is_some(),
                imported_windows,
                dropped,
                dir.display()
            ));
            SeedOutcome::Seeded { rows: inserted, dropped_drafts: dropped, source_dir: dir, report }
        }
        Err(e) => record_attempt(conn, settle_flags, now_ms, SeedFailure::Transient(format!("commit failed: {e}"))),
    }
}