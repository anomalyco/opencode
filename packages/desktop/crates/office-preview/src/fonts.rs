//! The faces documents draw with, as Desktop's `fonts.ts` picks them: BetterOffice's bundled
//! faces, metric-compatible ones first (Carlito for Calibri, Caladea for Cambria, Liberation for
//! Arial, Times New Roman and Courier New), then the Office application's own fallbacks. The Latin
//! and international packs are compiled in. The Chinese, Japanese and Korean pack (27 MB) is not:
//! it is installed on first need (`cjk.rs`), and until then those scripts fall back lazily to OS
//! system CJK fonts (`system_cjk.rs`) so Chinese, Japanese, and Korean text renders immediately
//! across Word, PowerPoint, and Excel even offline or on restricted networks.
//!
//! Loaded face bytes are deduplicated process-wide behind weak `vello::peniko::WeakBlob<u8>`
//! entries so active documents and aliased families share one `Blob<u8>` allocation while font
//! memory frees automatically as soon as the last document referencing a face closes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use betteroffice_fonts::{BundledFontOptions, BundledFonts, FontFaceHandle, FontLoading, FontManager, FontPack, FontProvider, FontSource, LastResortOffice};
use vello::peniko::{Blob, WeakBlob};

/// Threshold at which dead weak entries are swept from the process-wide font tables.
const PRUNE_THRESHOLD: usize = 64;

type BundledBlobKey = (Option<PathBuf>, String, bool, bool);

enum SystemEntry {
    Missing,
    Loaded(WeakBlob<u8>),
}

fn bundled_blobs() -> &'static Mutex<HashMap<BundledBlobKey, WeakBlob<u8>>> {
    static CACHE: OnceLock<Mutex<HashMap<BundledBlobKey, WeakBlob<u8>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn system_blobs() -> &'static Mutex<HashMap<PathBuf, SystemEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, SystemEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Reads an OS font file and shares its bytes as a weak-cached `Blob<u8>` while any open
/// document holds it; frees automatically when all referencing documents close.
pub fn load_system_blob(path: &Path) -> Option<Blob<u8>> {
    if let Ok(cache) = system_blobs().lock() {
        match cache.get(path) {
            Some(SystemEntry::Missing) => return None,
            Some(SystemEntry::Loaded(weak)) => {
                if let Some(blob) = weak.upgrade() {
                    return Some(blob);
                }
            }
            None => {}
        }
    }
    let loaded = std::fs::read(path).ok().map(Blob::from);
    if let Ok(mut cache) = system_blobs().lock() {
        if cache.len() >= PRUNE_THRESHOLD {
            cache.retain(|_, entry| match entry {
                SystemEntry::Missing => true,
                SystemEntry::Loaded(w) => w.upgrade().is_some(),
            });
        }
        match &loaded {
            Some(blob) => {
                // Another thread may have inserted while we read from disk; prefer the live one.
                if let Some(SystemEntry::Loaded(existing)) = cache.get(path)
                    && let Some(live) = existing.upgrade()
                {
                    return Some(live);
                }
                cache.insert(path.to_path_buf(), SystemEntry::Loaded(blob.downgrade()));
            }
            None => {
                cache.insert(path.to_path_buf(), SystemEntry::Missing);
            }
        }
    }
    loaded
}

/// The bundled faces, the CJK pack's when it is installed.
#[derive(Clone)]
pub struct FontPacks {
    provider: Arc<Packs>,
}

struct Packs {
    compiled: BundledFonts,
    cjk: Option<BundledFonts>,
    cjk_dir: Option<PathBuf>,
}

impl FontPacks {
    /// The compiled-in packs, with the CJK pack installed in `cjk` when it is complete there.
    pub fn new(cjk: Option<&Path>) -> FontPacks {
        let compiled = BundledFonts::new(BundledFontOptions { packs: vec![FontPack::Latin, FontPack::Intl], base_url: None }).unwrap_or_default();
        let cjk_fonts = cjk
            .and_then(|dir| BundledFonts::from_pack_directories(vec![(FontPack::Cjk, dir.to_path_buf())]).ok())
            .filter(|b| b.pack_diagnostics().is_empty() && b.bundled_packs().is_some_and(|p| p.contains(&FontPack::Cjk)));
        let cjk_dir = cjk_fonts.as_ref().and_then(|_| cjk.map(Path::to_path_buf));
        FontPacks { provider: Arc::new(Packs { compiled, cjk: cjk_fonts, cjk_dir }) }
    }

    pub fn has_cjk(&self) -> bool {
        self.provider.cjk.is_some()
    }

    /// The source BetterOffice's engines open files with.
    pub fn source(&self) -> FontSource {
        FontSource::Provider(self.provider.clone())
    }

    /// The faces a run in `family` draws with, in fallback order: the family's own or its
    /// substitute, a face for each of `scripts` (`cjk-sc`, `arabic`...), the glyph fallback, and
    /// the application's last resort.
    pub fn resolve(&self, family: &str, bold: bool, italic: bool, scripts: &[String], office: LastResortOffice) -> Vec<FontFaceHandle> {
        FontManager::new(&self.source(), FontLoading::OnDemand).map(|m| m.resolve(family, bold, italic, scripts, office)).unwrap_or_default()
    }

