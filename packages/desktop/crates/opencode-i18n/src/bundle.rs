//! A language's messages loaded on demand from external files beside the binary
//! (`Contents/Resources/i18n/locales.pack` in packaged macOS `.app` bundles, or raw
//! `<id>.{txt,spans}` in packaged Linux/Windows installs and non-packaged builds such as
//! `dev-fast`), whose binary embeds English only (`build.rs`).
//!
//! Files are the build's own blobs, verified against the build's compiled-in length and 128-bit
//! FNV-1a manifest before leaking into the catalog. Each chosen locale is read once with bounded
//! synchronous I/O and its OS handle closes immediately (no persistent Windows file locks during
//! updates or delta patching, and no `unsafe` memory map).

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

mod inflate;

include!(concat!(env!("OUT_DIR"), "/bundle_manifest.rs"));

const PACK_FILE: &str = "locales.pack";
const PACK_MAGIC: &[u8; 4] = b"OCIP";
const PACK_VERSION: u16 = 1;
const PACK_HEADER_LEN: usize = 12;
const MAX_PACK_INDEX_LEN: usize = 64 * 1024;
const MAX_PACK_PAYLOAD_LEN: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
struct ExpectedBlob {
    len: usize,
    h1: u64,
    h2: u64,
}

#[derive(Clone, Copy)]
struct PackSpan {
    off: u32,
    len: u32,
}

/// Result of attempting to load one non-English locale from disk.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadState {
    Loaded,
    Unavailable,
}

fn fnv1a_128(bytes: &[u8]) -> (u64, u64) {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    ((hash >> 64) as u64, hash as u64)
}

static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
static STATES: OnceLock<Box<[OnceLock<LoadState>]>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn find_i18n_dir() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        #[cfg(target_os = "macos")]
        if let Some(bundle_dir) = exe_dir.parent().map(|p| p.join("Resources").join("i18n"))
            && bundle_dir.is_dir()
        {
            return Some(bundle_dir);
        }
        // Holds for `target/[<triple>/]<profile>/i18n` (`dev-fast`, `cargo run`, and build-tree
        // packaging checks), thin exe + `opencode-desktop.dll`, one-file exe, portable zips, and
        // flat Linux installs: `current_exe()` returns the host executable's path beside `i18n/`.
        let beside = exe_dir.join("i18n");
        if beside.is_dir() {
            return Some(beside);
        }
        // Packaged Linux installs (`.deb`, `.rpm`, `.tar.zst`, AppImage) place the executable at
        // `<prefix>/bin/<slug>` and externalized locales at `<prefix>/share/<slug>/i18n`.
        #[cfg(target_os = "linux")]
        if let Some(exe_name) = exe.file_name()
            && let Some(share_dir) = exe_dir.parent().map(|p| p.join("share").join(exe_name).join("i18n"))
            && share_dir.is_dir()
        {
            return Some(share_dir);
        }
        // Standalone examples and `deps/` binaries live one directory below
        // `target/[<triple>/]<profile>/i18n`.
        if exe_dir
            .file_name()
            .is_some_and(|name| name == "examples" || name == "deps")
            && let Some(parent_i18n) = exe_dir.parent().map(|p| p.join("i18n"))
            && parent_i18n.is_dir()
        {
            return Some(parent_i18n);
        }
    }
    // Fallback for `OPENCODE_RUNE_BUNDLE_I18N=1` dev builds using split Cargo
    // `build.build-dir` (unset in `OPENCODE_RUNE_BUNDLE_ASSETS=1` and packaged builds).
    option_env!("OPENCODE_I18N_DEV_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir())
}

/// Directory containing `<id>.txt` and `<id>.spans` for this build, resolved once.
fn i18n_dir() -> Option<&'static PathBuf> {
    DIR.get_or_init(|| {
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            find_i18n_dir()
        }
    })
    .as_ref()
}

/// Reads `path` with an upper bound matching `expected.len` and verifies its 128-bit digest.
/// The file handle is closed before returning.
fn read_verified(path: &Path, expected: ExpectedBlob) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let expected_u64 = u64::try_from(expected.len).map_err(|_| "expected length overflow".to_owned())?;
    let meta_len = file.metadata().map_err(|e| e.to_string())?.len();
    if meta_len != expected_u64 {
        return Err(format!("size mismatch ({meta_len} bytes, expected {})", expected.len));
    }
    let mut buf = Vec::with_capacity(expected.len);
    file.take(expected_u64.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() != expected.len {
        return Err(format!("read {} bytes, expected {}", buf.len(), expected.len));
    }
    if fnv1a_128(&buf) != (expected.h1, expected.h2) {
        return Err("digest mismatch (stale or corrupt locale file)".to_owned());
    }
    Ok(buf)
}

