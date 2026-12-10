//! A spreadsheet cell's text in its own family, weight and slant, as Desktop's canvas draws it
//! (`canvas2d.ts` `fontString`: `[italic] [bold] <size>px "<family>", sans-serif`): the family's
//! bundled face or its metric-compatible substitute (Carlito for Calibri, Noto Sans SC for
//! Microsoft YaHei, Noto Serif SC for SimSun), followed by script fallbacks (CJK and international
//! packs) and a system CJK fallback when the optional CJK pack is not yet installed. A face that
//! lacks the weight or slant asked for is emboldened or sheared, as `xlsx-raster` does.
//! After BetterOffice's native viewer (`xlsx_scene.rs`, Apache-2.0).

use std::collections::HashMap;
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use betteroffice_fonts::{FontFaceHandle, LastResortOffice};
use rustybuzz::{Face, GlyphBuffer, UnicodeBuffer};
use vello::kurbo::{Affine, Rect};
use vello::peniko::{Blob, Color, Fill, FontData};
use vello::{Glyph, Scene};
use xlsx_render::Align;

use super::scene::{finite, positive_f32};
use crate::fonts::FontPacks;
use crate::shared::strict_color;

const BOLD_OFFSET_PX: f32 = 0.35;
const ITALIC_SHEAR: f64 = 0.21;
pub const PX_PER_PT: f32 = 96.0 / 72.0;

/// Per-generation capacity of shaped-line and line-wrap caches (at most 2x live across `curr`/`prev`).
const SHAPED_CACHE_CAP: usize = 2048;
const WRAP_CACHE_CAP: usize = 1024;
const FALLBACK_GLYPH_CAP: usize = 16_384;
/// Skip caching unusually long cell strings so a single huge note never inflates workbook RAM.
const MAX_CACHED_TEXT_BYTES: usize = 1024;

/// A loaded face a cell can draw with: its shared `FontData` bytes, precomputed vertical metrics
/// (avoiding repeated header parsing), and whether the face is bold and italic itself.
pub struct CellFace {
    pub font: FontData,
    bold: bool,
    italic: bool,
    units_per_em: f32,
    ascender: f32,
    descent: f32,
    underline_pos: f32,
    underline_thickness: f32,
    strike_pos: f32,
    strike_thickness: f32,
}

impl CellFace {
    fn from_blob(blob: Blob<u8>, index: u32, bold: bool, italic: bool) -> Option<Arc<Self>> {
        let (em, ascender, descent, underline, strike) = {
            let parsed = Face::from_slice(blob.data(), index)?;
            let em = parsed.units_per_em() as f32;
            if !em.is_finite() || em <= 0.0 {
                return None;
            }
            (
                em,
                parsed.ascender() as f32,
                -(parsed.descender() as f32),
                parsed.underline_metrics(),
                parsed.strikeout_metrics(),
            )
        };
        Some(Arc::new(Self {
            font: FontData::new(blob, index),
            bold,
            italic,
            units_per_em: em,
            ascender,
            descent,
            underline_pos: underline.map(|m| m.position as f32).unwrap_or(-0.1 * em),
            underline_thickness: underline.map(|m| m.thickness as f32).unwrap_or(0.05 * em),
            strike_pos: strike.map(|m| m.position as f32).unwrap_or(0.26 * em),
            strike_thickness: strike.map(|m| m.thickness as f32).unwrap_or(0.05 * em),
        }))
    }

    fn face(&self) -> Option<Face<'_>> {
        Face::from_slice(self.font.data.data(), self.font.index)
    }
}

/// An immutable resolved fallback chain paired with a unique per-workbook `id` for cache keys.
#[derive(Clone)]
pub struct FontChain {
    pub id: u32,
    pub faces: Arc<[Arc<CellFace>]>,
    bold: bool,
    italic: bool,
}

impl FontChain {
    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }
}

/// One shaped glyph run inside a cached `ShapedLine`.
struct ShapedRun {
    face: Arc<CellFace>,
    offset_x: f32,
    glyphs: Arc<[Glyph]>,
    bold: bool,
    italic: bool,
}

/// Position- and color-independent shaped output for one single-line text slice.
struct ShapedLine {
    runs: Arc<[ShapedRun]>,
    width: f32,
    any_bold: bool,
    any_italic: bool,
    max_ascent: f32,
    max_descent: f32,
}