    /// The face that covers `script` (`arabic`, `hebrew`, `cjk-sc`...), when a pack has one.
    pub fn script_face(&self, script: &str, bold: bool) -> Option<FontFaceHandle> {
        self.provider.resolve_script_fallback(script, bold, false)
    }

    /// Loads `handle`'s bytes into a process-wide weak-cached `Blob<u8>`, sharing one allocation
    /// across aliased families and concurrent open documents without pinning closed fonts in RAM.
    pub fn load_blob(&self, handle: &FontFaceHandle) -> Option<Blob<u8>> {
        if let Some(blob) = crate::system_cjk::load_blob_for_handle(handle) {
            return Some(blob);
        }
        let key = (self.provider.cjk_dir.clone(), handle.family.clone(), handle.bold, handle.italic);
        if let Ok(cache) = bundled_blobs().lock()
            && let Some(weak) = cache.get(&key)
            && let Some(hit) = weak.upgrade()
        {
            return Some(hit);
        }
        let blob = Blob::from(handle.load().ok()?);
        if let Ok(mut cache) = bundled_blobs().lock() {
            if let Some(existing) = cache.get(&key).and_then(WeakBlob::upgrade) {
                return Some(existing);
            }
            if cache.len() >= PRUNE_THRESHOLD {
                cache.retain(|_, w| w.upgrade().is_some());
            }
            cache.insert(key, blob.downgrade());
        }
        Some(blob)
    }

    /// The first face `resolve` gives, loaded as a shared `Blob<u8>`.
    pub fn face_blob(&self, family: &str, bold: bool, italic: bool, office: LastResortOffice) -> Option<(FontFaceHandle, Blob<u8>)> {
        self.resolve(family, bold, italic, &[], office)
            .into_iter()
            .find_map(|h| self.load_blob(&h).map(|blob| (h, blob)))
    }

    /// The first face `resolve` gives, loaded.
    pub fn face(&self, family: &str, bold: bool, italic: bool, office: LastResortOffice) -> Option<(FontFaceHandle, Vec<u8>)> {
        self.face_blob(family, bold, italic, office).map(|(h, blob)| (h, blob.data().to_vec()))
    }
}

impl FontProvider for Packs {
    fn resolve_family(&self, family: &str, bold: bool, italic: bool) -> Option<FontFaceHandle> {
        self.compiled.resolve_family(family, bold, italic).or_else(|| self.cjk.as_ref()?.resolve_family(family, bold, italic))
    }

    fn resolve_script_fallback(&self, script: &str, bold: bool, italic: bool) -> Option<FontFaceHandle> {
        if script.starts_with("cjk") {
            return match &self.cjk {
                Some(cjk) => cjk.resolve_script_fallback(script, bold, italic),
                None => crate::system_cjk::resolve_handle("", script, bold),
            };
        }
        self.compiled.resolve_script_fallback(script, bold, italic)
    }

    fn resolve_family_script_fallback(&self, family: &str, script: &str, bold: bool, italic: bool) -> Option<FontFaceHandle> {
        if script.starts_with("cjk") {
            return match &self.cjk {
                Some(cjk) => cjk.resolve_family_script_fallback(family, script, bold, italic),
                None => crate::system_cjk::resolve_handle(family, script, bold),
            };
        }
        self.compiled.resolve_family_script_fallback(family, script, bold, italic)
    }

    fn resolve_glyph_fallback(&self, family: &str, bold: bool, italic: bool, office: LastResortOffice) -> Option<FontFaceHandle> {
        self.compiled.resolve_glyph_fallback(family, bold, italic, office)
    }

    fn resolve_last_resort(&self, family: &str, bold: bool, italic: bool, office: LastResortOffice) -> FontFaceHandle {
        self.compiled.resolve_last_resort(family, bold, italic, office)
    }

    /// Returns `None` so `FontManager::resolve` preserves OS system CJK fallback handles alongside
    /// bundled faces; `self.compiled` and `self.cjk` already enforce their own pack membership.
    fn bundled_packs(&self) -> Option<Vec<FontPack>> {
        None
    }
}

/// Whether `ch` is a Chinese, Japanese or Korean character needing CJK faces.
pub fn cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x2E80..=0x9FFF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7FF
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE6F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x3FFFF
    )
}

/// Specific regional CJK script for `ch` when its code point uniquely identifies Japanese Kana,
/// Korean Hangul, or Traditional Chinese Bopomofo; `None` for shared Han/CJK punctuation or
/// non-CJK characters.
pub fn explicit_cjk_script(ch: char) -> Option<&'static str> {
    match ch as u32 {
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => Some("cjk-jp"),
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF | 0xFFA0..=0xFFDC => {
            Some("cjk-kr")
        }
        0x3100..=0x312F | 0x31A0..=0x31BF => Some("cjk-tc"),
        _ => None,
    }
}

/// Whether `text` holds Chinese, Japanese or Korean characters, which need CJK faces to draw.
pub fn cjk_text(text: &str) -> bool {
    text.chars().any(cjk_char)
}
