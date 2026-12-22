//! Lazy, weak-cached OS system CJK font discovery and single-face SFNT extraction across Windows,
//! macOS, and Linux.
//!
//! Used as an immediate fallback by Word, PowerPoint, and Excel previews whenever BetterOffice's
//! optional 27 MiB Noto CJK font pack is not installed yet (first open, offline, or restricted
//! networks). Every `.ttc` font collection is unpacked to a single standalone SFNT face so
//! `skrifa::FontRef::new` (used by `ooxml_text::FontStore`, `docx_layout`, and `pptx_render`) and
//! `pptx_render`'s 32 MiB per-font ceiling accept it cleanly.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use betteroffice_fonts::{FontError, FontFaceHandle};
use rustybuzz::ttf_parser::{self, PlatformId, name_id};
use vello::peniko::{Blob, WeakBlob};

/// Prefix identifying handles created by this module so `FontPacks::load_blob` can share their
/// weak-cached `Blob<u8>` directly without copying bytes through `FontFaceHandle::load`.
const HANDLE_PREFIX: &str = "system-cjk:";

/// Maximum standalone SFNT size accepted by `pptx-render` (`MAX_FONT_BYTES = 32 MiB`).
const MAX_SFNT_BYTES: usize = 32 * 1024 * 1024;

/// Maximum font or `.ttc` collection file size read from disk (`128 MiB`: generous for
/// `PingFang.ttc` and `NotoSansCJK.ttc` while bounding RAM).
const MAX_FONT_FILE_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum number of faces inspected or accepted in a `.ttc` font collection.
const MAX_TTC_FACES: u32 = 256;

/// Sweep dead weak entries from the process-wide system SFNT cache above this size.
const PRUNE_THRESHOLD: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CjkScript {
    Sc,
    Tc,
    Jp,
    Kr,
}

impl CjkScript {
    fn from_tag(script: &str) -> Self {
        if script.eq_ignore_ascii_case("cjk-tc") {
            Self::Tc
        } else if script.eq_ignore_ascii_case("cjk-jp") {
            Self::Jp
        } else if script.eq_ignore_ascii_case("cjk-kr") {
            Self::Kr
        } else {
            Self::Sc
        }
    }

    /// Script-representative characters that a face must ALL cover to qualify for this region.
    fn required_chars(self) -> &'static [char] {
        match self {
            Self::Sc => &['中', '国', '简'],
            Self::Tc => &['中', '繁', '體'],
            Self::Jp => &['あ', 'ア', '漢'],
            Self::Kr => &['한', '글'],
        }
    }
}

/// A standalone SFNT OS CJK face ready for `docx_layout`, `ooxml_text`, `pptx_render`, and Vello.
pub struct LoadedSystemFace {
    pub blob: Blob<u8>,
    pub bold: bool,
    pub italic: bool,
}

#[derive(Clone)]
struct ResolvedFace {
    path: PathBuf,
    face_index: u32,
    bold: bool,
    italic: bool,
    handle_family: String,
}

enum CachedSfnt {
    Missing,
    Loaded { blob: WeakBlob<u8>, bold: bool, italic: bool },
}