/// Bounded two-generation cache: rotates `curr` into `prev` on overflow and promotes `prev` hits,
/// keeping scrolling hot sets resident without cliff-eviction thrashing.
struct TwoGenCache<K, V> {
    curr: HashMap<K, V>,
    prev: HashMap<K, V>,
    cap: usize,
}

impl<K: Eq + Hash, V: Clone> TwoGenCache<K, V> {
    fn new(cap: usize) -> Self {
        Self { curr: HashMap::new(), prev: HashMap::new(), cap }
    }

    fn get(&mut self, key: &K) -> Option<V> {
        if let Some(val) = self.curr.get(key) {
            return Some(val.clone());
        }
        let (k, val) = self.prev.remove_entry(key)?;
        self.insert(k, val.clone());
        Some(val)
    }

    fn insert(&mut self, key: K, val: V) {
        if self.curr.len() >= self.cap {
            self.prev = std::mem::take(&mut self.curr);
        }
        self.curr.insert(key, val);
    }
}

type ShapedKey = (u32, u32, Box<str>);
type WrapKey = (u32, u32, u32, Box<str>);

struct ChainEntry {
    bold: bool,
    italic: bool,
    scripts: Vec<String>,
    chain: FontChain,
}

struct FontCache {
    faces: HashMap<(String, bool, bool), Arc<CellFace>>,
    chains: HashMap<String, Vec<ChainEntry>>,
    next_chain_id: u32,
    extra_cjk: Vec<Arc<CellFace>>,
    extra_cjk_cursor: usize,
    fallback_glyphs: HashMap<char, Option<Arc<CellFace>>>,
    shaped: TwoGenCache<ShapedKey, Arc<ShapedLine>>,
    wraps: TwoGenCache<WrapKey, Arc<[(usize, usize)]>>,
}

impl Default for FontCache {
    fn default() -> Self {
        Self {
            faces: HashMap::new(),
            chains: HashMap::new(),
            next_chain_id: 1,
            extra_cjk: Vec::new(),
            extra_cjk_cursor: 0,
            fallback_glyphs: HashMap::new(),
            shaped: TwoGenCache::new(SHAPED_CACHE_CAP),
            wraps: TwoGenCache::new(WRAP_CACHE_CAP),
        }
    }
}

/// Per-workbook font resolver and face/shaping cache backed by the document's `FontPacks`.
pub struct SheetFonts {
    packs: FontPacks,
    cache: Mutex<FontCache>,
}

impl SheetFonts {
    pub fn new(packs: FontPacks) -> Self {
        Self { packs, cache: Mutex::new(FontCache::default()) }
    }

    /// Resolves the ordered fallback chain for a cell requesting `family` in `bold`/`italic`
    /// containing `text`: primary family (or metric-compatible substitute), script fallbacks
    /// (CJK / Arabic / Hebrew / Indic / etc.), glyph fallback, and last resort.
    pub fn chain(&self, family: Option<&str>, bold: bool, italic: bool, text: &str) -> FontChain {
        let requested = family.map(primary_family).filter(|f| !f.is_empty()).unwrap_or("Calibri");
        let scripts = if text.is_ascii() {
            Vec::new()
        } else {
            ooxml_text::paragraph_scripts_with_han_fallback([text], true)
        };
        let mut stack = [0u8; 64];
        let owned;
        let family_key: &str = if requested.is_ascii() && requested.len() <= stack.len() {
            for (dst, &src) in stack.iter_mut().zip(requested.as_bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            // All bytes are ASCII, so UTF-8 validation always succeeds.
            std::str::from_utf8(&stack[..requested.len()]).unwrap_or_default()
        } else {
            owned = requested.to_lowercase();
            owned.as_str()
        };
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entries) = cache.chains.get(family_key)
            && let Some(entry) = entries
                .iter()
                .find(|e| e.bold == bold && e.italic == italic && e.scripts == scripts)
        {
            return entry.chain.clone();
        }
        let mut faces = self.resolve_chain(&mut cache, requested, bold, italic, &scripts);
        if faces.is_empty() && !requested.eq_ignore_ascii_case("Calibri") {
            faces = self.resolve_chain(&mut cache, "Calibri", bold, italic, &scripts);
        }
        // When the optional CJK pack is not installed yet, append the primary OS CJK face directly
        // to CJK chains so Chinese/Japanese/Korean cells bypass per-character mutex fallback.
        if !self.packs.has_cjk()
            && scripts.iter().any(|s| s.starts_with("cjk"))
            && let Some(sys_cjk) = primary_system_cjk(&mut cache)
            && !faces.iter().any(|existing| Arc::ptr_eq(existing, &sys_cjk))
        {
            faces.push(sys_cjk);
        }
        let id = cache.next_chain_id;
        cache.next_chain_id = cache.next_chain_id.wrapping_add(1);
        let chain = FontChain { id, faces: Arc::from(faces), bold, italic };
        cache
            .chains
            .entry(family_key.to_owned())
            .or_default()
            .push(ChainEntry { bold, italic, scripts, chain: chain.clone() });
        chain
    }

