//! Session metadata paired with offline `rune.copy` rows so full-text search can keep unloaded,
//! offline, and archived cached sessions without adding a schema migration or inflating the boot
//! record.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Non-boot `state` namespace keyed by `"{server}\n{session}"` (bounded to retained `rune.copy`
/// rows).
pub const NAMESPACE: &str = "rune.search.meta";

/// Cached session fields mirrored into `search_meta` for fallback ranking and archived filtering.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub title: String,
    #[serde(default)]
    pub project_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub archived: bool,
}

/// Returns the `state` key for `(server, session)` inside [`NAMESPACE`].
pub fn key(server: &str, session: &str) -> String {
    format!("{server}\n{session}")
}

fn update_rows(tx: &Connection, server: &str, session: &str, meta: &SessionMeta) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "UPDATE search_meta SET title=?1, project_dir=?2, parent_id=?3, archived=?4
         WHERE server=?5 AND session_id=?6
           AND (title!=?1 OR project_dir!=?2 OR parent_id IS NOT ?3 OR archived!=?4)",
    )?
    .execute(params![
        meta.title,
        meta.project_dir,
        meta.parent_id,
        i64::from(meta.archived),
        server,
        session,
    ])?;
    Ok(())
}

/// Applies the stored [`SessionMeta`] (if any) to `search_meta` rows for `(server, session)` after
/// indexing new or changed messages.
pub(super) fn apply_to_session(tx: &Connection, server: &str, session: &str) -> rusqlite::Result<()> {
    let raw: Option<String> = tx
        .prepare_cached("SELECT value FROM state WHERE name=?1 AND key=?2")?
        .query_row(params![NAMESPACE, key(server, session)], |r| r.get(0))
        .optional()?;
    let Some(meta) = raw.as_deref().and_then(|s| serde_json::from_str::<SessionMeta>(s).ok()) else {
        return Ok(());
    };
    update_rows(tx, server, session, &meta)
}

/// Mirrors a committed [`NAMESPACE`] write or delete into existing `search_meta` rows without
/// touching `search_fts`. Never lets a corrupt derived `search_meta` page fail a state commit
/// unless SQLite already rolled back the enclosing transaction.
pub(crate) fn sync_rows(tx: &Connection, state_key: &str, value: Option<&str>) -> rusqlite::Result<()> {
    let Some((server, session)) = state_key.split_once('\n') else {
        return Ok(());
    };
    let meta = value
        .and_then(|s| serde_json::from_str::<SessionMeta>(s).ok())
        .unwrap_or_default();
    let res = super::index::schema_ready(tx).and_then(|ready| {
        if ready {
            update_rows(tx, server, session, &meta)
        } else {
            Ok(())
        }
    });
    match res {
        Err(e) if tx.is_autocommit() => Err(e),
        _ => Ok(()),
    }
}