fn sfnt_cache() -> &'static Mutex<HashMap<(PathBuf, u32), CachedSfnt>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, u32), CachedSfnt>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn resolved_cache() -> &'static Mutex<HashMap<(CjkScript, bool, bool), Option<ResolvedFace>>> {
    static CACHE: OnceLock<Mutex<HashMap<(CjkScript, bool, bool), Option<ResolvedFace>>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn handle_specs() -> &'static Mutex<HashMap<String, (PathBuf, u32)>> {
    static SPECS: OnceLock<Mutex<HashMap<String, (PathBuf, u32)>>> = OnceLock::new();
    SPECS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Resolves an OS system CJK fallback `FontFaceHandle` for `(family, script, bold)`.
/// Runs lazily on first CJK script request; never touches disk for ASCII-only documents.
pub fn resolve_handle(family: &str, script: &str, bold: bool) -> Option<FontFaceHandle> {
    let script = CjkScript::from_tag(script);
    let serif = is_serif_cjk_family(family);
    let key = (script, serif, bold);
    let cached = {
        let guard = resolved_cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.get(&key).cloned()
    };
    let (spec, seed_blob) = match cached {
        Some(hit) => (hit?, None),
        None => {
            let found = discover_face(script, serif, bold);
            let mut guard = resolved_cache().lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(key, found.as_ref().map(|(s, _)| s.clone()));
            let (spec, blob) = found?;
            (spec, Some(blob))
        }
    };
    {
        let mut specs = handle_specs().lock().unwrap_or_else(|e| e.into_inner());
        specs.insert(spec.handle_family.clone(), (spec.path.clone(), spec.face_index));
    }
    let path = spec.path.clone();
    let face_index = spec.face_index;
    // Holding `seed_blob` inside this short-lived handle keeps the weak cache entry live across
    // the immediate `FontPacks::load_blob` call without reading or unpacking the font file twice;
    // once the handle and all documents drop, the weak entry releases RAM automatically.
    Some(FontFaceHandle::new(spec.handle_family, spec.bold, spec.italic, move || {
        if let Some(blob) = &seed_blob {
            return Ok(blob.data().to_vec());
        }
        load_sfnt_face(&path, face_index).map(|face| face.blob.data().to_vec()).ok_or_else(|| {
            FontError::InvalidFontData(format!("system CJK face {}#{face_index} is unavailable", path.display()))
        })
    }))
}

/// Zero-copy shared `Blob<u8>` lookup for handles returned by [`resolve_handle`].
pub fn load_blob_for_handle(handle: &FontFaceHandle) -> Option<Blob<u8>> {
    if !handle.family.starts_with(HANDLE_PREFIX) {
        return None;
    }
    let (path, face_index) = {
        let specs = handle_specs().lock().unwrap_or_else(|e| e.into_inner());
        specs.get(&handle.family).cloned()?
    };
    load_sfnt_face(&path, face_index).map(|face| face.blob)
}

/// Loads the next readable OS CJK fallback face ordered for `script` starting at `*cursor`,
/// advancing `*cursor`. Used by Excel's per-character CJK fallback when a glyph is missing from
/// the primary face chain.
pub fn load_fallback_at(script: &str, cursor: &mut usize) -> Option<LoadedSystemFace> {
    let candidates = fallback_candidates(CjkScript::from_tag(script));
    while *cursor < candidates.len() {
        let (path, face_script) = &candidates[*cursor];
        *cursor += 1;
        let Some(raw) = read_font_file(path) else {
            continue;
        };
        let Some(face_index) = pick_face_in_bytes(&raw, *face_script, false) else {
            continue;
        };
        if let Some(loaded) = load_sfnt_from_bytes(path, face_index, &raw) {
            return Some(loaded);
        }
    }
    None
}

fn read_font_file(path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_FONT_FILE_BYTES {
        return None;
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0).saturating_add(1));
    std::io::Read::take(file, MAX_FONT_FILE_BYTES + 1).read_to_end(&mut buf).ok()?;
    if buf.is_empty() || buf.len() as u64 > MAX_FONT_FILE_BYTES {
        return None;
    }
    Some(buf)
}

fn discover_face(script: CjkScript, serif: bool, bold: bool) -> Option<(ResolvedFace, Blob<u8>)> {
    for path in candidate_paths(script, serif, bold) {
        let Some(raw) = read_font_file(&path) else {
            continue;
        };
        let Some(face_index) = pick_face_in_bytes(&raw, script, bold) else {
            continue;
        };
        let Some(loaded) = load_sfnt_from_bytes(&path, face_index, &raw) else {
            continue;
        };
        let handle_family = format!("{HANDLE_PREFIX}{}#{face_index}", path.display());
        let spec = ResolvedFace { path, face_index, bold: loaded.bold, italic: loaded.italic, handle_family };
        return Some((spec, loaded.blob));
    }
    None
}