    fn load_pack_face(&self, cache: &mut FontCache, handle: &FontFaceHandle) -> Option<Arc<CellFace>> {
        let face_key = (handle.family.clone(), handle.bold, handle.italic);
        if let Some(face) = cache.faces.get(&face_key) {
            return Some(Arc::clone(face));
        }
        let blob = self.packs.load_blob(handle)?;
        CellFace::from_blob(blob, 0, handle.bold, handle.italic).inspect(|face| {
            cache.faces.insert(face_key, Arc::clone(face));
        })
    }

    fn resolve_chain(
        &self,
        cache: &mut FontCache,
        requested: &str,
        bold: bool,
        italic: bool,
        scripts: &[String],
    ) -> Vec<Arc<CellFace>> {
        let mut chain = Vec::new();
        for handle in self.packs.resolve(requested, bold, italic, scripts, LastResortOffice::Word) {
            if let Some(face) = self.load_pack_face(cache, &handle)
                && !chain.iter().any(|existing| Arc::ptr_eq(existing, &face))
            {
                chain.push(face);
            }
        }
        chain
    }

    /// Returns cached or freshly shaped glyph runs for `text` at `font_size_pt`.
    fn shape_line(&self, chain: &FontChain, text: &str, font_size_pt: f32) -> Arc<ShapedLine> {
        let key = (text.len() <= MAX_CACHED_TEXT_BYTES)
            .then(|| (chain.id, font_size_pt.to_bits(), Box::<str>::from(text)));
        if let Some(ref k) = key {
            let hit = self.cache.lock().unwrap_or_else(|e| e.into_inner()).shaped.get(k);
            if let Some(hit) = hit {
                return hit;
            }
        }
        let parsed: Vec<Option<Face<'_>>> = chain.faces.iter().map(|f| f.face()).collect();
        let built = Arc::new(build_shaped_line(chain, &parsed, self, text, font_size_pt));
        if let Some(k) = key {
            self.cache.lock().unwrap_or_else(|e| e.into_inner()).shaped.insert(k, Arc::clone(&built));
        }
        built
    }

    /// Wraps `text` to `wrap_width` CSS px, reusing cached byte ranges across scroll frames and
    /// parsing chain faces only once across all line-break measurement probes on a cache miss.
    pub fn wrap_lines(&self, chain: &FontChain, text: &str, font_size_pt: f32, wrap_width: f32) -> Arc<[(usize, usize)]> {
        let key = (text.len() <= MAX_CACHED_TEXT_BYTES)
            .then(|| (chain.id, font_size_pt.to_bits(), wrap_width.to_bits(), Box::<str>::from(text)));
        if let Some(ref k) = key {
            let hit = self.cache.lock().unwrap_or_else(|e| e.into_inner()).wraps.get(k);
            if let Some(hit) = hit {
                return hit;
            }
        }
        let font_size_px = font_size_pt * PX_PER_PT;
        let parsed: Vec<Option<Face<'_>>> = chain.faces.iter().map(|f| f.face()).collect();
        let base = text.as_ptr() as usize;
        let ranges: Arc<[(usize, usize)]> = xlsx_render::wrap::wrap_lines(text, wrap_width, |line| {
            measure_slice(chain, &parsed, self, line, font_size_px)
        })
        .into_iter()
        .map(|line| {
            let start = (line.as_ptr() as usize).saturating_sub(base).min(text.len());
            let end = start.saturating_add(line.len()).min(text.len());
            (start, end)
        })
        .collect();
        if let Some(k) = key {
            self.cache.lock().unwrap_or_else(|e| e.into_inner()).wraps.insert(k, Arc::clone(&ranges));
        }
        ranges
    }

