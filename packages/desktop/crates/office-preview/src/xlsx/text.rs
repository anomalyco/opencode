//! A spreadsheet cell's text in its own family, weight and slant, as Desktop's canvas draws it
//! (`canvas2d.ts` `fontString`: `[italic] [bold] <size>px "<family>", sans-serif`): the family's
//! bundled face or its metric-compatible substitute (Carlito for Calibri, Noto Sans SC for
//! Microsoft YaHei, Noto Serif SC for SimSun), followed by script fallbacks (CJK and international
//! packs) and a system CJK fallback when the optional CJK pack is not yet installed. A face that
//! lacks the weight or slant asked for is emboldened or sheared, as `xlsx-raster` does.
//! After BetterOffice's native viewer (`xlsx_scene.rs`, Apache-2.0).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use betteroffice_fonts::LastResortOffice;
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

/// A loaded face a cell can draw with: its shared `FontData` bytes and whether the face is bold
/// and italic itself.
pub struct CellFace {
    pub font: FontData,
    bold: bool,
    italic: bool,
}

impl CellFace {
    fn from_bytes(bytes: Vec<u8>, index: u32, bold: bool, italic: bool) -> Option<Arc<Self>> {
        // Validate the face once at load time so shaping can re-parse the header cheaply.
        Face::from_slice(&bytes, index)?;
        Some(Arc::new(Self {
            font: FontData::new(Blob::from(bytes), index),
            bold,
            italic,
        }))
    }

    fn face(&self) -> Option<Face<'_>> {
        Face::from_slice(self.font.data.data(), self.font.index)
    }
}

#[derive(Default)]
struct FontCache {
    /// Decoded bundled faces keyed by `(family, bold, italic)`.
    faces: HashMap<(String, bool, bool), Arc<CellFace>>,
    /// Resolved fallback chains keyed by `(requested_lower, bold, italic, scripts)`.
    chains: HashMap<(String, bool, bool, Vec<String>), Vec<Arc<CellFace>>>,
    /// Secondary CJK faces from the CJK pack (when installed) or OS system CJK fonts (while the
    /// CJK pack is downloading or offline), loaded incrementally only when a character misses `chain`.
    extra_cjk: Vec<Arc<CellFace>>,
    /// Candidate index already probed into `extra_cjk`.
    extra_cjk_cursor: usize,
}

