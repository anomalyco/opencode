//! A Word file's faces: each font requirement the layout reports resolves to a chain of bundled
//! faces (Word's substitutes, a face per script, then Word's last resort), registered once for
//! measurement and once for drawing under the same id. Font bytes are shared via `Blob<u8>`
//! (`Arc`-backed) and the unshaped-text fallback `FontStore` is constructed lazily on first use.
//! After BetterOffice's native viewer (`fonts.rs`, Apache-2.0) and the `betteroffice-docx`
//! facade's registry.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow};
use betteroffice_fonts::LastResortOffice;
use docx_raster::FontChains;
use ooxml_text::{FontId, FontStore, ShapeDirection, ShapeFeature, shape_with_direction};
use serde_json::Value;
use vello::Glyph;
use vello::peniko::{Blob, FontData};

use crate::fonts::FontPacks;

type ShapedRuns = Vec<(u32, Vec<Glyph>)>;

pub struct FontRegistry {
    faces: HashMap<u32, FontData>,
    /// Faces in the exact order registered with `docx_layout`, so lazy `store` construction
    /// reproduces identical `FontId` assignments without duplicating font bytes upfront.
    registered: Vec<(u32, Blob<u8>)>,
    store: OnceLock<Result<FontStore, String>>,
    cjk_fallback: Option<u32>,
    pub chains: FontChains,
    pub chain_ids: BTreeMap<String, Vec<u32>>,
}

impl FontRegistry {
    /// Registers the faces `requirements` (the layout's `[{key, family, bold, italic, scripts}]`)
    /// need. Measurement fonts are per thread, so a document opens on a thread of its own.
    pub fn load(requirements: &Value, packs: &FontPacks) -> Result<Self> {
        docx_layout::clear_measure_fonts();
        let mut faces = HashMap::new();
        let mut registered = Vec::new();
        let mut by_face: HashMap<(String, bool, bool), u32> = HashMap::new();
        let mut chain_ids = BTreeMap::new();
        let mut cjk_fallback = None;
        for requirement in requirements.as_array().context("font requirements are not an array")? {
            let key = requirement["key"].as_str().context("font requirement has no key")?;
            let family = requirement["family"].as_str().filter(|f| !f.trim().is_empty()).unwrap_or("Calibri");
            let (bold, italic) = (requirement["bold"] == true, requirement["italic"] == true);
            let scripts: Vec<String> = requirement["scripts"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_owned)).collect();
            let wants_cjk = scripts.iter().any(|s| s.starts_with("cjk"));
            let mut chain = Vec::new();
            for handle in packs.resolve(family, bold, italic, &scripts, LastResortOffice::Word) {
                let face_key = (handle.family.clone(), handle.bold, handle.italic);
                let is_cjk_face = wants_cjk && is_cjk_handle(&handle.family);
                let id = if let Some(&existing) = by_face.get(&face_key) {
                    existing
                } else {
                    let Some(blob) = packs.load_blob(&handle) else { continue };
                    let Ok(engine) = docx_layout::register_measure_font(blob.data()) else { continue };
                    faces.insert(engine, FontData::new(blob.clone(), 0));
                    registered.push((engine, blob));
                    by_face.insert(face_key, engine);
                    engine
                };
                if is_cjk_face && cjk_fallback.is_none() {
                    cjk_fallback = Some(id);
                }
                if !chain.contains(&id) {
                    chain.push(id);
                }
            }
            if chain.is_empty() {
                chain.push(FontId::base_latin(bold, italic).to_u32());
            }
            chain_ids.insert(key.to_owned(), chain);
        }
        for (bold, italic, bytes) in base_latin::faces() {
            faces.insert(FontId::base_latin(bold, italic).to_u32(), FontData::new(Blob::new(std::sync::Arc::new(bytes)), 0));
        }
        let chains = chain_ids.iter().map(|(key, ids)| (key.clone(), ids.iter().copied().map(FontId::from_u32).collect())).collect();
        Ok(Self { faces, registered, store: OnceLock::new(), cjk_fallback, chains, chain_ids })
    }

    pub fn face(&self, id: u32) -> Option<&FontData> {
        self.faces.get(&id)
    }

    fn fallback_store(&self) -> Result<&FontStore> {
        self.store
            .get_or_init(|| {
                let mut store = FontStore::new();
                for (expected_id, blob) in &self.registered {
                    let raster = store
                        .register_slice(blob.data())
                        .map_err(|e| format!("register fallback font {expected_id}: {e}"))?;
                    if raster.to_u32() != *expected_id {
                        return Err(format!(
                            "font registry ids diverged: expected {expected_id}, got {}",
                            raster.to_u32()
                        ));
                    }
                }
                Ok(store)
            })
            .as_ref()
            .map_err(|e| anyhow!("{e}"))
    }

    /// Shapes a text run the layout left unshaped (its CSS `font` shorthand), through the
    /// requirement's chain, character by character to the first face that has the glyph.
    pub fn shape_fallback(&self, text: &str, font: &str, rtl: bool, small_caps: bool, letter_spacing: f32, word_spacing: f32) -> Result<(f32, ShapedRuns)> {
        let store = self.fallback_store()?;
        let spec = parse_css_font(font)?;
        let mut stack = [0u8; 128];
        let key_owned;
        let key: &str = if spec.family.is_ascii() && spec.family.len() + 4 <= stack.len() {
            let n = spec.family.len();
            for (dst, &src) in stack[..n].iter_mut().zip(spec.family.as_bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            stack[n] = b'|';
            stack[n + 1] = b'0' + u8::from(spec.bold);
            stack[n + 2] = b'|';
            stack[n + 3] = b'0' + u8::from(spec.italic);
            // All bytes written above are ASCII, so UTF-8 validation always succeeds.
            std::str::from_utf8(&stack[..n + 4]).unwrap_or_default()
        } else {
            key_owned = format!("{}|{}|{}", spec.family.to_lowercase(), u8::from(spec.bold), u8::from(spec.italic));
            key_owned.as_str()
        };
        let fallback_with_cjk = self.cjk_fallback.map(|id| [FontId::base_latin(spec.bold, spec.italic), FontId::from_u32(id)]);
        let fallback_latin = [FontId::base_latin(spec.bold, spec.italic)];
        let default_chain: &[FontId] = match &fallback_with_cjk {
            Some(pair) if crate::fonts::cjk_text(text) => &pair[..],
            _ => &fallback_latin[..],
        };
        let chain: &[FontId] = self.chains.get(key).map_or(default_chain, Vec::as_slice);
        let mut segments: Vec<(FontId, usize, usize)> = Vec::new();
        for (start, ch) in text.char_indices() {
            let font = store.resolve_with_family(chain, ch, spec.bold, spec.italic, spec.family).ok_or_else(|| anyhow!("text fallback has no face"))?;
            let end = start + ch.len_utf8();
            match segments.last_mut() {
                Some(last) if last.0 == font => last.2 = end,
                _ => segments.push((font, start, end)),
            }
        }
        if rtl {
            segments.reverse();
        }
        let direction = if rtl { ShapeDirection::Rtl } else { ShapeDirection::Ltr };
        let features = if spec.small_caps || small_caps { vec![ShapeFeature { tag: *b"smcp", value: 1 }] } else { Vec::new() };
        let mut pen = 0.0f32;
        let mut runs = Vec::new();
        let count = segments.len();
        for (segment, &(font_id, start, end)) in segments.iter().enumerate() {
            let text = &text[start..end];
            let shaped = shape_with_direction(store, font_id, text, spec.size, &features, direction)?;
            let glyphs = shaped
                .iter()
                .enumerate()
                .map(|(index, glyph)| {
                    let placed = Glyph { id: glyph.glyph_id, x: pen + glyph.x_offset, y: -glyph.y_offset };
                    pen += glyph.x_advance;
                    if shaped.get(index + 1).is_none_or(|next| next.cluster != glyph.cluster) {
                        if text.get(glyph.cluster as usize..).and_then(|t| t.chars().next()) == Some(' ') {
                            pen += word_spacing;
                        }
                        if index + 1 < shaped.len() || segment + 1 < count {
                            pen += letter_spacing;
                        }
                    }
                    placed
                })
                .collect();
            runs.push((font_id.to_u32(), glyphs));
        }
        Ok((spec.size, runs))
    }
}