    /// Lazily searches remaining CJK pack faces (when installed) or OS system CJK fonts (when
    /// the optional CJK pack has not been downloaded yet or the host is offline) for a face that
    /// carries `ch`, caching both hits and misses per character.
    fn fallback_face_for(&self, ch: char) -> Option<Arc<CellFace>> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.fallback_glyphs.get(&ch) {
            return cached.clone();
        }
        let mut found = cache
            .extra_cjk
            .iter()
            .find(|face| face.face().is_some_and(|parsed| has_glyph(&parsed, ch)))
            .cloned();
        if found.is_none() {
            if self.packs.has_cjk() {
                const SCRIPTS: &[&str] = &["cjk-sc", "cjk-tc", "cjk-jp", "cjk-kr"];
                while cache.extra_cjk_cursor < SCRIPTS.len() {
                    let script = SCRIPTS[cache.extra_cjk_cursor];
                    cache.extra_cjk_cursor += 1;
                    let Some(handle) = self.packs.script_face(script, false) else { continue };
                    if let Some(face) = self.load_pack_face(&mut cache, &handle) {
                        if !cache.extra_cjk.iter().any(|existing| Arc::ptr_eq(existing, &face)) {
                            cache.extra_cjk.push(Arc::clone(&face));
                        }
                        if face.face().is_some_and(|parsed| has_glyph(&parsed, ch)) {
                            found = Some(face);
                            break;
                        }
                    }
                }
            } else {
                while let Some(face) = load_next_system_cjk(&mut cache) {
                    if face.face().is_some_and(|parsed| has_glyph(&parsed, ch)) {
                        found = Some(face);
                        break;
                    }
                }
            }
        }
        if cache.fallback_glyphs.len() >= FALLBACK_GLYPH_CAP {
            cache.fallback_glyphs.clear();
        }
        cache.fallback_glyphs.insert(ch, found.clone());
        found
    }
}

fn load_next_system_cjk(cache: &mut FontCache) -> Option<Arc<CellFace>> {
    let paths = system_cjk_font_paths();
    while cache.extra_cjk_cursor < paths.len() {
        let path = &paths[cache.extra_cjk_cursor];
        cache.extra_cjk_cursor += 1;
        let Some(blob) = crate::fonts::load_system_blob(path) else { continue };
        if let Some(face) = CellFace::from_blob(blob, 0, false, false) {
            cache.extra_cjk.push(Arc::clone(&face));
            return Some(face);
        }
    }
    None
}

/// Loads (at most once) the first readable OS CJK font so CJK chains include it directly.
fn primary_system_cjk(cache: &mut FontCache) -> Option<Arc<CellFace>> {
    cache.extra_cjk.first().cloned().or_else(|| load_next_system_cjk(cache))
}

/// The first family of a CSS-style font list such as a chart's `"Calibri", sans-serif`.
fn primary_family(family: &str) -> &str {
    let head = family.split(',').next().unwrap_or(family).trim();
    let head = head
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .or_else(|| head.strip_prefix('\'').and_then(|inner| inner.strip_suffix('\'')))
        .unwrap_or(head)
        .trim();
    if head.is_empty() { family.trim() } else { head }
}

fn has_glyph(face: &Face<'_>, ch: char) -> bool {
    face.glyph_index(ch).is_some_and(|glyph| glyph.0 != 0)
}

fn is_invisible_neutral(ch: char) -> bool {
    ch.is_control() || matches!(ch as u32, 0x200b..=0x200f | 0xfe00..=0xfe0f)
}

#[derive(Clone)]
enum ChosenFace {
    Chain(usize),
    Extra(Arc<CellFace>),
}

