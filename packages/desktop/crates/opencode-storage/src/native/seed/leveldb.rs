//! Read-only in-memory reader for Official Desktop's packaged renderer Chromium `Local Storage`
//! LevelDB (`<userData>/Local Storage/leveldb`).
//!
//! Safety invariants:
//! 1. **Zero writes / zero locks on Electron's folder:** files are read via plain shared
//!    `File::open` into memory and parsed with `leveldb_ro::open_memory` (never touches `LOCK`,
//!    skips non-regular files, and replays the WAL log so deleted values stay deleted).
//! 2. **Coherent snapshot check:** verifies directory file listing and lengths match before and
//!    after reading; retries once on concurrent compaction, returning empty on mismatch.
//! 3. **Strict origin allow-list:** accepts ONLY the packaged Electron renderer origin
//!    `oc://renderer` (`packages/desktop/src/main/windows/scheme.ts:4-17`, `headers.ts:5`). Never
//!    reads arbitrary `localhost` or third-party site keys.
//! 4. **Strict Blink value decoding:** (`third_party/blink/renderer/modules/storage/cached_storage_area.cc`
//!    and `components/services/storage/dom_storage/leveldb/local_storage_leveldb.cc`):
//!    - Key format: `_<serialized-origin>\0<prefix><item-key>`
//!    - Prefix `0x01` = ISO-8859-1 (Latin-1, each byte mapped via `char::from`, NOT UTF-8!)
//!    - Prefix `0x00` = UTF-16LE (`2 * n` bytes, rejects odd length / invalid surrogate sequences)
//! 5. **Strictly optional & bounded:** total input cap 16 MiB, 128 files, 4 MiB/file, 64 KiB/value.
//!    Any failure returns `RendererStorage::default()` + a diagnostic note without failing seed.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::Path;

use leveldb_ro::{Options, open_memory};

const MAX_LDB_FILES: usize = 128;
const MAX_LDB_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_LDB_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_VALUE_BYTES: usize = 64 * 1024;
const SNAPSHOT_TRIES: usize = 2;

/// Packaged Electron renderer origin (`packages/desktop/src/main/windows/scheme.ts:4-17`).
const PACKAGED_ORIGIN_PREFIX: &[u8] = b"_oc://renderer\0";

const WINDOW_ROUTE_PREFIX: &str = "opencode.desktop.window.";
const WINDOW_ROUTE_SUFFIX: &str = ".last-active-url";

/// Approved renderer `localStorage` keys extracted from `oc://renderer`.
#[derive(Default, Debug)]
pub(super) struct RendererStorage {
    /// `opencode-theme-id` (`packages/ui/src/theme/context.tsx:32`).
    pub(super) theme_id: Option<String>,
    /// `opencode-color-scheme`: `"light" | "dark" | "system"` (`context.tsx:33`).
    pub(super) color_scheme: Option<String>,
    /// `opencode.desktop.language` bare locale fallback (`renderer/startup/locale.ts:8`).
    pub(super) desktop_language: Option<String>,
    /// `opencode.global.dat:language` JSON `{"locale": "..."}` fallback (`language.tsx:220`).
    pub(super) global_language_json: Option<String>,
    /// `opencode.desktop.window.<windowID>.last-active-url` (`route-storage.ts:1-34`).
    pub(super) window_routes: HashMap<String, String>,
}

/// Reads approved `oc://renderer` keys from `<official_dir>/Local Storage/leveldb`.
/// Never touches disk for scratch and never fails the overall migration.
pub(super) fn read_renderer_storage(official_dir: &Path, notes: &mut Vec<String>) -> RendererStorage {
    let dir = official_dir.join("Local Storage").join("leveldb");
    let meta = match fs::metadata(&dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return RendererStorage::default(),
        Err(e) => {
            notes.push(format!("skipped renderer Local Storage: stat failed ({e})"));
            return RendererStorage::default();
        }
    };
    if !meta.is_dir() {
        return RendererStorage::default();
    }

    match read_leveldb_snapshot(&dir) {
        Ok(Some(res)) => res,
        Ok(None) => RendererStorage::default(),
        Err(why) => {
            notes.push(format!("skipped renderer Local Storage: {why}"));
            RendererStorage::default()
        }
    }
}

fn list_db_files(dir: &Path) -> Result<Vec<(String, u64)>, String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("read_dir: {e}"))?;
    let mut files = Vec::new();
    let mut total = 0u64;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry: {e}"))?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        // Skip OS lock file and non-DB diagnostic logs.
        if name.eq_ignore_ascii_case("LOCK") || name.starts_with("LOG") {
            continue;
        }
        // Only snapshot standard LevelDB files.
        let is_ldb = name == "CURRENT"
            || name.starts_with("MANIFEST-")
            || name.ends_with(".ldb")
            || name.ends_with(".sst")
            || name.ends_with(".log");
        if !is_ldb {
            continue;
        }
        let meta = fs::metadata(entry.path()).map_err(|e| format!("stat {name}: {e}"))?;
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        if len > MAX_LDB_FILE_BYTES {
            return Err(format!("{name} exceeds {MAX_LDB_FILE_BYTES} B cap ({len} B)"));
        }
        total = total.saturating_add(len);
        if total > MAX_LDB_TOTAL_BYTES {
            return Err(format!("leveldb exceeds {MAX_LDB_TOTAL_BYTES} B total cap"));
        }
        files.push((name, len));
        if files.len() > MAX_LDB_FILES {
            return Err(format!("leveldb exceeds {MAX_LDB_FILES} file cap"));
        }
    }
    files.sort_unstable();
    Ok(files)
}

