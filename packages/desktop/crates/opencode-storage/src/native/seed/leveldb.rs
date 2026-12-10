//! Read-only in-memory reader for Official Desktop's packaged renderer Chromium `Local Storage`
//! LevelDB (`<userData>/Local Storage/leveldb`).
//!
//! Safety invariants:
//! 1. **Zero writes / zero locks on Electron's folder:** files are read via plain shared
//!    `File::open` into a private `rusty_leveldb::in_memory()` `MemEnv` (never opens Electron's
//!    directory with `PosixDiskEnv`, skips `LOCK` and symlinks/reparse points). Replays the WAL
//!    log inside `MemEnv` so deleted values stay deleted.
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
use std::io::{self, Read as _, Write as _};
use std::path::Path;

use rusty_leveldb::{DB, LdbIterator};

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
    let meta = match fs::symlink_metadata(&dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return RendererStorage::default(),
        Err(e) => {
            notes.push(format!("skipped renderer Local Storage: stat failed ({e})"));
            return RendererStorage::default();
        }
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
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
        let meta = fs::symlink_metadata(entry.path()).map_err(|e| format!("stat {name}: {e}"))?;
        if !meta.is_file() || meta.file_type().is_symlink() {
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
        validate_manifest_files(&loaded)?;
        validate_sstable_files(&loaded)?;
        return match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extract_from_mem(&loaded))) {
            Ok(res) => res.map(Some),
            Err(_) => Err("leveldb parser panicked on malformed data".into()),
        };
    }
    Err(last_err)
}

fn extract_from_mem(files: &[(String, Vec<u8>)]) -> Result<RendererStorage, String> {
    let mut opt = rusty_leveldb::in_memory();
    opt.create_if_missing = false;
    opt.paranoid_checks = false;
    let root = Path::new("ls");
    opt.env.mkdir(root).map_err(|e| format!("mem mkdir: {e}"))?;
    for (name, bytes) in files {
        let mut w = opt
            .env
            .open_writable_file(&root.join(name))
            .map_err(|e| format!("mem write {name}: {e}"))?;
        w.write_all(bytes).map_err(|e| format!("mem fill {name}: {e}"))?;
        w.flush().map_err(|e| format!("mem flush {name}: {e}"))?;
    }

    let mut db = DB::open(root, opt).map_err(|e| format!("leveldb open: {e}"))?;
    let mut iter = db.new_iter().map_err(|e| format!("leveldb iter: {e}"))?;
    iter.seek(PACKAGED_ORIGIN_PREFIX);

    let mut out = RendererStorage::default();
    while let Some((key_buf, val_buf)) = iter.current() {
        let Some(encoded_item_key) = key_buf.strip_prefix(PACKAGED_ORIGIN_PREFIX) else {
            break;
        };
        if val_buf.len() <= MAX_VALUE_BYTES
            && let Some(item_key) = decode_blink_string(encoded_item_key)
            && let Some(item_val) = decode_blink_string(&val_buf)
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
        if !iter.advance() {
            break;
        }
    }
    drop(iter);
    drop(db.close());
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

/// Pre-validates `MANIFEST-*` LevelDB WAL records so `rusty-leveldb`'s `VersionEdit` reader
/// (`version_edit.rs:43-49`) cannot allocate an attacker-controlled length before hitting EOF.
fn validate_manifest_files(files: &[(String, Vec<u8>)]) -> Result<(), String> {
    const BLOCK_SIZE: usize = 32 * 1024;
    const HEADER_SIZE: usize = 7;
    // Bind `CURRENT` strictly to an included `MANIFEST-*` file so recovery can never open an
    // unvalidated file as its manifest.
    let current_bytes = files
        .iter()
        .find(|(n, _)| n == "CURRENT")
        .map(|(_, b)| b.as_slice())
        .ok_or_else(|| "missing CURRENT file".to_owned())?;
    let current_target = std::str::from_utf8(current_bytes)
        .map_err(|_| "CURRENT is not valid UTF-8".to_owned())?
        .trim_end_matches(['\r', '\n']);
    if !current_target.starts_with("MANIFEST-")
        || current_target.contains(['/', '\\', '\0'])
        || current_target.contains("..")
    {
        return Err(format!("CURRENT names non-manifest target: {current_target}"));
    }
    if !files.iter().any(|(n, _)| n == current_target) {
        return Err(format!("CURRENT target {current_target} not in snapshot"));
    }
    for (name, data) in files {
        if !name.starts_with("MANIFEST-") {
            continue;
        }
        let mut block_off = 0usize;
        let mut assembled = Vec::new();
        while block_off < data.len() {
            let block_end = (block_off + BLOCK_SIZE).min(data.len());
            let mut pos = block_off;
            while pos + HEADER_SIZE <= block_end {
                let len = u16::from_le_bytes([data[pos + 4], data[pos + 5]]) as usize;
                let kind = data[pos + 6];
                if kind == 0 && len == 0 {
                    break;
                }
                if pos + HEADER_SIZE + len > block_end {
                    return Err(corrupt(name, "truncated log record"));
                }
                let payload = &data[pos + HEADER_SIZE..pos + HEADER_SIZE + len];
                match kind {
                    1 => validate_version_edit_lengths(name, payload)?,
                    2 => {
                        assembled.clear();
                        assembled.extend_from_slice(payload);
                    }
                    3 => assembled.extend_from_slice(payload),
                    4 => {
                        assembled.extend_from_slice(payload);
                        validate_version_edit_lengths(name, &assembled)?;
                        assembled.clear();
                    }
                    _ => return Err(format!("{name}: unknown log record type {kind}")),
                }
                if assembled.len() > MAX_LDB_FILE_BYTES as usize {
                    return Err(corrupt(name, "reassembled record exceeds cap"));
                }
                pos += HEADER_SIZE + len;
            }
            block_off += BLOCK_SIZE;
        }
    }
    Ok(())
}

fn read_u64_varint(slice: &[u8], pos: &mut usize) -> Option<u64> {
    let mut out = 0u64;
    let mut shift = 0u32;
    while *pos < slice.len() && shift < 64 {
        let b = slice[*pos];
        *pos += 1;
        out |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(out);
        }
        shift += 7;
    }
    None
}