impl ChosenFace {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Chain(a), Self::Chain(b)) => a == b,
            (Self::Extra(a), Self::Extra(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    fn covers(&self, parsed: &[Option<Face<'_>>], ch: char) -> bool {
        match self {
            Self::Chain(idx) => parsed.get(*idx).and_then(Option::as_ref).is_some_and(|f| has_glyph(f, ch)),
            Self::Extra(face) => face.face().is_some_and(|f| has_glyph(&f, ch)),
        }
    }

    fn shape_slice<'a>(&'a self, faces: &'a [Arc<CellFace>], parsed: &[Option<Face<'_>>], slice: &str) -> Option<(&'a Arc<CellFace>, GlyphBuffer)> {
        match self {
            Self::Chain(idx) => Some((&faces[*idx], shape(parsed[*idx].as_ref()?, slice))),
            Self::Extra(extra) => Some((extra, shape(&extra.face()?, slice))),
        }
    }
}

/// Splits `text` into contiguous slices assigned to the first face in `chain` or cached fallback.
fn segment_text<'a>(faces: &[Arc<CellFace>], parsed: &[Option<Face<'_>>], fonts: &SheetFonts, text: &'a str) -> Vec<(ChosenFace, &'a str)> {
    if faces.is_empty() || text.is_empty() {
        return Vec::new();
    }
    if faces.len() == 1 && text.is_ascii() {
        return vec![(ChosenFace::Chain(0), text)];
    }
    let first_covering = |ch: char| {
        parsed
            .iter()
            .position(|face| face.as_ref().is_some_and(|f| has_glyph(f, ch)))
            .map(ChosenFace::Chain)
    };
    let mut segments: Vec<(ChosenFace, usize, usize)> = Vec::new();
    for (offset, ch) in text.char_indices() {
        let end = offset + ch.len_utf8();
        let chosen = if is_invisible_neutral(ch) || ch.is_whitespace() {
            if let Some((prev, _, _)) = segments.last()
                && (is_invisible_neutral(ch) || prev.covers(parsed, ch))
            {
                prev.clone()
            } else {
                first_covering(ch).unwrap_or(ChosenFace::Chain(0))
            }
        } else {
            first_covering(ch)
                .or_else(|| fonts.fallback_face_for(ch).map(ChosenFace::Extra))
                .unwrap_or(ChosenFace::Chain(0))
        };
        match segments.last_mut() {
            Some(last) if last.0.same(&chosen) => last.2 = end,
            _ => segments.push((chosen, offset, end)),
        }
    }
    segments.into_iter().map(|(face, start, end)| (face, &text[start..end])).collect()
}