fn load_sfnt_face(path: &Path, face_index: u32) -> Option<LoadedSystemFace> {
    let key = (path.to_path_buf(), face_index);
    {
        let cache = sfnt_cache().lock().unwrap_or_else(|e| e.into_inner());
        match cache.get(&key) {
            Some(CachedSfnt::Missing) => return None,
            Some(CachedSfnt::Loaded { blob, bold, italic }) => {
                if let Some(live) = blob.upgrade() {
                    return Some(LoadedSystemFace { blob: live, bold: *bold, italic: *italic });
                }
            }
            None => {}
        }
    }
    match read_font_file(path) {
        Some(bytes) => load_sfnt_from_bytes(path, face_index, &bytes),
        None => {
            sfnt_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key, CachedSfnt::Missing);
            None
        }
    }
}

fn load_sfnt_from_bytes(path: &Path, face_index: u32, raw: &[u8]) -> Option<LoadedSystemFace> {
    let key = (path.to_path_buf(), face_index);
    {
        let cache = sfnt_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(CachedSfnt::Loaded { blob, bold, italic }) = cache.get(&key)
            && let Some(live) = blob.upgrade()
        {
            return Some(LoadedSystemFace { blob: live, bold: *bold, italic: *italic });
        }
    }
    let sfnt = extract_standalone_sfnt(raw, face_index);
    let parsed_style = sfnt.as_ref().and_then(|bytes| {
        let face = ttf_parser::Face::parse(bytes, 0).ok()?;
        Some((face.is_bold() || face.weight().to_number() >= 600, face.is_italic()))
    });
    let mut cache = sfnt_cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= PRUNE_THRESHOLD {
        cache.retain(|_, entry| match entry {
            CachedSfnt::Missing => true,
            CachedSfnt::Loaded { blob, .. } => blob.upgrade().is_some(),
        });
    }
    match (sfnt, parsed_style) {
        (Some(bytes), Some((bold, italic))) => {
            if let Some(CachedSfnt::Loaded { blob, bold: b, italic: i }) = cache.get(&key)
                && let Some(live) = blob.upgrade()
            {
                return Some(LoadedSystemFace { blob: live, bold: *b, italic: *i });
            }
            let blob = Blob::from(bytes);
            cache.insert(key, CachedSfnt::Loaded { blob: blob.downgrade(), bold, italic });
            Some(LoadedSystemFace { blob, bold, italic })
        }
        _ => {
            cache.insert(key, CachedSfnt::Missing);
            None
        }
    }
}

fn ttc_face_count(raw: &[u8]) -> Option<u32> {
    if !raw.starts_with(b"ttcf") {
        return None;
    }
    let num_fonts = read_be_u32(raw, 8)?;
    if num_fonts == 0 || num_fonts > MAX_TTC_FACES {
        return None;
    }
    let offsets_len = usize::try_from(num_fonts).ok()?.checked_mul(4)?;
    if 12usize.checked_add(offsets_len)? > raw.len() {
        return None;
    }
    Some(num_fonts)
}

fn face_has_glyph(face: &ttf_parser::Face<'_>, ch: char) -> bool {
    face.glyph_index(ch).is_some_and(|g| g.0 != 0)
}

fn pick_face_in_bytes(raw: &[u8], script: CjkScript, bold: bool) -> Option<u32> {
    if raw.len() < 12 {
        return None;
    }
    let count = if raw.starts_with(b"ttcf") { ttc_face_count(raw)? } else { 1 };
    let target_weight = if bold { 700i32 } else { 400i32 };
    let required = script.required_chars();
    let mut best: Option<(i32, u32)> = None;
    for index in 0..count {
        let Ok(face) = ttf_parser::Face::parse(raw, index) else { continue };
        if !required.iter().all(|&ch| face_has_glyph(&face, ch)) {
            continue;
        }
        let mut score = score_face_names(&face, script);
        if script == CjkScript::Kr && face_has_glyph(&face, '中') {
            score += 10;
        }
        if face.is_italic() {
            score -= 60;
        }
        let weight = i32::from(face.weight().to_number());
        score += 30 - ((weight - target_weight).abs() / 25).min(30);
        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, index));
        }
    }
    best.map(|(_, index)| index)
}