struct CssFont<'a> {
    family: &'a str,
    size: f32,
    bold: bool,
    italic: bool,
    small_caps: bool,
}

fn parse_css_font(font: &str) -> Result<CssFont<'_>> {
    let mut size_match = None;
    let mut cursor = 0usize;
    for token in font.split_whitespace() {
        let index = cursor + font[cursor..].find(token).with_context(|| format!("unsupported font shorthand {font}"))?;
        cursor = index + token.len();
        if token.ends_with("px") {
            size_match = Some((index, token));
            break;
        }
    }
    let (size_index, size_token) = size_match.with_context(|| format!("font has no size: {font}"))?;
    let size = size_token.strip_suffix("px").and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite() && *v > 0.0).with_context(|| format!("invalid font size {size_token}"))?;
    let (mut bold, mut italic, mut small_caps) = (false, false, false);
    for token in font[..size_index].split_whitespace() {
        match token {
            "normal" => {}
            "italic" | "oblique" => italic = true,
            "small-caps" => small_caps = true,
            "bold" | "bolder" => bold = true,
            value => {
                let weight = value.parse::<u16>().with_context(|| format!("unsupported font token {value}"))?;
                if !(1..=1000).contains(&weight) {
                    return Err(anyhow!("invalid font weight {value}"));
                }
                bold = weight >= 600;
            }
        }
    }
    let family = first_family(font[size_index + size_token.len()..].trim()).trim_matches(['\'', '"']).trim();
    if family.is_empty() {
        return Err(anyhow!("font has no family: {font}"));
    }
    Ok(CssFont { family, size, bold, italic, small_caps })
}

fn is_cjk_handle(family: &str) -> bool {
    family.starts_with("system-cjk:")
        || matches!(
            family,
            "Noto Sans SC" | "Noto Serif SC" | "Noto Sans TC" | "Noto Sans JP" | "Noto Sans KR"
        )
}

fn first_family(value: &str) -> &str {
    let mut quote = None;
    for (index, &b) in value.as_bytes().iter().enumerate() {
        match b {
            b'\'' | b'"' if quote == Some(b) => quote = None,
            b'\'' | b'"' if quote.is_none() => quote = Some(b),
            b',' if quote.is_none() => return &value[..index],
            _ => {}
        }
    }
    value
}
