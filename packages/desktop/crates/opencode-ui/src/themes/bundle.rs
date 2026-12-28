//! Lazy packaged-bundle loader for the minified desktop theme catalog (`themes.min.json`).
//!
//! When built with `OPENCODE_RUNE_BUNDLE_ASSETS=1` on macOS (`cfg(bundle_themes)`), `build.rs`
//! emits a static directory of non-default `(id, name, offset, len)` spans plus the inline `oc-2`
//! overlay object, and stages `themes.min.json` beside the executable for `build-app.sh` to copy
//! into `Contents/Resources/themes.min.json`.
//!
//! Listing themes (`themes::all`), checking `themes::is_bundled`, and painting or overlaying the
//! default `oc-2` theme perform zero disk reads. Accessing a non-default theme's tokens reads
//! `themes.min.json` at most once into an `Arc<str>` cached in a `OnceLock`, verifies its
//! compiled-in byte length and 128-bit FNV-1a digest, and closes the file handle immediately.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

use super::{AssetJson, DEFAULT, Info, ThemeSource, Tokens};

include!(concat!(env!("OUT_DIR"), "/themes_index.rs"));

const THEMES_FILE: &str = "themes.min.json";

static CATALOG: OnceLock<Option<Arc<str>>> = OnceLock::new();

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

fn bundle_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.parent()?.join("Resources").join(THEMES_FILE))
}

fn read_verified() -> Result<Arc<str>, String> {
    let path = bundle_path().ok_or_else(|| "could not resolve bundle Resources path".to_owned())?;
    let file = File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let expected_u64 =
        u64::try_from(EXPECTED_LEN).map_err(|_| "expected length overflow".to_owned())?;
    let meta_len = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?.len();
    if meta_len != expected_u64 {
        return Err(format!("size mismatch ({meta_len} bytes, expected {EXPECTED_LEN})"));
    }
    let mut buf = Vec::with_capacity(EXPECTED_LEN);
    file.take(expected_u64.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if buf.len() != EXPECTED_LEN {
        return Err(format!("read {} bytes, expected {EXPECTED_LEN}", buf.len()));
    }
    if fnv1a_128(&buf) != (EXPECTED_HASH_HI, EXPECTED_HASH_LO) {
        return Err("digest mismatch (stale or corrupt themes.min.json)".to_owned());
    }
    let text = String::from_utf8(buf)
        .map_err(|e| format!("themes.min.json is not valid UTF-8: {e}"))?;
    Ok(Arc::from(text))
}

fn load() -> Option<Arc<str>> {
    match read_verified() {
        Ok(raw) => Some(raw),
        Err(reason) => {
            writeln!(
                std::io::stderr(),
                "opencode-ui: warning=themes_bundle_unavailable reason={reason:?} fallback=default"
            )
            .ok();
            None
        }
    }
}

pub(super) fn initial_desktop() -> Vec<Arc<Info>> {
    std::iter::once(Arc::new(Info {
        id: DEFAULT.into(),
        name: "OpenCode".into(),
        source: ThemeSource::Bundled,
        tokens: Tokens::Asset { json: AssetJson::Static(DEFAULT_OC2_JSON), read: RwLock::new(None) },
    }))
    .chain(ENTRIES.iter().map(|&(id, name, offset, len)| {
        Arc::new(Info {
            id: id.into(),
            name: name.into(),
            source: ThemeSource::Bundled,
            tokens: Tokens::Asset { json: AssetJson::Bundled { offset, len }, read: RwLock::new(None) },
        })
    }))
    .collect()
}

pub(super) fn slice(offset: u32, len: u32) -> Option<&'static str> {
    let raw = CATALOG.get_or_init(load).as_deref()?;
    let start = usize::try_from(offset).ok()?;
    let len = usize::try_from(len).ok()?;
    let end = start.checked_add(len)?;
    if start <= end && end <= raw.len() && raw.is_char_boundary(start) && raw.is_char_boundary(end) {
        return raw.get(start..end);
    }
    None
}

pub(super) fn raw_bytes() -> usize {
    CATALOG.get().and_then(Option::as_deref).map_or(0, str::len)
}