fn score_face_names(face: &ttf_parser::Face<'_>, script: CjkScript) -> i32 {
    let mut combined = String::new();
    for name in face.names() {
        if !matches!(name.name_id, name_id::FAMILY | name_id::TYPOGRAPHIC_FAMILY | name_id::FULL_NAME | name_id::POST_SCRIPT_NAME) {
            continue;
        }
        let text = if name.is_unicode() {
            name.to_string()
        } else if name.platform_id == PlatformId::Macintosh && name.encoding_id == 0 && name.name.is_ascii() {
            std::str::from_utf8(name.name).ok().map(str::to_owned)
        } else {
            None
        };
        if let Some(text) = text {
            combined.push(' ');
            combined.push_str(&text.to_ascii_lowercase());
        }
    }
    if combined.is_empty() {
        return 0;
    }
    let mut score = match script {
        CjkScript::Sc => {
            let pos = [" sc", "-sc", "sc-", "cjksc", "hans", "gb", "yahei", "simsun", "dengxian", "cn"].iter().any(|&n| combined.contains(n));
            let neg = [" tc", "-tc", " hk", "-hk", " jp", "-jp", " kr", "-kr"].iter().any(|&n| combined.contains(n));
            (if pos { 100 } else { 0 }) - if neg { 40 } else { 0 }
        }
        CjkScript::Tc => {
            let pos = [" tc", "-tc", "tc-", "cjktc", "hant", "jhenghei", "mingliu", " hk"].iter().any(|&n| combined.contains(n));
            let neg = [" sc", "-sc", " jp", "-jp", " kr", "-kr"].iter().any(|&n| combined.contains(n));
            (if pos { 100 } else { 0 }) - if neg { 40 } else { 0 }
        }
        CjkScript::Jp => {
            let pos = [" jp", "-jp", "jp-", "cjkjp", "gothic", "mincho", "meiryo", "yu ", "hiragino"].iter().any(|&n| combined.contains(n));
            let neg = [" kr", "-kr", " tc", "-tc", " hk", " sc", "-sc", " gb"].iter().any(|&n| combined.contains(n));
            (if pos { 100 } else { 0 }) - if neg { 40 } else { 0 }
        }
        CjkScript::Kr => {
            let pos = [" kr", "-kr", "kr-", "cjkkr", "malgun", "gothicneo", "nanum", "gulim", "batang"].iter().any(|&n| combined.contains(n));
            let neg = [" jp", "-jp", " tc", "-tc", " sc", "-sc"].iter().any(|&n| combined.contains(n));
            (if pos { 100 } else { 0 }) - if neg { 40 } else { 0 }
        }
    };
    if combined.contains(" ui") || combined.contains("mono") {
        score -= 20;
    }
    score
}