/// Per-workbook font resolver and face cache backed by the document's `FontPacks`.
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
    pub fn chain(&self, family: Option<&str>, bold: bool, italic: bool, text: &str) -> Vec<Arc<CellFace>> {
        let requested = family.map(primary_family).filter(|f| !f.is_empty()).unwrap_or("Calibri");
        let scripts = if text.is_ascii() {
            Vec::new()
        } else {
            ooxml_text::paragraph_scripts_with_han_fallback([text], true)
        };
        let key = (requested.to_lowercase(), bold, italic, scripts);
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(chain) = cache.chains.get(&key) {
            return chain.clone();
        }
        let mut chain = self.resolve_chain(&mut cache, requested, bold, italic, &key.3);
        if chain.is_empty() && !requested.eq_ignore_ascii_case("Calibri") {
            chain = self.resolve_chain(&mut cache, "Calibri", bold, italic, &key.3);
        }
        cache.chains.insert(key, chain.clone());
        chain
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
            let face_key = (handle.family.clone(), handle.bold, handle.italic);
            let loaded = if let Some(face) = cache.faces.get(&face_key) {
                Some(Arc::clone(face))
            } else if let Ok(bytes) = handle.load() {
                CellFace::from_bytes(bytes, 0, handle.bold, handle.italic).inspect(|face| {
                    cache.faces.insert(face_key, Arc::clone(face));
                })
            } else {
                None
            };
            if let Some(face) = loaded
                && !chain.iter().any(|existing: &Arc<CellFace>| Arc::ptr_eq(existing, &face))
            {
                chain.push(face);
            }
        }
        chain
    }

    /// Lazily searches remaining CJK pack faces (when installed) or OS system CJK fonts (when
    /// the optional CJK pack has not been downloaded yet or the host is offline) for a face that
    /// carries `ch`, loading at most as many candidate fonts as needed.
    fn fallback_face_for(&self, ch: char) -> Option<Arc<CellFace>> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = cache
            .extra_cjk
            .iter()
            .find(|face| face.face().is_some_and(|parsed| has_glyph(&parsed, ch)))
        {
            return Some(Arc::clone(found));
        }
        if self.packs.has_cjk() {
            const SCRIPTS: &[&str] = &["cjk-sc", "cjk-tc", "cjk-jp", "cjk-kr"];
            while cache.extra_cjk_cursor < SCRIPTS.len() {
                let script = SCRIPTS[cache.extra_cjk_cursor];
                cache.extra_cjk_cursor += 1;
                let Some(handle) = self.packs.script_face(script, false) else { continue };
                let face_key = (handle.family.clone(), handle.bold, handle.italic);
                let loaded = if let Some(face) = cache.faces.get(&face_key) {
                    Some(Arc::clone(face))
                } else if let Ok(bytes) = handle.load() {
                    CellFace::from_bytes(bytes, 0, handle.bold, handle.italic).inspect(|face| {
                        cache.faces.insert(face_key, Arc::clone(face));
                    })
                } else {
                    None
                };
                if let Some(face) = loaded {
                    if !cache.extra_cjk.iter().any(|existing| Arc::ptr_eq(existing, &face)) {
                        cache.extra_cjk.push(Arc::clone(&face));
                    }
                    if face.face().is_some_and(|parsed| has_glyph(&parsed, ch)) {
                        return Some(face);
                    }
                }
            }
        } else {
            let paths = system_cjk_font_paths();
            while cache.extra_cjk_cursor < paths.len() {
                let path = &paths[cache.extra_cjk_cursor];
                cache.extra_cjk_cursor += 1;
                let Ok(bytes) = std::fs::read(path) else { continue };
                if let Some(face) = CellFace::from_bytes(bytes, 0, false, false) {
                    cache.extra_cjk.push(Arc::clone(&face));
                    if face.face().is_some_and(|parsed| has_glyph(&parsed, ch)) {
                        return Some(face);
                    }
                }
            }
        }
        None
    }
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

fn is_neutral(ch: char) -> bool {
    ch.is_control() || ch.is_whitespace() || matches!(ch as u32, 0x200b..=0x200f | 0xfe00..=0xfe0f)
}

/// Splits `text` into contiguous slices assigned to the first face in `chain` (or lazy CJK
/// fallback) that covers each character.
fn segment_text<'a>(chain: &[Arc<CellFace>], fonts: &SheetFonts, text: &'a str) -> Vec<(Arc<CellFace>, &'a str)> {
    let Some(primary) = chain.first() else {
        return Vec::new();
    };
    if text.is_empty() {
        return Vec::new();
    }
    if chain.len() == 1 && text.is_ascii() {
        return vec![(Arc::clone(primary), text)];
    }
    let parsed: Vec<Option<Face<'_>>> = chain.iter().map(|face| face.face()).collect();
    let mut segments: Vec<(Arc<CellFace>, usize, usize)> = Vec::new();
    for (offset, ch) in text.char_indices() {
        let end = offset + ch.len_utf8();
        let chosen = if is_neutral(ch) {
            if let Some((prev, _, _)) = segments.last()
                && (ch.is_control()
                    || matches!(ch as u32, 0x200b..=0x200f | 0xfe00..=0xfe0f)
                    || prev.face().is_some_and(|face| has_glyph(&face, ch)))
            {
                Arc::clone(prev)
            } else {
                parsed
                    .iter()
                    .position(|face| face.as_ref().is_some_and(|face| has_glyph(face, ch)))
                    .map(|idx| Arc::clone(&chain[idx]))
                    .unwrap_or_else(|| Arc::clone(primary))
            }
        } else {
            parsed
                .iter()
                .position(|face| face.as_ref().is_some_and(|face| has_glyph(face, ch)))
                .map(|idx| Arc::clone(&chain[idx]))
                .or_else(|| fonts.fallback_face_for(ch))
                .unwrap_or_else(|| Arc::clone(primary))
        };
        match segments.last_mut() {
            Some(last) if Arc::ptr_eq(&last.0, &chosen) => last.2 = end,
            _ => segments.push((chosen, offset, end)),
        }
    }
    segments.into_iter().map(|(face, start, end)| (face, &text[start..end])).collect()
}