fn take_u32_le(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let (head, rest) = bytes.split_first_chunk::<4>()?;
    Some((u32::from_le_bytes(*head), rest))
}

fn find_pack_entry(index: &[u8], count: u16, id: &[u8]) -> Result<(PackSpan, PackSpan), String> {
    let mut pos = 0usize;
    for _ in 0..count {
        let id_len = usize::from(*index.get(pos).ok_or_else(|| "truncated pack index".to_owned())?);
        pos += 1;
        if id_len == 0 {
            return Err("empty locale id in pack".to_owned());
        }
        let id_end = pos.checked_add(id_len).ok_or_else(|| "pack index offset overflow".to_owned())?;
        let entry_id = index.get(pos..id_end).ok_or_else(|| "truncated pack index".to_owned())?;
        let meta_end = id_end.checked_add(16).ok_or_else(|| "pack index offset overflow".to_owned())?;
        let meta = index.get(id_end..meta_end).ok_or_else(|| "truncated pack index".to_owned())?;
        pos = meta_end;
        if entry_id == id {
            let (txt_off, rest) = take_u32_le(meta).ok_or_else(|| "truncated pack index".to_owned())?;
            let (txt_len, rest) = take_u32_le(rest).ok_or_else(|| "truncated pack index".to_owned())?;
            let (spans_off, rest) = take_u32_le(rest).ok_or_else(|| "truncated pack index".to_owned())?;
            let (spans_len, _) = take_u32_le(rest).ok_or_else(|| "truncated pack index".to_owned())?;
            return Ok((PackSpan { off: txt_off, len: txt_len }, PackSpan { off: spans_off, len: spans_len }));
        }
    }
    if pos != index.len() {
        return Err("trailing bytes in pack index".to_owned());
    }
    Err("missing from locales.pack".to_owned())
}

fn read_packed_blob(
    file: &mut File,
    data_start: u64,
    file_len: u64,
    span: PackSpan,
    expected: ExpectedBlob,
) -> Result<Vec<u8>, String> {
    let off = u64::from(span.off);
    let comp_end = off + u64::from(span.len);
    if off < data_start || comp_end > file_len {
        return Err("pack payload out of bounds".to_owned());
    }
    let comp_len = usize::try_from(span.len).map_err(|_| "pack payload length overflow".to_owned())?;
    if comp_len == 0 || comp_len > MAX_PACK_PAYLOAD_LEN {
        return Err("pack payload length out of bounds".to_owned());
    }
    file.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
    let mut comp = vec![0u8; comp_len];
    file.read_exact(&mut comp).map_err(|e| e.to_string())?;
    let raw = inflate::inflate_raw(&comp, expected.len).map_err(str::to_owned)?;
    if fnv1a_128(&raw) != (expected.h1, expected.h2) {
        return Err("digest mismatch (stale or corrupt locale pack)".to_owned());
    }
    Ok(raw)
}

/// Reads and verifies only `id`'s `.txt` and `.spans` slices from an open `locales.pack` handle.
fn read_packed_locale(
    mut file: File,
    id: &str,
    txt_expected: ExpectedBlob,
    spans_expected: ExpectedBlob,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let file_len = file.metadata().map_err(|e| e.to_string())?.len();
    let mut hdr = [0u8; PACK_HEADER_LEN];
    file.read_exact(&mut hdr).map_err(|e| e.to_string())?;
    if &hdr[..4] != PACK_MAGIC {
        return Err("bad pack header magic".to_owned());
    }
    let version = u16::from_le_bytes([hdr[4], hdr[5]]);
    if version != PACK_VERSION {
        return Err(format!("unsupported pack version {version}"));
    }
    let count = u16::from_le_bytes([hdr[6], hdr[7]]);
    if count == 0 {
        return Err("empty locale pack".to_owned());
    }
    let index_len_u32 = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    let index_len = usize::try_from(index_len_u32).map_err(|_| "pack index length overflow".to_owned())?;
    let data_start = PACK_HEADER_LEN as u64 + u64::from(index_len_u32);
    if index_len > MAX_PACK_INDEX_LEN || data_start > file_len {
        return Err("pack index exceeds bounds".to_owned());
    }
    let mut index = vec![0u8; index_len];
    file.read_exact(&mut index).map_err(|e| e.to_string())?;
    let (txt_span, spans_span) = find_pack_entry(&index, count, id.as_bytes())?;
    drop(index);
    let txt = read_packed_blob(&mut file, data_start, file_len, txt_span, txt_expected)?;
    let spans = read_packed_blob(&mut file, data_start, file_len, spans_span, spans_expected)?;
    Ok((txt, spans))
}