/// Extracts a standalone SFNT (`.ttf` / `.otf`) for `face_index` from raw font bytes (unpacking
/// `.ttc` TrueType Collections when needed), validates required tables (`head`, `hhea`, `OS/2`)
/// and the 32 MiB per-font ceiling, recomputes SFNT offset-table search fields, and fixes
/// `head.checkSumAdjustment` for the emitted standalone font.
fn extract_standalone_sfnt(raw: &[u8], face_index: u32) -> Option<Vec<u8>> {
    if !raw.starts_with(b"ttcf") {
        if face_index != 0 || raw.len() > MAX_SFNT_BYTES || !has_required_sfnt_tables(raw, 0) {
            return None;
        }
        return Some(raw.to_vec());
    }
    let num_fonts = ttc_face_count(raw)?;
    if face_index >= num_fonts {
        return None;
    }
    let offset_pos = 12usize.checked_add(usize::try_from(face_index).ok()?.checked_mul(4)?)?;
    let dir_offset = usize::try_from(read_be_u32(raw, offset_pos)?).ok()?;
    if !has_required_sfnt_tables(raw, dir_offset) {
        return None;
    }
    let num_tables_u16 = read_be_u16(raw, dir_offset.checked_add(4)?)?;
    if num_tables_u16 == 0 {
        return None;
    }
    let tables_x16 = num_tables_u16.checked_mul(16)?;
    let entry_selector = (u16::BITS - 1 - num_tables_u16.leading_zeros()) as u16;
    let search_range = (1u16 << entry_selector).checked_mul(16)?;
    let range_shift = tables_x16.checked_sub(search_range)?;
    let num_tables = usize::from(num_tables_u16);
    let records_start = dir_offset.checked_add(12)?;
    let records_len = num_tables.checked_mul(16)?;
    if records_start.checked_add(records_len)? > raw.len() {
        return None;
    }
    let mut total_len = 12usize.checked_add(records_len)?;
    let mut tables = Vec::with_capacity(num_tables);
    let mut head_loc: Option<(usize, usize, usize)> = None;
    for i in 0..num_tables {
        let rec = records_start + i * 16;
        let offset = usize::try_from(read_be_u32(raw, rec + 8)?).ok()?;
        let length = usize::try_from(read_be_u32(raw, rec + 12)?).ok()?;
        if offset.checked_add(length)? > raw.len() {
            return None;
        }
        let padded = length.checked_add(3)? & !3;
        if &raw[rec..rec + 4] == b"head" {
            if length < 12 || head_loc.is_some() {
                return None;
            }
            head_loc = Some((12 + i * 16, total_len, padded));
        }
        tables.push((rec, offset, length, total_len));
        total_len = total_len.checked_add(padded)?;
        if total_len > MAX_SFNT_BYTES {
            return None;
        }
    }
    let (head_rec_offset, head_out_offset, head_padded_len) = head_loc?;
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&raw[dir_offset..dir_offset + 4]);
    out.extend_from_slice(&num_tables_u16.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    for &(rec, _, length, new_offset) in &tables {
        out.extend_from_slice(&raw[rec..rec + 8]);
        out.extend_from_slice(&u32::try_from(new_offset).ok()?.to_be_bytes());
        out.extend_from_slice(&u32::try_from(length).ok()?.to_be_bytes());
    }
    for &(_, offset, length, _) in &tables {
        out.extend_from_slice(&raw[offset..offset + length]);
        let rem = length & 3;
        let pad = if rem == 0 { 0 } else { 4 - rem };
        out.extend_from_slice(&[0u8; 3][..pad]);
    }
    let adj_start = head_out_offset.checked_add(8)?;
    let adj_end = adj_start.checked_add(4)?;
    out.get_mut(adj_start..adj_end)?.fill(0);
    let head_sum = sfnt_checksum(out.get(head_out_offset..head_out_offset.checked_add(head_padded_len)?)?);
    out.get_mut(head_rec_offset + 4..head_rec_offset + 8)?.copy_from_slice(&head_sum.to_be_bytes());
    let file_sum = sfnt_checksum(&out);
    let check_sum_adjustment = 0xB1B0_AFBAu32.wrapping_sub(file_sum);
    out.get_mut(adj_start..adj_end)?.copy_from_slice(&check_sum_adjustment.to_be_bytes());
    Some(out)
}

fn sfnt_checksum(bytes: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut chunks = bytes.chunks_exact(4);
    for chunk in &mut chunks {
        sum = sum.wrapping_add(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 4];
        tail[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(tail));
    }
    sum
}

fn has_required_sfnt_tables(raw: &[u8], dir_offset: usize) -> bool {
    let Some(magic_end) = dir_offset.checked_add(4) else { return false };
    let Some(magic) = raw.get(dir_offset..magic_end) else { return false };
    if magic != [0, 1, 0, 0] && magic != b"OTTO" && magic != b"true" {
        return false;
    }
    let Some(num_tables) = read_be_u16(raw, magic_end).map(usize::from) else { return false };
    let Some(records_start) = dir_offset.checked_add(12) else { return false };
    let Some(records_end) = num_tables.checked_mul(16).and_then(|n| records_start.checked_add(n)) else {
        return false;
    };
    if records_end > raw.len() {
        return false;
    }
    let (mut head, mut hhea, mut os2) = (false, false, false);
    for i in 0..num_tables {
        let rec = records_start + i * 16;
        match &raw[rec..rec + 4] {
            b"head" => head = true,
            b"hhea" => hhea = true,
            b"OS/2" => os2 = true,
            _ => {}
        }
    }
    head && hhea && os2
}