struct PreparedRun {
    face: Arc<CellFace>,
    offset_x: f32,
    glyphs: Vec<Glyph>,
    bold: bool,
    italic: bool,
}

pub struct PreparedText {
    primary: Arc<CellFace>,
    runs: Vec<PreparedRun>,
    baseline: f32,
    pen: f32,
    font_size_px: f32,
    scale: f32,
    run_width: f32,
    color: Color,
    highlight: Option<Color>,
    underline: bool,
    strike: bool,
    dashed_underline: bool,
}

impl PreparedText {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        chain: &[Arc<CellFace>],
        fonts: &SheetFonts,
        x: f32,
        y: f32,
        text: &str,
        font_size_pt: f32,
        color: &str,
        align: Align,
        bold: bool,
        italic: bool,
        underline: bool,
        strike: bool,
        highlight: Option<&str>,
        dashed_underline: bool,
    ) -> Result<Self, String> {
        let primary = chain.first().cloned().ok_or_else(|| "no face draws the cell's family".to_owned())?;
        let primary_face = primary.face().ok_or_else(|| "primary font face is unreadable".to_owned())?;
        let x = finite(x, "text x")?;
        let baseline = finite(y, "text y")?;
        let font_size_pt = positive_f32(font_size_pt, "text font size")?;
        let font_size_px = font_size_pt * PX_PER_PT;
        let scale = font_size_px / primary_face.units_per_em() as f32;

        let mut runs = Vec::new();
        let mut cursor = 0.0_f32;
        for (face, slice) in segment_text(chain, fonts, text) {
            let Some(parsed) = face.face() else { continue };
            let seg_scale = font_size_px / parsed.units_per_em() as f32;
            let shaped = shape(&parsed, slice);
            let mut glyph_pen = 0.0_f32;
            let glyphs: Vec<Glyph> = shaped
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
            let seg_bold = bold && !face.bold;
            let seg_italic = italic && !face.italic;
            runs.push(PreparedRun {
                face,
                offset_x: cursor,
                glyphs,
                bold: seg_bold,
                italic: seg_italic,
            });
            cursor += glyph_pen;
        }
        let run_width = cursor;
        let pen = match align {
            Align::Left => x,
            Align::Center => x - run_width / 2.0,
            Align::Right => x - run_width,
        };
        Ok(Self {
            primary,
            runs,
            baseline,
            pen,
            font_size_px,
            scale,
            run_width,
            color: strict_color(color)?,
            highlight: highlight.map(strict_color).transpose()?,
            underline,
            strike,
            dashed_underline,
        })
    }

    pub fn paint(&self, scene: &mut Scene) {
        self.paint_highlight(scene);
        for run in &self.runs {
            self.paint_run_glyphs(scene, run, self.pen + run.offset_x);
            if run.bold {
                self.paint_run_glyphs(scene, run, self.pen + run.offset_x + BOLD_OFFSET_PX);
            }
        }
        self.paint_decorations(scene);
    }

    fn paint_highlight(&self, scene: &mut Scene) {
        let Some(color) = self.highlight else {
            return;
        };
        let Some(face) = self.primary.face() else {
            return;
        };
        let ascent = face.ascender() as f32 * self.scale;
        let descent = -face.descender() as f32 * self.scale;
        let rect = Rect::new(
            f64::from(self.pen - 2.0),
            f64::from(self.baseline - ascent - 1.0),
            f64::from(self.pen + self.run_width + 2.0),
            f64::from(self.baseline + descent + 1.0),
        );
        scene.fill(Fill::NonZero, Affine::IDENTITY, color, None, &rect);
    }

    fn paint_run_glyphs(&self, scene: &mut Scene, run: &PreparedRun, pen: f32) {
        let glyph_transform = run.italic.then_some(Affine::skew(ITALIC_SHEAR, 0.0));
        scene
            .draw_glyphs(&run.face.font)
            .font_size(self.font_size_px)
            .brush(self.color)
            .glyph_transform(glyph_transform)
            .transform(Affine::translate((f64::from(pen), f64::from(self.baseline))))
            .draw(Fill::NonZero, run.glyphs.iter().copied());
    }

    fn paint_decorations(&self, scene: &mut Scene) {
        if self.run_width <= 0.0 {
            return;
        }
        let Some(face) = self.primary.face() else {
            return;
        };
        let em = face.units_per_em() as f32;
        if self.underline {
            let metrics = face.underline_metrics();
            let position = metrics.map(|metrics| metrics.position as f32).unwrap_or(-0.1 * em);
            let thickness = metrics.map(|metrics| metrics.thickness as f32).unwrap_or(0.05 * em);
            self.paint_bar(scene, position, thickness);
        }
        if self.strike {
            let metrics = face.strikeout_metrics();
            let position = metrics.map(|metrics| metrics.position as f32).unwrap_or(0.26 * em);
            let thickness = metrics.map(|metrics| metrics.thickness as f32).unwrap_or(0.05 * em);
            self.paint_bar(scene, position, thickness);
        }
        if self.dashed_underline {
            let metrics = face.underline_metrics();
            let position = metrics.map(|metrics| metrics.position as f32).unwrap_or(-0.1 * em);
            let thickness = metrics.map(|metrics| metrics.thickness as f32).unwrap_or(0.05 * em);
            let height = (thickness * self.scale).max(0.5);
            let y = self.baseline - position * self.scale - height / 2.0;
            let dash = 3.0_f32.max(height * 2.0);
            let gap = 2.0_f32.max(height);
            let mut x = self.pen;
            let end = x + self.run_width;
            while x < end {
                let right = x + dash.min(end - x);
                let rect = Rect::new(f64::from(x), f64::from(y), f64::from(right), f64::from(y + height));
                scene.fill(Fill::NonZero, Affine::IDENTITY, self.color, None, &rect);
                x += dash + gap;
            }
        }
    }

    fn paint_bar(&self, scene: &mut Scene, center_up: f32, thickness: f32) {
        let height = (thickness * self.scale).max(0.5);
        let center = self.baseline - center_up * self.scale;
        let rect = Rect::new(
            f64::from(self.pen),
            f64::from(center - height / 2.0),
            f64::from(self.pen + self.run_width),
            f64::from(center + height / 2.0),
        );
        scene.fill(Fill::NonZero, Affine::IDENTITY, self.color, None, &rect);
    }
}