fn load_once(index: usize, id: &str) -> LoadState {
    let Ok(entry_idx) = BUNDLE_MANIFEST.binary_search_by_key(&id, |entry| entry.0) else {
        writeln!(std::io::stderr(), "i18n: {id}: missing from build bundle manifest").ok();
        return LoadState::Unavailable;
    };
    let (_, txt_len, txt_h1, txt_h2, spans_len, spans_h1, spans_h2) = BUNDLE_MANIFEST[entry_idx];
    let txt_expected = ExpectedBlob { len: txt_len, h1: txt_h1, h2: txt_h2 };
    let spans_expected = ExpectedBlob { len: spans_len, h1: spans_h1, h2: spans_h2 };
    let Some(dir) = i18n_dir() else {
        writeln!(std::io::stderr(), "i18n: locale directory missing beside executable; falling back for {id}").ok();
        return LoadState::Unavailable;
    };
    let pack_path = dir.join(PACK_FILE);
    let (txt_bytes, spans) = match File::open(&pack_path) {
        Ok(file) => match read_packed_locale(file, id, txt_expected, spans_expected) {
            Ok(pair) => pair,
            Err(e) => {
                writeln!(std::io::stderr(), "i18n: {id} in {}: {e}", pack_path.display()).ok();
                return LoadState::Unavailable;
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let txt_bytes = match read_verified(&dir.join(format!("{id}.txt")), txt_expected) {
                Ok(bytes) => bytes,
                Err(err) => {
                    writeln!(std::io::stderr(), "i18n: {id}.txt in {}: {err}", dir.display()).ok();
                    return LoadState::Unavailable;
                }
            };
            let spans = match read_verified(&dir.join(format!("{id}.spans")), spans_expected) {
                Ok(bytes) => bytes,
                Err(err) => {
                    writeln!(std::io::stderr(), "i18n: {id}.spans in {}: {err}", dir.display()).ok();
                    return LoadState::Unavailable;
                }
            };
            (txt_bytes, spans)
        }
        Err(e) => {
            writeln!(std::io::stderr(), "i18n: {}: {e}", pack_path.display()).ok();
            return LoadState::Unavailable;
        }
    };
    let text = match String::from_utf8(txt_bytes) {
        Ok(text) => text,
        Err(e) => {
            writeln!(std::io::stderr(), "i18n: {id}.txt is not valid UTF-8: {e}").ok();
            return LoadState::Unavailable;
        }
    };
    // `load_blob_owned` validates legacy and packed spans in `rune-i18n` without leaking on error.
    match crate::CATALOG.load_blob_owned(index, text, spans) {
        Ok(()) => LoadState::Loaded,
        Err(e) => {
            writeln!(std::io::stderr(), "i18n: {id}: {e}").ok();
            LoadState::Unavailable
        }
    }
}

/// Whether locale `index` has its messages: here already, or verified and loaded from disk now.
/// Missing, oversized, stale, or corrupt files leave the locale unloaded (so lookups fall back
/// cleanly to embedded English and `set_locale` keeps the active language) without retrying.
pub(crate) fn load(index: usize) -> bool {
    if crate::CATALOG.present(index) {
        return true;
    }
    let Some(id) = crate::CATALOG.locales().get(index).map(rune_i18n::LocaleInfo::id) else {
        return false;
    };
    let slots = STATES.get_or_init(|| (0..crate::CATALOG.locales().len()).map(|_| OnceLock::new()).collect());
    let Some(slot) = slots.get(index) else { return false };
    *slot.get_or_init(|| load_once(index, id)) == LoadState::Loaded
}

/// Approximate heap bytes retained by dynamically loaded locale blobs and state slots.
pub(crate) fn estimated_bytes() -> usize {
    let mut total = DIR
        .get()
        .and_then(Option::as_ref)
        .map_or(0, |p| p.as_os_str().len());
    let Some(slots) = STATES.get() else {
        return total;
    };
    total = total.saturating_add(slots.len().saturating_mul(std::mem::size_of::<OnceLock<LoadState>>()));
    let locales = crate::CATALOG.locales();
    for (index, slot) in slots.iter().enumerate() {
        if slot.get() == Some(&LoadState::Loaded)
            && let Some(id) = locales.get(index).map(rune_i18n::LocaleInfo::id)
            && let Ok(entry_idx) = BUNDLE_MANIFEST.binary_search_by_key(&id, |entry| entry.0)
        {
            let (_, txt_len, _, _, spans_len, _, _) = BUNDLE_MANIFEST[entry_idx];
            total = total.saturating_add(txt_len).saturating_add(spans_len);
        }
    }
    total
}