fn read_be_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn is_serif_cjk_family(family: &str) -> bool {
    let lower = family.trim().to_lowercase();
    [
        "simsun", "nsimsun", "fangsong", "kaiti", "songti", "stsong", "stfangsong", "stkaiti",
        "mingliu", "pmingliu", "dfkai-sb", "mincho", "batang", "noto serif cjk", "noto serif sc",
        "noto serif tc", "source han serif", "宋体", "新宋体", "仿宋", "楷体", "新細明體",
        "細明體", "標楷體", "明朝", "바탕",
    ]
    .iter()
    .any(|&needle| lower.contains(needle))
}

fn fallback_candidates(primary: CjkScript) -> &'static [(PathBuf, CjkScript)] {
    static ALL: OnceLock<[Vec<(PathBuf, CjkScript)>; 4]> = OnceLock::new();
    let idx = match primary {
        CjkScript::Sc => 0,
        CjkScript::Tc => 1,
        CjkScript::Jp => 2,
        CjkScript::Kr => 3,
    };
    let table = ALL.get_or_init(|| {
        const ORDERS: [[CjkScript; 4]; 4] = [
            [CjkScript::Sc, CjkScript::Tc, CjkScript::Jp, CjkScript::Kr],
            [CjkScript::Tc, CjkScript::Sc, CjkScript::Jp, CjkScript::Kr],
            [CjkScript::Jp, CjkScript::Sc, CjkScript::Tc, CjkScript::Kr],
            [CjkScript::Kr, CjkScript::Sc, CjkScript::Tc, CjkScript::Jp],
        ];
        ORDERS.map(|order| {
            let mut out = Vec::new();
            for script in order {
                for path in candidate_paths(script, false, false) {
                    let pair = (path, script);
                    if !out.contains(&pair) {
                        out.push(pair);
                    }
                }
            }
            out
        })
    });
    &table[idx]
}

#[cfg(target_os = "windows")]
fn candidate_paths(script: CjkScript, serif: bool, bold: bool) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(root) = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR")) {
        dirs.push(PathBuf::from(root).join("Fonts"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("Microsoft").join("Windows").join("Fonts"));
    }
    let names: &[&str] = match (script, serif, bold) {
        (CjkScript::Sc, true, _) => &[
            "simsun.ttc", "simfang.ttf", "simkai.ttf", "msyh.ttc", "Deng.ttf", "simhei.ttf",
            "msjh.ttc", "NotoSerifCJK-Regular.ttc", "NotoSansCJK-Regular.ttc", "YuGothR.ttc",
        ],
        (CjkScript::Sc, false, true) => &[
            "msyhbd.ttc", "Dengb.ttf", "msyh.ttc", "Deng.ttf", "simhei.ttf", "simsun.ttc",
            "msjh.ttc", "NotoSansCJK-Bold.ttc", "NotoSansCJK-Regular.ttc", "YuGothR.ttc",
        ],
        (CjkScript::Sc, false, false) => &[
            "msyh.ttc", "Deng.ttf", "simhei.ttf", "simsun.ttc", "msjh.ttc",
            "NotoSansCJK-Regular.ttc", "NotoSansSC-Regular.otf", "NotoSansSC-Regular.ttf",
            "YuGothR.ttc", "malgun.ttf",
        ],
        (CjkScript::Tc, _, true) => &["msjhbd.ttc", "msjh.ttc", "mingliub.ttc", "msyhbd.ttc", "msyh.ttc", "simsun.ttc"],
        (CjkScript::Tc, _, false) => &["msjh.ttc", "mingliub.ttc", "msyh.ttc", "simsun.ttc", "Deng.ttf", "simhei.ttf"],
        (CjkScript::Jp, _, true) => &["YuGothB.ttc", "meiryob.ttc", "YuGothR.ttc", "meiryo.ttc", "msgothic.ttc", "msyh.ttc"],
        (CjkScript::Jp, _, false) => &["YuGothR.ttc", "meiryo.ttc", "msgothic.ttc", "msyh.ttc", "simsun.ttc"],
        (CjkScript::Kr, _, true) => &["malgunbd.ttf", "malgun.ttf", "gulim.ttc", "batang.ttc", "msyh.ttc"],
        (CjkScript::Kr, _, false) => &["malgun.ttf", "gulim.ttc", "batang.ttc", "msyh.ttc"],
    };
    let mut out = Vec::with_capacity(dirs.len() * names.len());
    for name in names {
        for dir in &dirs {
            out.push(dir.join(name));
        }
    }
    out
}

