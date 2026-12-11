//! Atomic commit, bounded retry counter, and blank-default clearing for the Official Desktop
//! first-run seed (`crates/opencode-storage/src/native/seed`).

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::Value;

use super::{
    ATTEMPTS_KEY, Collected, MAX_SEED_ATTEMPTS, META_NS, SETTINGS_WINDOW_ID, SeedBundle,
    SeedOutcome,
};
use crate::native::{boot_record, schema, sql};

/// Ensures the target SQLite database and existing sidecar files are owner-only (`0o600`) on
/// Unix before committing migrated credentials (covers both fresh creation and retry launches).
#[cfg(unix)]
fn ensure_private_db_files(conn: &Connection) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(db_path) = conn.path().filter(|p| !p.is_empty()) else {
        return Ok(());
    };
    for suffix in ["", "-wal", "-shm"] {
        let p = std::path::PathBuf::from([db_path, suffix].concat());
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

/// Returns how many prior failed seed attempts are recorded in `rune.storage`.
pub(crate) fn prior_attempts(conn: &Connection) -> u32 {
    conn.query_row(
        "SELECT value FROM state WHERE name = ?1 AND key = ?2",
        [META_NS, ATTEMPTS_KEY],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|s| s.parse::<u32>().ok())
    .unwrap_or(0)
}

fn record_attempt(conn: &mut Connection, settle_flags: u32, now_ms: i64, why: String) -> SeedOutcome {
    let next = prior_attempts(conn).saturating_add(1);
    let exhausted = next >= MAX_SEED_ATTEMPTS;
    let commit_res = (|| -> rusqlite::Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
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
        tx.commit()
    })();
    let settled = exhausted && commit_res.is_ok();
    let suffix = match (exhausted, commit_res) {
        (true, Ok(())) => format!("giving up after {next}/{MAX_SEED_ATTEMPTS} launches; official Desktop data untouched"),
        (true, Err(e)) => format!("exhausted {next}/{MAX_SEED_ATTEMPTS} launches, but recording settled flag failed: {e}"),
        (false, Ok(())) => format!("attempt {next}/{MAX_SEED_ATTEMPTS}; will retry on next launch"),
        (false, Err(e)) => format!("attempt {next}/{MAX_SEED_ATTEMPTS} (counter update failed: {e}); will retry"),
    };
    let report = format!("seed from Desktop deferred ({why}); {suffix}");
    SeedOutcome::Failed { settled, reason: why, report }
}

/// On a retry launch (`prior_attempts > 0`), clears ONLY strictly blank default rows written by
/// a prior locked launch (a single empty Home window with no tabs, no closed tabs, no closed
/// drafts, and no draft documents; or a genuinely empty `server` row) when the incoming bundle
/// provides replacements. Malformed JSON is NEVER treated as empty.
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
    if bundle.has_server {
        let map_empty = |v: &Value, k: &str| match v.get(k) {
            None | Some(Value::Null) => true,
            Some(Value::Object(m)) => m.is_empty(),
            _ => false,
        };
        let srv_blank = tx
            .query_row("SELECT value FROM state WHERE name = 'opencode.global.dat' AND key = 'server'", [], |r| r.get::<_, String>(0))
            .optional()?
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .is_some_and(|v| {
                v.is_object()
                    && v.get("list").is_none_or(|l| l.as_array().is_some_and(Vec::is_empty))
                    && v.get("usedProjectIDs")
                        .is_none_or(|u| u.as_object().is_some_and(|m| m.values().all(|a| a.as_array().is_some_and(Vec::is_empty))))
                    && v.get("closedProjectIDs")
                        .is_none_or(|u| u.as_object().is_some_and(|m| m.values().all(|a| a.as_array().is_some_and(Vec::is_empty))))
                    && map_empty(&v, "hidden")
                    && map_empty(&v, "lastProjectID")
                    && map_empty(&v, "hostnames")
                    && map_empty(&v, "projects")
            });
        if srv_blank {
            tx.execute("DELETE FROM state WHERE name = 'opencode.global.dat' AND key = 'server'", [])?;
        }
    }
    Ok(())
}

/// Writes what [`super::collect`] read inside ONE atomic transaction (migrated rows, drafts,
/// blobs, frames, boot record, and `settle_flags` commit together). Never swallows commit errors.
pub(crate) fn commit(conn: &mut Connection, collected: Collected, settle_flags: u32, now_ms: i64) -> SeedOutcome {
    let (dir, bundle) = match collected {
        Collected::NoSource => {
            let res = (|| -> rusqlite::Result<()> {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute("DELETE FROM state WHERE name = ?1 AND key = ?2", [META_NS, ATTEMPTS_KEY])?;
                schema::set_flags(&tx, settle_flags)?;
                tx.commit()
            })();
            return match res {
                Ok(()) => SeedOutcome::NoSource { settled: true, error: None },
                Err(e) => SeedOutcome::NoSource { settled: false, error: Some(format!("couldn't settle empty seed: {e}")) },
            };
        }
        Collected::Failed(why) => return record_attempt(conn, settle_flags, now_ms, why),
        Collected::Bundle { dir, bundle } => (dir, *bundle),
    };

    #[cfg(unix)]
    if let Err(why) = ensure_private_db_files(conn) {
        return record_attempt(conn, settle_flags, now_ms, why);
    }

    let is_retry = prior_attempts(conn) > 0;
    type CommitRows = (Vec<(String, String, String)>, bool);
    let commit = (|| -> rusqlite::Result<CommitRows> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if is_retry {
            clear_blank_retry_defaults(&tx, &bundle)?;
        }
        let import_windows = !is_retry
            || tx
                .query_row("SELECT 1 FROM state WHERE name = 'opencode.settings' AND key = 'windowIds'", [], |_| Ok(()))
                .optional()?
                .is_none();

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
            }
        }
        if let Some(sf) = &bundle.settings_frame
            && tx.query_row("SELECT 1 FROM window_state WHERE id = ?1", [SETTINGS_WINDOW_ID], |_| Ok(())).optional()?.is_none()
        {
            sql::put_window(&tx, SETTINGS_WINDOW_ID, Some(sf), now_ms)?;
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
        Err(e) => record_attempt(conn, settle_flags, now_ms, format!("commit failed: {e}")),
    }
}