fn skip_len_prefixed(slice: &[u8], pos: &mut usize) -> Option<()> {
    let len = usize::try_from(read_u64_varint(slice, pos)?).ok()?;
    if len > slice.len().saturating_sub(*pos) {
        return None;
    }
    *pos += len;
    Some(())
}

/// `"{name}: {what}"` for a corrupt-file reason with no runtime detail: a cold, out-of-line
/// exact-size join so the validators' happy paths stay small.
#[cold]
#[inline(never)]
fn corrupt(name: &str, what: &str) -> String {
    [name, ": ", what].concat()
}

fn validate_version_edit_lengths(name: &str, rec: &[u8]) -> Result<(), String> {
    let mut pos = 0usize;
    while pos < rec.len() {
        let tag = read_u64_varint(rec, &mut pos).ok_or_else(|| corrupt(name, "truncated edit tag"))?;
        let ok = match tag {
            1 => skip_len_prefixed(rec, &mut pos),
            2 | 3 | 4 | 9 => read_u64_varint(rec, &mut pos).map(|_| ()),
            5 => read_u64_varint(rec, &mut pos).and_then(|_| skip_len_prefixed(rec, &mut pos)),
            6 => read_u64_varint(rec, &mut pos).and_then(|_| read_u64_varint(rec, &mut pos)).map(|_| ()),
            7 => read_u64_varint(rec, &mut pos)
                .and_then(|_| read_u64_varint(rec, &mut pos))
                .and_then(|_| read_u64_varint(rec, &mut pos))
                .and_then(|_| skip_len_prefixed(rec, &mut pos))
                .and_then(|_| skip_len_prefixed(rec, &mut pos)),
            _ => None,
        };
        if ok.is_none() {
            return Err(format!("{name}: invalid version_edit length for tag {tag}"));
        }
    }
    Ok(())
}