pub fn measure_text(chain: &[Arc<CellFace>], fonts: &SheetFonts, text: &str, font_size_pt: f32) -> f32 {
    let font_size_px = font_size_pt * PX_PER_PT;
    segment_text(chain, fonts, text)
        .into_iter()
        .filter_map(|(face, slice)| {
            let parsed = face.face()?;
            let advance: i32 = shape(&parsed, slice).glyph_positions().iter().map(|position| position.x_advance).sum();
            Some(advance as f32 * font_size_px / parsed.units_per_em() as f32)
        })
        .sum()
}

fn shape(face: &Face<'_>, text: &str) -> GlyphBuffer {
    let mut buffer = UnicodeBuffer::new();
    buffer.push_str(text);
    rustybuzz::shape(face, &[], buffer)
}

/// Candidate OS CJK font files used as an immediate fallback only when BetterOffice's optional
/// CJK font pack is not yet installed (downloading or offline).
fn system_cjk_font_paths() -> Vec<PathBuf> {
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
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/Supplemental/PingFang.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/STHeiti Medium.ttc",
            "/System/Library/Fonts/STHeiti Light.ttc",
            "/System/Library/Fonts/Supplemental/Songti.ttc",
            "/System/Library/Fonts/AppleSDGothicNeo.ttc",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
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
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Vec::new()
    }
}