fn read_leveldb_snapshot(dir: &Path) -> Result<Option<RendererStorage>, String> {
    let mut last_err = String::new();
    for _ in 0..SNAPSHOT_TRIES {
        let before = list_db_files(dir)?;
        if !before.iter().any(|(n, _)| n == "CURRENT") {
            return Ok(None);
        }
        let mut loaded: Vec<(String, Vec<u8>)> = Vec::with_capacity(before.len());
        let mut read_err = None;
        for (name, expected_len) in &before {
            let path = dir.join(name);
            let file = match File::open(&path) {
                Ok(f) => f,
                Err(e) => {
                    read_err = Some(format!("open {name}: {e}"));
                    break;
                }
            };
            let mut buf = Vec::with_capacity((*expected_len as usize).min(MAX_LDB_FILE_BYTES as usize));
            if let Err(e) = file.take(MAX_LDB_FILE_BYTES + 1).read_to_end(&mut buf) {
                read_err = Some(format!("read {name}: {e}"));
                break;
            }
            if buf.len() as u64 > MAX_LDB_FILE_BYTES {
                return Err(format!("{name} grew past cap"));
            }
            loaded.push((name.clone(), buf));
        }
        if let Some(e) = read_err {
            last_err = e;
            continue;
        }
        let after = list_db_files(dir)?;
        if before != after {
            last_err = "leveldb compacted or changed during snapshot".into();
            continue;
        }
        return extract_from_mem(&loaded).map(Some);
    }
    Err(last_err)
}

fn extract_from_mem(files: &[(String, Vec<u8>)]) -> Result<RendererStorage, String> {
    let options = Options {
        prefix: Some(PACKAGED_ORIGIN_PREFIX),
        include_values: true,
        max_file_bytes: MAX_LDB_FILE_BYTES as usize,
        max_block_bytes: MAX_LDB_FILE_BYTES as usize,
        max_output_bytes: MAX_LDB_TOTAL_BYTES as usize,
    };
    let snapshot = open_memory(files, &options).map_err(|e| format!("leveldb open: {e}"))?;

    let mut out = RendererStorage::default();
    for (key_buf, val_buf) in snapshot.iter() {
        let Some(encoded_item_key) = key_buf.strip_prefix(PACKAGED_ORIGIN_PREFIX) else {
            continue;
        };
        if val_buf.len() <= MAX_VALUE_BYTES
            && let Some(item_key) = decode_blink_string(encoded_item_key)
            && let Some(item_val) = decode_blink_string(val_buf)
        {
            match item_key.as_str() {
                "opencode-theme-id" => {
                    let trimmed = item_val.trim();
                    if is_valid_theme_id(trimmed) {
                        out.theme_id = Some(trimmed.to_owned());
                    }
                }
                "opencode-color-scheme" => {
                    if matches!(item_val.as_str(), "light" | "dark" | "system") {
                        out.color_scheme = Some(item_val);
                    }
                }
                "opencode.desktop.language" => {
                    let trimmed = item_val.trim();
                    if !trimmed.is_empty() && trimmed.len() <= 32 {
                        out.desktop_language = Some(trimmed.to_owned());
                    }
                }
                "opencode.global.dat:language" => {
                    if item_val.len() <= 256 {
                        out.global_language_json = Some(item_val);
                    }
                }
                other => {
                    if let Some(rest) = other.strip_prefix(WINDOW_ROUTE_PREFIX)
                        && let Some(wid) = rest.strip_suffix(WINDOW_ROUTE_SUFFIX)
                        && !wid.is_empty()
                        && wid.len() <= 128
                        && item_val.len() <= 2048
                    {
                        out.window_routes.insert(wid.to_owned(), item_val);
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Decodes Blink's LevelDB string encoding (`0x01` = Latin-1, `0x00` = UTF-16LE).
/// Returns `None` on empty input, unknown format tag, odd UTF-16 byte length, or unpaired surrogates.
fn decode_blink_string(raw: &[u8]) -> Option<String> {
    let (&tag, payload) = raw.split_first()?;
    match tag {
        // Latin-1 (ISO-8859-1): each byte is a Unicode scalar U+0000..=U+00FF.
        1 => Some(payload.iter().map(|&b| char::from(b)).collect()),
        // UTF-16LE: strict decoding (rejects unpaired surrogates).
        0 => {
            let (pairs, rem) = payload.as_chunks::<2>();
            if !rem.is_empty() {
                return None;
            }
            let units = pairs.iter().copied().map(u16::from_le_bytes);
            char::decode_utf16(units).collect::<Result<String, _>>().ok()
        }
        _ => None,
    }
}

fn is_valid_theme_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
}