#[cfg(target_os = "macos")]
fn macos_assets_pingfang() -> Option<&'static PathBuf> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            for asset_dir in [
                "/System/Library/AssetsV2/com_apple_MobileAsset_Font8",
                "/System/Library/AssetsV2/com_apple_MobileAsset_Font7",
            ] {
                let Ok(entries) = std::fs::read_dir(asset_dir) else { continue };
                for entry in entries.flatten().take(64) {
                    let candidate = entry.path().join("AssetData").join("PingFang.ttc");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
            None
        })
        .as_ref()
}

#[cfg(target_os = "macos")]
fn candidate_paths(script: CjkScript, serif: bool, bold: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let push_pingfang = |list: &mut Vec<PathBuf>| {
        list.push(PathBuf::from("/System/Library/Fonts/PingFang.ttc"));
        list.push(PathBuf::from("/System/Library/Fonts/Supplemental/PingFang.ttc"));
        if let Some(asset) = macos_assets_pingfang() {
            list.push(asset.clone());
        }
    };
    match script {
        CjkScript::Sc | CjkScript::Tc => {
            if serif {
                out.push(PathBuf::from("/System/Library/Fonts/Supplemental/Songti.ttc"));
            }
            push_pingfang(&mut out);
            out.push(PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"));
            out.push(PathBuf::from("/System/Library/Fonts/STHeiti Medium.ttc"));
            out.push(PathBuf::from("/System/Library/Fonts/STHeiti Light.ttc"));
            if !serif {
                out.push(PathBuf::from("/System/Library/Fonts/Supplemental/Songti.ttc"));
            }
            out.push(PathBuf::from("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"));
            out.push(PathBuf::from("/System/Library/Fonts/AppleSDGothicNeo.ttc"));
        }
        CjkScript::Jp => {
            if bold {
                out.push(PathBuf::from("/System/Library/Fonts/ヒラギノ角ゴシック W6.ttc"));
                out.push(PathBuf::from("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc"));
            } else {
                out.push(PathBuf::from("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc"));
                out.push(PathBuf::from("/System/Library/Fonts/ヒラギノ角ゴシック W6.ttc"));
            }
            out.push(PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"));
            push_pingfang(&mut out);
            out.push(PathBuf::from("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"));
        }
        CjkScript::Kr => {
            out.push(PathBuf::from("/System/Library/Fonts/AppleSDGothicNeo.ttc"));
            push_pingfang(&mut out);
            out.push(PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"));
            out.push(PathBuf::from("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"));
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn linux_scanned_cjk_paths() -> &'static [PathBuf] {
    static SCANNED: OnceLock<Vec<PathBuf>> = OnceLock::new();
    SCANNED.get_or_init(|| {
        let mut roots = Vec::new();
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            roots.push(PathBuf::from(xdg).join("fonts"));
        } else if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join(".local").join("share").join("fonts"));
        }
        roots.push(PathBuf::from("/usr/local/share/fonts"));
        roots.push(PathBuf::from("/usr/share/fonts"));
        let mut found = Vec::new();
        let mut visited = 0usize;
        for root in roots {
            scan_cjk_dir(&root, 0, &mut visited, &mut found);
            if visited >= 2048 || found.len() >= 16 {
                break;
            }
        }
        found
    })
}

#[cfg(target_os = "linux")]
fn scan_cjk_dir(dir: &Path, depth: usize, visited: &mut usize, out: &mut Vec<PathBuf>) {
    if depth > 4 || *visited >= 2048 || out.len() >= 16 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        *visited += 1;
        if *visited >= 2048 || out.len() >= 16 {
            return;
        }
        let path = entry.path();
        if path.is_dir() {
            scan_cjk_dir(&path, depth + 1, visited, out);
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let lower = name.to_ascii_lowercase();
        let is_font = lower.ends_with(".ttc") || lower.ends_with(".otf") || lower.ends_with(".ttf");
        if !is_font {
            continue;
        }
        let looks_cjk = [
            "cjk", "notosanssc", "notoserifsc", "notosanstc", "notosansjp", "notosanskr",
            "sourcehan", "wqy", "wenquanyi", "uming", "ukai", "droidsansfallback",
            "sarasa", "pingfang", "yahei", "simsun", "simhei", "nanum", "ipag", "ipam",
        ]
        .iter()
        .any(|&needle| lower.contains(needle));
        if looks_cjk && !out.contains(&path) {
            out.push(path);
        }
    }
}

#[cfg(target_os = "linux")]
fn candidate_paths(script: CjkScript, serif: bool, bold: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_all = |paths: &[&str]| out.extend(paths.iter().map(PathBuf::from));
    if serif {
        if bold {
            push_all(&[
                "/usr/share/fonts/opentype/noto/NotoSerifCJK-Bold.ttc",
                "/usr/share/fonts/noto-cjk/NotoSerifCJK-Bold.ttc",
                "/usr/share/fonts/google-noto-cjk/NotoSerifCJK-Bold.ttc",
                "/usr/share/fonts/google-noto-serif-cjk-fonts/NotoSerifCJK-Bold.ttc",
            ]);
        }
        push_all(&[
            "/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSerifCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSerifCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-serif-cjk-fonts/NotoSerifCJK-Regular.ttc",
            "/usr/share/fonts/truetype/arphic/uming.ttc",
            "/usr/share/fonts/opentype/arphic/uming.ttc",
            "/usr/share/fonts/cjkuni-uming/uming.ttc",
        ]);
    }
    if bold {
        push_all(&[
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Bold.ttc",
        ]);
    }
    push_all(&[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
    ]);
    let script_specific: &[&str] = match script {
        CjkScript::Sc => &[
            "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
            "/usr/share/fonts/noto-cjk/NotoSansCJKsc-Regular.otf",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJKsc-Regular.otf",
            "/usr/share/fonts/adobe-source-han-sans/SourceHanSansCN-Regular.otf",
            "/usr/share/fonts/opentype/source-han-sans/SourceHanSansCN-Regular.otf",
        ],
        CjkScript::Tc => &[
            "/usr/share/fonts/opentype/noto/NotoSansCJKtc-Regular.otf",
            "/usr/share/fonts/noto-cjk/NotoSansCJKtc-Regular.otf",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJKtc-Regular.otf",
        ],
        CjkScript::Jp => &[
            "/usr/share/fonts/opentype/noto/NotoSansCJKjp-Regular.otf",
            "/usr/share/fonts/noto-cjk/NotoSansCJKjp-Regular.otf",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJKjp-Regular.otf",
        ],
        CjkScript::Kr => &[
            "/usr/share/fonts/opentype/noto/NotoSansCJKkr-Regular.otf",
            "/usr/share/fonts/noto-cjk/NotoSansCJKkr-Regular.otf",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJKkr-Regular.otf",
        ],
    };
    push_all(script_specific);
    push_all(&[
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        "/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc",
        "/usr/share/fonts/wqy-zenhei/wqy-zenhei.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc",
        "/usr/share/fonts/truetype/arphic/uming.ttc",
        "/usr/share/fonts/opentype/arphic/uming.ttc",
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    ]);
    if !out.iter().any(|p| p.is_file()) {
        out.extend(linux_scanned_cjk_paths().iter().cloned());
    }
    out
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn candidate_paths(_script: CjkScript, _serif: bool, _bold: bool) -> Vec<PathBuf> {
    Vec::new()
}