/// Pre-validates every `.ldb`/`.sst` file's 48-byte footer, metaindex/index `BlockHandle`s,
/// Snappy declared uncompressed sizes, and every data `BlockHandle` inside index blocks so
/// `rusty-leveldb`'s `read_table_block` (`table_block.rs:46-62`) can never trigger an OOM abort
/// on a corrupt or attacker-crafted table file.
fn validate_sstable_files(files: &[(String, Vec<u8>)]) -> Result<(), String> {
    const FOOTER_LEN: usize = 48;
    const TRAILER_LEN: usize = 5;
    const MAGIC: u64 = 0xdb47_7524_8b80_fb57;
    const MAX_BLOCK_UNCOMPRESSED: usize = 4 * 1024 * 1024;

    let check_handle = |name: &str, data: &[u8], off: u64, sz: u64| -> Result<(usize, usize), String> {
        let off = usize::try_from(off).map_err(|_| corrupt(name, "block offset overflow"))?;
        let sz = usize::try_from(sz).map_err(|_| corrupt(name, "block size overflow"))?;
        let end = off
            .checked_add(sz)
            .and_then(|x| x.checked_add(TRAILER_LEN))
            .ok_or_else(|| corrupt(name, "block range overflow"))?;
        if end > data.len() {
            return Err(format!("{name}: block handle ({off}+{sz}) past EOF ({})", data.len()));
        }
        let compress = data[off + sz];
        if compress == 1 {
            let dec_len = snap::raw::decompress_len(&data[off..off + sz])
                .map_err(|_| corrupt(name, "invalid snappy block header"))?;
            if dec_len > MAX_BLOCK_UNCOMPRESSED {
                return Err(format!("{name}: snappy block exceeds {MAX_BLOCK_UNCOMPRESSED} B cap"));
            }
        } else if compress != 0 {
            return Err(format!("{name}: unsupported block compression {compress}"));
        }
        Ok((off, sz))
    };

    for (name, data) in files {
        if !(name.ends_with(".ldb") || name.ends_with(".sst")) {
            continue;
        }
        if data.len() < FOOTER_LEN {
            return Err(corrupt(name, "truncated sstable (< 48 B)"));
        }
        let footer = &data[data.len() - FOOTER_LEN..];
        let magic = u64::from_le_bytes([
            footer[40], footer[41], footer[42], footer[43], footer[44], footer[45], footer[46], footer[47],
        ]);
        if magic != MAGIC {
            return Err(corrupt(name, "bad sstable magic"));
        }
        let mut fpos = 0usize;
        let meta_off = read_u64_varint(&footer[..40], &mut fpos).ok_or_else(|| corrupt(name, "bad metaindex offset"))?;
        let meta_sz = read_u64_varint(&footer[..40], &mut fpos).ok_or_else(|| corrupt(name, "bad metaindex size"))?;
        let idx_off = read_u64_varint(&footer[..40], &mut fpos).ok_or_else(|| corrupt(name, "bad index offset"))?;
        let idx_sz = read_u64_varint(&footer[..40], &mut fpos).ok_or_else(|| corrupt(name, "bad index size"))?;
        let (moff, msz) = check_handle(name, data, meta_off, meta_sz)?;
        let (ioff, isz) = check_handle(name, data, idx_off, idx_sz)?;

        for (boff, bsz) in [(moff, msz), (ioff, isz)] {
            let raw_block = &data[boff..boff + bsz];
            let owned;
            let block: &[u8] = if data[boff + bsz] == 1 {
                owned = snap::raw::Decoder::new()
                    .decompress_vec(raw_block)
                    .map_err(|_| corrupt(name, "corrupt snappy index block"))?;
                &owned
            } else {
                raw_block
            };
            if block.len() < 4 {
                return Err(corrupt(name, "truncated index block"));
            }
            let n_restarts = u32::from_le_bytes([
                block[block.len() - 4],
                block[block.len() - 3],
                block[block.len() - 2],
                block[block.len() - 1],
            ]) as usize;
            let restarts_bytes = n_restarts
                .checked_mul(4)
                .and_then(|x| x.checked_add(4))
                .ok_or_else(|| corrupt(name, "index restart overflow"))?;
            if restarts_bytes > block.len() {
                return Err(corrupt(name, "index restarts exceed block len"));
            }
            let entries_end = block.len() - restarts_bytes;
            let mut p = 0usize;
            while p < entries_end {
                let _shared = read_u64_varint(&block[..entries_end], &mut p).ok_or_else(|| corrupt(name, "bad entry shared"))?;
                let non_shared = usize::try_from(
                    read_u64_varint(&block[..entries_end], &mut p).ok_or_else(|| corrupt(name, "bad entry non_shared"))?,
                )
                .map_err(|_| corrupt(name, "entry non_shared overflow"))?;
                let val_len = usize::try_from(
                    read_u64_varint(&block[..entries_end], &mut p).ok_or_else(|| corrupt(name, "bad entry val_len"))?,
                )
                .map_err(|_| corrupt(name, "entry val_len overflow"))?;
                let key_end = p.checked_add(non_shared).ok_or_else(|| corrupt(name, "entry key overflow"))?;
                let val_end = key_end.checked_add(val_len).ok_or_else(|| corrupt(name, "entry val overflow"))?;
                if val_end > entries_end {
                    return Err(corrupt(name, "index entry past end"));
                }
                let mut vp = key_end;
                let doff = read_u64_varint(&block[..val_end], &mut vp).ok_or_else(|| corrupt(name, "bad data offset"))?;
                let dsz = read_u64_varint(&block[..val_end], &mut vp).ok_or_else(|| corrupt(name, "bad data size"))?;
                check_handle(name, data, doff, dsz)?;
                p = val_end;
            }
        }
    }
    Ok(())
}

fn is_valid_theme_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
}