fn build_shaped_line(chain: &FontChain, parsed: &[Option<Face<'_>>], fonts: &SheetFonts, text: &str, font_size_pt: f32) -> ShapedLine {
    let font_size_px = font_size_pt * PX_PER_PT;
    let mut runs = Vec::new();
    let mut cursor = 0.0_f32;
    let mut any_bold = false;
    let mut any_italic = false;
    let mut max_ascent = 0.0_f32;
    let mut max_descent = 0.0_f32;
    for (chosen, slice) in segment_text(&chain.faces, parsed, fonts, text) {
        let Some((face_ref, shaped)) = chosen.shape_slice(&chain.faces, parsed, slice) else {
            continue;
        };
        let face = Arc::clone(face_ref);
        let seg_scale = font_size_px / face.units_per_em;
        let (glyphs, advance) = collect_glyphs(&shaped, seg_scale);
        let seg_bold = chain.bold && !face.bold;
        let seg_italic = chain.italic && !face.italic;
        any_bold |= seg_bold;
        any_italic |= chain.italic || face.italic;
        max_ascent = max_ascent.max(face.ascender * seg_scale);
        max_descent = max_descent.max(face.descent * seg_scale);
        runs.push(ShapedRun { face, offset_x: cursor, glyphs, bold: seg_bold, italic: seg_italic });
        cursor += advance;
    }
    ShapedLine {
        runs: Arc::from(runs),
        width: cursor,
        any_bold,
        any_italic,
        max_ascent,
        max_descent,
    }
}

fn collect_glyphs(shaped: &GlyphBuffer, seg_scale: f32) -> (Arc<[Glyph]>, f32) {
    let mut glyph_pen = 0.0_f32;
    let glyphs: Arc<[Glyph]> = shaped
        .glyph_infos()
        .iter()
        .zip(shaped.glyph_positions())
        .map(|(info, position)| {
            let glyph = Glyph {
                id: info.glyph_id,
                x: glyph_pen + position.x_offset as f32 * seg_scale,
                y: -(position.y_offset as f32) * seg_scale,
            };
            glyph_pen += position.x_advance as f32 * seg_scale;
            glyph
        })
        .collect();
    (glyphs, glyph_pen)
}

fn measure_slice(chain: &FontChain, parsed: &[Option<Face<'_>>], fonts: &SheetFonts, text: &str, font_size_px: f32) -> f32 {
    segment_text(&chain.faces, parsed, fonts, text)
        .into_iter()
        .filter_map(|(chosen, slice)| {
            let (face, shaped) = chosen.shape_slice(&chain.faces, parsed, slice)?;
            let advance: i32 = shaped.glyph_positions().iter().map(|p| p.x_advance).sum();
            Some(advance as f32 * font_size_px / face.units_per_em)
        })
        .sum()
}

pub struct PreparedText {
    primary: Arc<CellFace>,
    shaped: Arc<ShapedLine>,
    baseline: f32,
    pen: f32,
    font_size_px: f32,
    scale: f32,
    color: Color,
    highlight: Option<Color>,
    underline: bool,
    strike: bool,
    dashed_underline: bool,
}

impl PreparedText {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        chain: &FontChain,
        fonts: &SheetFonts,
        x: f32,
        y: f32,
        text: &str,
        font_size_pt: f32,
        color: &str,
        align: Align,
        underline: bool,
        strike: bool,
        highlight: Option<&str>,
        dashed_underline: bool,
    ) -> Result<Self, String> {
        let primary = chain.faces.first().cloned().ok_or_else(|| "no face draws the cell's family".to_owned())?;
        let x = finite(x, "text x")?;
        let baseline = finite(y, "text y")?;
        let font_size_pt = positive_f32(font_size_pt, "text font size")?;
        let font_size_px = font_size_pt * PX_PER_PT;
        let scale = font_size_px / primary.units_per_em;
        let shaped = fonts.shape_line(chain, text, font_size_pt);
        let pen = match align {
            Align::Left => x,
            Align::Center => x - shaped.width / 2.0,
            Align::Right => x - shaped.width,
        };
        Ok(Self {
            primary,
            shaped,
            baseline,
            pen,
            font_size_px,
            scale,
            color: strict_color(color)?,
            highlight: highlight.map(strict_color).transpose()?,
            underline,
            strike,
            dashed_underline,
        })
    }

    /// Returns true when the run (including highlight, synthetic bold/italic, and a conservative
    /// overhang pad) lies strictly inside `clip`, so Vello can skip pushing a clip layer.
    pub fn fits_inside(&self, clip: Rect) -> bool {
        let base_pad = (self.font_size_px * 0.15).max(2.0);
        let ul_descent = if self.underline || self.dashed_underline {
            (-self.primary.underline_pos * self.scale
                + (self.primary.underline_thickness * self.scale).max(0.5) * 0.5)
                .max(0.0)
        } else {
            0.0
        };
        let ascent = self.shaped.max_ascent.max(self.primary.ascender * self.scale);
        let descent = self.shaped.max_descent.max(self.primary.descent * self.scale).max(ul_descent);
        let pad_x = base_pad
            + if self.highlight.is_some() { 2.0 } else { 0.0 }
            + if self.shaped.any_bold { BOLD_OFFSET_PX } else { 0.0 }
            + if self.shaped.any_italic { ascent.max(descent) * ITALIC_SHEAR as f32 } else { 0.0 };
        let pad_y = base_pad + if self.highlight.is_some() { 1.0 } else { 0.0 };
        f64::from(self.pen - pad_x) >= clip.x0
            && f64::from(self.pen + self.shaped.width + pad_x) <= clip.x1
            && f64::from(self.baseline - ascent - pad_y) >= clip.y0
            && f64::from(self.baseline + descent + pad_y) <= clip.y1
    }

    pub fn paint(&self, scene: &mut Scene) {
        if let Some(color) = self.highlight {
            let (ascent, descent) = (self.primary.ascender * self.scale, self.primary.descent * self.scale);
            fill_rect(scene, color, self.pen - 2.0, self.baseline - ascent - 1.0, self.pen + self.shaped.width + 2.0, self.baseline + descent + 1.0);
        }
        for run in self.shaped.runs.iter() {
            let glyph_transform = run.italic.then_some(Affine::skew(ITALIC_SHEAR, 0.0));
            let offsets: &[f32] = if run.bold { &[0.0, BOLD_OFFSET_PX] } else { &[0.0] };
            for &dx in offsets {
                scene
                    .draw_glyphs(&run.face.font)
                    .font_size(self.font_size_px)
                    .brush(self.color)
                    .glyph_transform(glyph_transform)
                    .transform(Affine::translate((
                        f64::from(self.pen + run.offset_x + dx),
                        f64::from(self.baseline),
                    )))
                    .draw(Fill::NonZero, run.glyphs.iter().copied());
            }
        }
        if self.shaped.width <= 0.0 {
            return;
        }
        let end = self.pen + self.shaped.width;
        for (on, center_up, thickness) in [
            (self.underline, self.primary.underline_pos, self.primary.underline_thickness),
            (self.strike, self.primary.strike_pos, self.primary.strike_thickness),
        ] {
            if on {
                let height = (thickness * self.scale).max(0.5);
                let center = self.baseline - center_up * self.scale;
                fill_rect(scene, self.color, self.pen, center - height / 2.0, end, center + height / 2.0);
            }
        }
        if self.dashed_underline {
            let height = (self.primary.underline_thickness * self.scale).max(0.5);
            let y = self.baseline - self.primary.underline_pos * self.scale - height / 2.0;
            let dash = 3.0_f32.max(height * 2.0);
            let gap = 2.0_f32.max(height);
            let mut x = self.pen;
            while x < end {
                fill_rect(scene, self.color, x, y, x + dash.min(end - x), y + height);
                x += dash + gap;
            }
        }
    }
}

fn fill_rect(scene: &mut Scene, color: Color, x0: f32, y0: f32, x1: f32, y1: f32) {
    let rect = Rect::new(f64::from(x0), f64::from(y0), f64::from(x1), f64::from(y1));
    scene.fill(Fill::NonZero, Affine::IDENTITY, color, None, &rect);
}

pub fn measure_text(chain: &FontChain, fonts: &SheetFonts, text: &str, font_size_pt: f32) -> f32 {
    fonts.shape_line(chain, text, font_size_pt).width
}

fn shape(face: &Face<'_>, text: &str) -> GlyphBuffer {
    let mut buffer = UnicodeBuffer::new();
    buffer.push_str(text);
    rustybuzz::shape(face, &[], buffer)
}

/// Candidate OS CJK font files used as an immediate fallback only when BetterOffice's optional
/// CJK font pack is not yet installed (downloading or offline).
fn system_cjk_font_paths() -> &'static [PathBuf] {
    static PATHS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    PATHS.get_or_init(|| {
        #[cfg(target_os = "windows")]
        {
            let Some(root) = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR")) else {
                return Vec::new();
            };
            let fonts = PathBuf::from(root).join("Fonts");
            ["msyh.ttc", "Deng.ttf", "simsun.ttc", "simhei.ttf", "msjh.ttc", "YuGothR.ttc", "malgun.ttf"]
                .into_iter()
                .map(|name| fonts.join(name))
                .collect()
        }
        #[cfg(target_os = "macos")]
        {
            [
                "/System/Library/Fonts/PingFang.ttc", "/System/Library/Fonts/Supplemental/PingFang.ttc",
                "/System/Library/Fonts/Hiragino Sans GB.ttc", "/System/Library/Fonts/STHeiti Medium.ttc",
                "/System/Library/Fonts/STHeiti Light.ttc", "/System/Library/Fonts/Supplemental/Songti.ttc",
                "/System/Library/Fonts/AppleSDGothicNeo.ttc",
            ].into_iter().map(PathBuf::from).collect()
        }
        #[cfg(target_os = "linux")]
        {
            [
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
                "/usr/share/fonts/noto-cjk/NotoSansCJKsc-Regular.otf",
                "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
                "/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc",
                "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
                "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
            ].into_iter().map(PathBuf::from).collect()
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            Vec::new()
        }
    })
}
