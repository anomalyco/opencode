//! Firefox-family (Firefox, Zen, LibreWolf, Floorp) `profiles.ini` and `cookies.sqlite` reader
//! (`profile/firefox.ts`). Reads only the default container (`originAttributes = ''`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::params_from_iter;

use super::database::{SnapshotScratch, read_regular_bounded, snapshot_database};
use super::{CookieHost, CookieRead, ImportFailure};
use crate::protocol::{CookieSameSite, WireCookie};

#[derive(Clone, Debug)]
pub struct FirefoxProfileEntry {
    pub id: String,
    pub name: String,
    pub directory: PathBuf,
}

/// Parses a Firefox-family `profiles.ini` into resolved profile entries.
pub fn firefox_profiles(root: &Path, ini: &str) -> Vec<FirefoxProfileEntry> {
    let mut out = Vec::new();
    let mut in_profile = false;
    let mut name: Option<String> = None;
    let mut path_val: Option<String> = None;
    let mut is_relative = true;

    let flush = |out: &mut Vec<FirefoxProfileEntry>,
                 name: &mut Option<String>,
                 path_val: &mut Option<String>,
                 is_relative: &mut bool| {
        if let Some(val) = path_val.take()
            && !val.is_empty()
        {
            let directory = if *is_relative {
                let rel = Path::new(&val);
                if rel.is_absolute()
                    || rel
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    *name = None;
                    *is_relative = true;
                    return;
                }
                root.join(rel)
            } else {
                PathBuf::from(&val)
            };
            let display = name
                .take()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| val.clone());
            out.push(FirefoxProfileEntry {
                id: val,
                name: display,
                directory,
            });
        } else {
            *name = None;
        }
        *is_relative = true;
    };

    for raw in ini.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix('[')
            && let Some(header) = rest.strip_suffix(']')
        {
            if in_profile {
                flush(&mut out, &mut name, &mut path_val, &mut is_relative);
            }
            in_profile = header.starts_with("Profile");
            continue;
        }
        if !in_profile {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "Name" => name = Some(v.trim().to_owned()),
                "Path" => path_val = Some(v.trim().to_owned()),
                "IsRelative" => is_relative = v.trim() != "0",
                _ => {}
            }
        }
    }
    if in_profile {
        flush(&mut out, &mut name, &mut path_val, &mut is_relative);
    }
    out
}

/// Maximum bytes read from a single Firefox-family `profiles.ini` (1 MiB).
const MAX_PROFILES_INI_BYTES: u64 = 1024 * 1024;

#[derive(PartialEq, Eq, Hash)]
enum FileIdentity {
    #[cfg(unix)]
    Unix(u64, u64),
    #[cfg(not(unix))]
    Path(PathBuf),
}

fn file_identity(path: &Path, meta: &std::fs::Metadata) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        FileIdentity::Unix(meta.dev(), meta.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        FileIdentity::Path(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
    }
}

/// Enumerates Firefox-family profiles across `roots` in order, keeping only profiles with a
/// regular (non-symlink) `cookies.sqlite` file, deduplicating aliases by physical file identity, and
/// deterministically disambiguating duplicate profile IDs from distinct databases.
pub fn firefox_profiles_in_roots(roots: &[PathBuf]) -> Vec<FirefoxProfileEntry> {
    let mut out = Vec::new();
    let mut seen_files: HashSet<FileIdentity> = HashSet::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for (root_idx, root) in roots.iter().enumerate() {
        let Ok(bytes) = read_regular_bounded(&root.join("profiles.ini"), MAX_PROFILES_INI_BYTES) else {
            continue;
        };
        let Ok(ini) = String::from_utf8(bytes) else {
            continue;
        };
        for mut entry in firefox_profiles(root, &ini) {
            let db = entry.directory.join("cookies.sqlite");
            let Ok(meta) = std::fs::symlink_metadata(&db) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() || !seen_files.insert(file_identity(&db, &meta)) {
                continue;
            }
            if !seen_ids.insert(entry.id.clone()) {
                let base = entry.id.clone();
                let mut suffix = root_idx;
                loop {
                    let candidate = format!("{base}#{suffix}");
                    if seen_ids.insert(candidate.clone()) {
                        entry.id = candidate;
                        break;
                    }
                    suffix += 1;
                }
            }
            out.push(entry);
        }
    }
    out
}

const WELL_FORMED: &str = "\
typeof(host) = 'text' AND \
typeof(name) = 'text' AND \
typeof(value) = 'text' AND \
typeof(path) IN ('text', 'null') AND \
typeof(expiry) IN ('integer', 'null') AND \
typeof(isSecure) IN ('integer', 'null') AND \
typeof(isHttpOnly) IN ('integer', 'null') AND \
typeof(sameSite) IN ('integer', 'null')";

fn append_in_clause(sql: &mut String, prefix: &str, count: usize) {
    sql.clear();
    sql.reserve(prefix.len() + " AND host IN ()".len() + count * 3);
    sql.push_str(prefix);
    sql.push_str(" AND host IN (");
    for i in 0..count {
        sql.push_str(if i == 0 { "?" } else { ", ?" });
    }
    sql.push(')');
}

/// Firefox 139+ stores milliseconds; earlier versions store seconds (`firefox.ts:66`).
fn firefox_expiry(raw: i64) -> Option<f64> {
    if raw <= 0 {
        return None;
    }
    let val = raw as f64;
    Some(if val > 1e11 { val / 1000.0 } else { val })
}

