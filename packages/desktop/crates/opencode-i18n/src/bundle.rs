//! A language's messages loaded on demand from external files beside the binary
//! (`Contents/Resources/i18n/<id>.{txt,spans}` in packaged macOS `.app` bundles,
//! `<prefix>/share/<slug>/i18n/<id>.{txt,spans}` in packaged Linux installs, or
//! `i18n/<id>.{txt,spans}` beside the executable on Windows and non-packaged builds such as
//! `dev-fast`), whose binary embeds English only (`build.rs`).
//!
//! Files are the build's own blobs, verified against the build's compiled-in length and 128-bit
//! FNV-1a manifest before leaking into the catalog. Each chosen locale is read once with bounded
//! synchronous I/O and its OS handle closes immediately (no persistent Windows file locks during
//! updates or delta patching, and no `unsafe` memory map).

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

include!(concat!(env!("OUT_DIR"), "/bundle_manifest.rs"));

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

/// Reads `path` with an upper bound matching `expected_len` and verifies its 128-bit digest.
/// The file handle is closed before returning.
fn read_verified(path: &Path, expected_len: usize, expected_h1: u64, expected_h2: u64) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let expected_u64 = u64::try_from(expected_len).map_err(|_| "expected length overflow".to_owned())?;
    let meta_len = file.metadata().map_err(|e| e.to_string())?.len();
    if meta_len != expected_u64 {
        return Err(format!("size mismatch ({meta_len} bytes, expected {expected_len})"));
    }
    let mut buf = Vec::with_capacity(expected_len);
    file.take(expected_u64.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() != expected_len {
        return Err(format!("read {} bytes, expected {expected_len}", buf.len()));
    }
    let (h1, h2) = fnv1a_128(&buf);
    if (h1, h2) != (expected_h1, expected_h2) {
        return Err("digest mismatch (stale or corrupt locale file)".to_owned());
    }
    Ok(buf)
}

fn validate_spans(text: &str, spans: &[u8]) -> Result<(), String> {
    let key_count = crate::CATALOG.keys().len();
    let Some(expected) = key_count.checked_mul(8) else {
        return Err("catalog key count overflow".to_owned());
    };
    if spans.len() != expected {
        return Err(format!("span table has {} bytes, expected {expected} ({key_count} keys)", spans.len()));
    }
    let (chunks, _) = spans.as_chunks::<8>();
    for (key, chunk) in chunks.iter().enumerate() {
        let start = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let len = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let valid = if start == u32::MAX {
            len == 0
        } else {
            start
                .checked_add(len)
                .and_then(|end| text.get(start as usize..end as usize))
                .is_some()
        };
        if !valid {
            return Err(format!("invalid span ({start}, {len}) at key {key}"));
        }
    }
    Ok(())
}

fn load_once(index: usize, id: &str) -> LoadState {
    let Ok(entry_idx) = BUNDLE_MANIFEST.binary_search_by_key(&id, |entry| entry.0) else {
        writeln!(std::io::stderr(), "i18n: {id}: missing from build bundle manifest").ok();
        return LoadState::Unavailable;
    };
    let (_, txt_len, txt_h1, txt_h2, spans_len, spans_h1, spans_h2) = BUNDLE_MANIFEST[entry_idx];
    let Some(dir) = i18n_dir() else {
        writeln!(std::io::stderr(), "i18n: locale directory missing beside executable; falling back for {id}").ok();
        return LoadState::Unavailable;
    };
    let txt_bytes = match read_verified(&dir.join(format!("{id}.txt")), txt_len, txt_h1, txt_h2) {
        Ok(bytes) => bytes,
        Err(e) => {
            writeln!(std::io::stderr(), "i18n: {id}.txt in {}: {e}", dir.display()).ok();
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
    let spans = match read_verified(&dir.join(format!("{id}.spans")), spans_len, spans_h1, spans_h2) {
        Ok(bytes) => bytes,
        Err(e) => {
            writeln!(std::io::stderr(), "i18n: {id}.spans in {}: {e}", dir.display()).ok();
            return LoadState::Unavailable;
        }
    };
    if let Err(e) = validate_spans(&text, &spans) {
        writeln!(std::io::stderr(), "i18n: {id}: {e}").ok();
        return LoadState::Unavailable;
    }
    // The catalog hands out `&'static str`s into the text.
    match crate::CATALOG.load_blob(index, Box::leak(text.into_boxed_str()), Box::leak(spans.into_boxed_slice())) {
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
