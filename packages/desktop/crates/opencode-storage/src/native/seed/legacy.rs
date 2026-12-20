//! Read-only overlay for pre-SQLite Official Desktop `*.dat` JSON files (`default.dat` and
//! `opencode.<name>.dat`, `packages/desktop/src/main/storage/legacy.ts:18-97`).
//!
//! Never writes to or deletes files inside Official Desktop's `userData` folder. Supports both
//! pre-SQLite profiles (no `drafts.sqlite` at all) and transition profiles (an early
//! `document`/`blob`-only `drafts.sqlite` beside `.dat` files). When `drafts.sqlite` holds a
//! `state` row for the same `(name, key)`, SQLite always wins.

use std::cell::Cell;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

use super::snapshot::{read_capped, strip_bom};

/// Builds an error message out of line, so the happy path keeps only a call on its error edges.
#[cold]
#[inline(never)]
fn fail(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

const MAX_LEGACY_FILES: usize = 256;
const MAX_LEGACY_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_LEGACY_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Parsed legacy `.dat` namespaces kept in memory for a single seed collection.
#[derive(Default)]
pub(super) struct LegacyStores {
    /// `namespace -> (key -> canonical UTF-8 JSON string)`.
    namespaces: HashMap<String, HashMap<String, String>>,
    /// Window `.dat` files seen, sorted newest-mtime first.
    window_order: Vec<(SystemTime, String)>,
}

/// True when `name` matches Electron's legacy store filename pattern (`legacy.ts:91-93`).
pub(super) fn is_legacy_dat_name(name: &str) -> bool {
    name == "default.dat" || (name.starts_with("opencode.") && name.ends_with(".dat") && name.len() > "opencode..dat".len())
}

/// Quick check whether `dir` contains at least one legacy `.dat` file.
pub(super) fn has_legacy_dat_files(dir: &Path) -> Result<bool, String> {
    let entries = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => {
            return Ok(false);
        }
        Err(e) => return Err(fail(format_args!("read_dir {}: {e}", dir.display()))),
    };
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !is_legacy_dat_name(&name) {
            continue;
        }
        match fs::metadata(entry.path()) {
            Ok(meta) if meta.is_file() => return Ok(true),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(false)
}

impl LegacyStores {
    /// Reads bounded `default.dat` / `opencode.*.dat` files in `dir` read-only.
    /// Skips malformed files with a note; returns I/O errors so an inaccessible profile retries.
    pub(super) fn load(dir: &Path, notes: &mut Vec<String>) -> Result<Self, String> {
        let mut out = Self::default();
        let entries = fs::read_dir(dir).map_err(|e| format!("read legacy directory: {e}"))?;
        let mut candidates: Vec<(SystemTime, String, std::path::PathBuf)> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
            if !is_legacy_dat_name(&name) {
                continue;
            }
            let path = entry.path();
            let meta = match fs::metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("stat {name}: {e}")),
            };
            if !meta.is_file() {
                continue;
            }
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            candidates.push((mtime, name, path));
        }
        // Prioritize core global/settings files first, then newest mtime first so bounded caps
        // never drop `default.dat` or `opencode.global.dat` behind old draft `.dat` files.
        candidates.sort_unstable_by(|a, b| {
            let rank = |n: &str| match n {
                "default.dat" => 0u8,
                "opencode.global.dat" => 1,
                s if s.starts_with("opencode.window.") => 2,
                _ => 3,
            };
            rank(&a.1).cmp(&rank(&b.1)).then_with(|| b.0.cmp(&a.0)).then_with(|| a.1.cmp(&b.1))
        });

        let mut total_bytes = 0usize;
        let mut read_count = 0usize;
        for (mtime, name, path) in candidates {
            if read_count >= MAX_LEGACY_FILES || total_bytes >= MAX_LEGACY_TOTAL_BYTES {
                notes.push(format!("legacy .dat scan reached cap ({MAX_LEGACY_FILES} files / {MAX_LEGACY_TOTAL_BYTES} B)"));
                break;
            }
            let remain = MAX_LEGACY_TOTAL_BYTES.saturating_sub(total_bytes).min(MAX_LEGACY_FILE_BYTES);
            let raw = match read_capped(&path, remain) {
                Ok(Some(s)) => s,
                Ok(None) => continue,
                Err(e) if e.kind() != io::ErrorKind::InvalidData => return Err(format!("read {name}: {e}")),
                Err(e) => {
                    notes.push(format!("skipped legacy {name}: {e}"));
                    continue;
                }
            };
            total_bytes = total_bytes.saturating_add(raw.len());
            read_count += 1;
            let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
                notes.push(format!("skipped unreadable legacy {name}"));
                continue;
            };
            let mut kv = HashMap::with_capacity(map.len());
            for (k, v) in map {
                // `legacy.ts:71`: string values may already hold serialized JSON text; non-string
                // JSON values are serialized verbatim.
                let text = match v {
                    Value::String(s) => strip_bom(s),
                    other => other.to_string(),
                };
                kv.insert(k, text);
            }
            if name.starts_with("opencode.window.") && !kv.is_empty() {
                out.window_order.push((mtime, name.clone()));
            }
            if !kv.is_empty() {
                out.namespaces.insert(name, kv);
            }
        }
        out.window_order.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        Ok(out)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.namespaces.is_empty()
    }

    pub(super) fn get(&self, name: &str, key: &str, max_bytes: usize) -> Option<String> {
        let v = self.namespaces.get(name)?.get(key)?;
        (v.len() <= max_bytes).then(|| v.clone())
    }

    pub(super) fn namespace(&self, name: &str) -> Option<&HashMap<String, String>> {
        self.namespaces.get(name)
    }

    pub(super) fn newest_window_name(&self) -> Option<&str> {
        self.window_order.first().map(|(_, n)| n.as_str())
    }
}