/// Reads plain-text cookie hosts & timestamps from Firefox's `cookies.sqlite` (no values read).
pub fn read_firefox_hosts(
    profile_dir: &Path,
    scratch: &SnapshotScratch,
) -> Result<Vec<CookieHost>, ImportFailure> {
    let db = profile_dir.join("cookies.sqlite");
    snapshot_database(&db, scratch, |conn| {
        let mut stmt = conn.prepare(
            "SELECT host, \
                    CASE WHEN typeof(expiry) = 'integer' THEN expiry ELSE 0 END, \
                    CASE WHEN typeof(lastAccessed) = 'integer' THEN lastAccessed ELSE 0 END \
             FROM moz_cookies \
             WHERE originAttributes = '' AND typeof(host) = 'text'",
        )?;
        let rows = stmt.query_map([], |row| {
            let host: String = row.get(0)?;
            let expiry: i64 = row.get(1)?;
            let last_accessed: i64 = row.get(2)?;
            Ok(CookieHost {
                host,
                expires: firefox_expiry(expiry),
                used: (last_accessed as f64) / 1_000_000.0,
            })
        })?;
        rows.collect()
    })
}

/// Reads cookies from Firefox's `cookies.sqlite`, optionally restricted to hosts accepted by `keep`.
#[inline]
pub fn read_firefox_cookies<F>(
    profile_dir: &Path,
    scratch: &SnapshotScratch,
    mut keep: Option<F>,
) -> Result<CookieRead, ImportFailure>
where
    F: FnMut(&str) -> bool,
{
    read_firefox_cookies_in(
        profile_dir,
        scratch,
        keep.as_mut().map(|f| f as &mut dyn FnMut(&str) -> bool),
    )
}

#[inline(never)]
fn read_firefox_cookies_in(
    profile_dir: &Path,
    scratch: &SnapshotScratch,
    mut keep: Option<&mut dyn FnMut(&str) -> bool>,
) -> Result<CookieRead, ImportFailure> {
    let db = profile_dir.join("cookies.sqlite");
    let columns = format!(
        "SELECT host, name, value, COALESCE(path, '/'), COALESCE(expiry, 0), \
                COALESCE(isSecure, 0), COALESCE(isHttpOnly, 0), COALESCE(sameSite, 0) \
         FROM moz_cookies WHERE originAttributes = '' AND {WELL_FORMED}"
    );
    let bad_columns = format!(
        "SELECT COUNT(*) FROM moz_cookies WHERE originAttributes = '' AND NOT ({WELL_FORMED})"
    );
    let (cookies, failed) = snapshot_database(&db, scratch, |conn| {
        let map_row = |row: &rusqlite::Row<'_>| -> Result<WireCookie, rusqlite::Error> {
            let host: String = row.get(0)?;
            let name: String = row.get(1)?;
            let value: String = row.get(2)?;
            let path: String = row.get(3)?;
            let expiry: i64 = row.get(4)?;
            let secure = row.get::<_, i64>(5)? != 0;
            let http_only = row.get::<_, i64>(6)? != 0;
            let ss: i64 = row.get(7)?;
            let same_site = match ss {
                1 => CookieSameSite::Lax,
                2 => CookieSameSite::Strict,
                _ if secure => CookieSameSite::NoRestriction,
                _ => CookieSameSite::Unspecified,
            };
            Ok(WireCookie {
                host,
                name,
                value,
                path: if path.is_empty() { "/".to_owned() } else { path },
                secure,
                http_only,
                expires: firefox_expiry(expiry),
                same_site,
            })
        };

        let Some(pred) = keep.as_mut() else {
            let good = {
                let mut stmt = conn.prepare(&columns)?;
                let rows = stmt.query_map([], map_row)?;
                rows.collect::<Result<Vec<_>, _>>()?
            };
            let bad: i64 = conn.query_row(&bad_columns, [], |row| row.get(0))?;
            return Ok((good, u32::try_from(bad.max(0)).unwrap_or(u32::MAX)));
        };

        // Read values only for chosen hosts, chunked at 500 parameters per SQLite statement.
        let mut hosts: Vec<String> = {
            let mut distinct = conn.prepare(
                "SELECT DISTINCT host FROM moz_cookies WHERE originAttributes = '' AND typeof(host) = 'text'",
            )?;
            distinct
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        hosts.retain(|h| pred(h));

        let mut all = Vec::new();
        let mut failed = 0u32;
        // One SQL buffer for every chunk: `{prefix} AND host IN (?, ?, …)`.
        let mut sql = String::new();
        for chunk in hosts.chunks(500) {
            append_in_clause(&mut sql, &columns, chunk.len());
            {
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params_from_iter(chunk.iter()), map_row)?;
                for item in rows {
                    all.push(item?);
                }
            }
            append_in_clause(&mut sql, &bad_columns, chunk.len());
            let bad: i64 = conn.query_row(&sql, params_from_iter(chunk.iter()), |row| row.get(0))?;
            failed = failed.saturating_add(u32::try_from(bad.max(0)).unwrap_or(u32::MAX));
        }
        Ok((all, failed))
    })?;

    Ok(CookieRead {
        cookies,
        protected: 0,
        failed,
        skipped: 0,
    })
}