/// Unified read-only view over Official Desktop's `state` table (when present) overlaid with
/// any legacy `.dat` files. SQLite rows always win; byte lengths are checked in SQL before
/// materializing large text blobs.
pub(super) struct OfficialState<'a> {
    conn: Option<&'a Connection>,
    has_state: bool,
    legacy: &'a LegacyStores,
    corrupt_reads: Cell<usize>,
}

impl<'a> OfficialState<'a> {
    pub(super) fn new(conn: Option<&'a Connection>, has_state: bool, legacy: &'a LegacyStores) -> Self {
        Self { conn, has_state, legacy, corrupt_reads: Cell::new(0) }
    }

    pub(super) fn report_skips(&self, notes: &mut Vec<String>) {
        if self.corrupt_reads.get() > 0 {
            notes.push(format!("skipped {} non-text or invalid UTF-8 state values", self.corrupt_reads.get()));
        }
    }

    fn bounded_text(&self, row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<String>> {
        match row.get_ref(idx)? {
            rusqlite::types::ValueRef::Null => return Ok(None), // over the byte limit
            rusqlite::types::ValueRef::Text(bytes) => {
                if let Ok(value) = std::str::from_utf8(bytes) {
                    return Ok(Some(value.strip_prefix('\u{feff}').unwrap_or(value).to_owned()));
                }
            }
            _ => {}
        }
        self.corrupt_reads.set(self.corrupt_reads.get() + 1);
        Ok(None)
    }

    pub(super) fn has_any(&self) -> bool {
        self.has_state || !self.legacy.is_empty()
    }

    /// Reads `(name, key)` if its UTF-8 byte length is `<= max_bytes`.
    /// Checks `LENGTH(CAST(value AS BLOB))` in SQL so oversized values are never copied into RAM.
    /// Exact bound equality is safe for keys containing embedded `\0` bytes.
    pub(super) fn get(&self, name: &str, key: &str, max_bytes: usize) -> Result<Option<String>, String> {
        if let Some(conn) = self.conn
            && self.has_state
        {
            let cap = i64::try_from(max_bytes).unwrap_or(i64::MAX);
            let hit: Option<Option<String>> = conn
                .prepare_cached(
                    "SELECT CASE WHEN typeof(value) != 'text' THEN 0 WHEN LENGTH(CAST(value AS BLOB)) <= ?3 THEN value ELSE NULL END \
                     FROM state WHERE name = ?1 AND key = ?2",
                )
                .and_then(|mut s| s.query_row((name, key, cap), |r| self.bounded_text(r, 0)).optional())
                .map_err(|e| fail(format_args!("read state({name}, {key}): {e}")))?;
            if let Some(opt) = hit {
                // Row existed in SQLite (even if oversized, do NOT fall back to a stale `.dat` file).
                return Ok(opt);
            }
        }
        Ok(self.legacy.get(name, key, max_bytes))
    }

    /// Returns true if `(name, key)` exists in SQLite `state` or legacy `.dat` (regardless of size/validity).
    pub(super) fn exists(&self, name: &str, key: &str) -> Result<bool, String> {
        if let Some(conn) = self.conn
            && self.has_state
        {
            let hit: Option<i64> = conn
                .prepare_cached("SELECT 1 FROM state WHERE name = ?1 AND key = ?2")
                .and_then(|mut s| s.query_row((name, key), |r| r.get(0)).optional())
                .map_err(|e| fail(format_args!("exists state({name}, {key}): {e}")))?;
            if hit.is_some() {
                return Ok(true);
            }
        }
        Ok(self.legacy.namespace(name).is_some_and(|m| m.contains_key(key)))
    }

    /// Returns true if `(name, key)` exists in SQLite `state` (or legacy `.dat`) and exceeded `max_bytes`.
    pub(super) fn is_oversized(&self, name: &str, key: &str, max_bytes: usize) -> bool {
        if let Some(conn) = self.conn
            && self.has_state
        {
            let cap = i64::try_from(max_bytes).unwrap_or(i64::MAX);
            match conn
                .prepare_cached("SELECT LENGTH(CAST(value AS BLOB)) > ?3 FROM state WHERE name = ?1 AND key = ?2")
                .and_then(|mut s| s.query_row((name, key, cap), |r| r.get::<_, bool>(0)).optional())
            {
                Ok(Some(over)) => return over,
                Ok(None) => {}
                Err(_) => return false,
            }
        }
        self.legacy.namespace(name).and_then(|m| m.get(key)).is_some_and(|v| v.len() > max_bytes)
    }

    /// Reads all `Persist.serverGlobal(scope, base_key)` rows from `opencode.global.dat`:
    /// - unprefixed `base_key` -> scope `"local"` (caller maps to `"sidecar"` where Rune uses connection key)
    /// - `<scope>\0<base_key>` -> scope `<scope>`
    ///
    /// Uses `CAST(key AS BLOB)` matching so embedded NUL bytes are handled accurately in SQLite.
    pub(super) fn list_server_global(
        &self,
        base_key: &str,
        max_bytes: usize,
        notes: &mut Vec<String>,
    ) -> Result<Vec<(String, String)>, String> {
        let mut seen = HashMap::<String, Option<String>>::new();
        let mut oversized = 0usize;
        let suffix = format!("\0{base_key}");
        let suffix_bytes = suffix.as_bytes();

        if let Some(conn) = self.conn
            && self.has_state
        {
            let cap = i64::try_from(max_bytes).unwrap_or(i64::MAX);
            let mut stmt = conn
                .prepare_cached(
                    "SELECT CAST(key AS BLOB), CASE WHEN typeof(value) != 'text' THEN 0 WHEN LENGTH(CAST(value AS BLOB)) <= ?1 THEN value ELSE NULL END \
                     FROM state WHERE name = 'opencode.global.dat' AND (CAST(key AS BLOB) = ?2 OR substr(CAST(key AS BLOB), -length(?3)) = ?3)",
                )
                .map_err(|e| fail(format_args!("prepare serverGlobal {base_key}: {e}")))?;
            let rows = stmt
                .query_map((cap, base_key.as_bytes(), suffix_bytes), |r| {
                    let over = matches!(r.get_ref(1)?, rusqlite::types::ValueRef::Null);
                    Ok((r.get::<_, Vec<u8>>(0)?, self.bounded_text(r, 1)?, over))
                })
                .map_err(|e| fail(format_args!("query serverGlobal {base_key}: {e}")))?;
            for item in rows {
                let (kbytes, val_opt, over) = item.map_err(|e| fail(format_args!("read serverGlobal {base_key}: {e}")))?;
                let scope = if kbytes == base_key.as_bytes() {
                    "local".to_owned()
                } else if let Some(prefix) = kbytes.strip_suffix(suffix_bytes)
                    && !prefix.is_empty()
                    && !prefix.contains(&0)
                    && let Ok(s) = std::str::from_utf8(prefix)
                {
                    s.to_owned()
                } else {
                    continue;
                };
                if over {
                    oversized += 1;
                }
                seen.insert(scope, val_opt);
            }
        }

        if let Some(ns) = self.legacy.namespace("opencode.global.dat") {
            for (k, v) in ns {
                let scope = if k == base_key {
                    "local".to_owned()
                } else if let Some(prefix) = k.strip_suffix(&suffix)
                    && !prefix.is_empty()
                    && !prefix.contains('\0')
                {
                    prefix.to_owned()
                } else {
                    continue;
                };
                if seen.contains_key(&scope) {
                    continue;
                }
                if v.len() > max_bytes {
                    oversized += 1;
                    seen.insert(scope, None);
                    continue;
                }
                seen.insert(scope, Some(v.clone()));
            }
        }

        if oversized > 0 {
            notes.push(format!("skipped {oversized} oversized opencode.global.dat/{base_key} row(s) (> {max_bytes} B)"));
        }
        let mut out: Vec<(String, String)> = seen.into_iter().filter_map(|(scope, value)| Some((scope, value?))).collect();
        out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    /// Returns the newest `opencode.window.<id>.dat` namespace name (SQLite first, else legacy `.dat`).
    pub(super) fn newest_window_namespace(&self) -> Result<Option<String>, String> {
        if let Some(conn) = self.conn
            && self.has_state
        {
            let hit: Option<String> = conn
                .query_row(
                    "SELECT name FROM state WHERE typeof(value) = 'text' AND name LIKE 'opencode.window.%.dat' \
                     GROUP BY name ORDER BY MAX(updated_at) DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| fail(format_args!("query newest window namespace: {e}")))?;
            if hit.is_some() {
                return Ok(hit);
            }
        }
        Ok(self.legacy.newest_window_name().map(str::to_owned))
    }

    /// Checks whether a `document` row exists for the exact legacy fallback key if SQLite `document`
    /// is missing (old Electron pre-`draftStore` stored drafts as `state` entries before
    /// `previousDraftStorage` relocated them; `storage.ts:617-626`).
    pub(super) fn get_legacy_draft_state(&self, namespace: &str, key: &str, max_bytes: usize) -> Option<String> {
        self.get(namespace, key, max_bytes).ok().flatten()
    }
}