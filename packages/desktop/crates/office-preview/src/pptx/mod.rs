//! PowerPoint (`presentation.worker.ts`): the deck opens with no faces of its own, every family it
//! names is registered with the face PowerPoint would draw it with (`presentationFace`), and each
//! slide is laid out and becomes a scene on request. Embedded media stays compact in the opened
//! package and decodes lazily on slide render into a bounded `16 MiB` decoded-RGBA LRU. After
//! BetterOffice's native viewer (`pptx_editing.rs`, Apache-2.0).

mod paint;
mod scene;

use std::cell::RefCell;
use std::collections::HashMap;

use anyhow::{Context, Result};
use betteroffice_fonts::{FontSource, LastResortOffice};
use betteroffice_pptx::{OpenOptions, Presentation};
use serde_json::Value;
use vello::peniko::{Blob, FontData, ImageData};

use crate::PageInfo;
use crate::fonts::{FontPacks, cjk_text};
use crate::media::{DECODED_IMAGE_CACHE_BYTES, DecodedImageCache, decode_image};
use crate::shared::PageScene;

/// Px per English Metric Unit: a slide's size from its EMU.
const EMU_PER_PX: f64 = 9525.0;

pub struct Pptx {
    deck: Presentation,
    fonts: HashMap<u32, FontData>,
    /// Index from asset `part_path` into `self.deck.package().media` (zero encoded-byte copy).
    media_index: HashMap<String, usize>,
    /// Bounded lazy decoded-RGBA8 LRU (`16 MiB`) populated only as slides render.
    decoded_images: RefCell<DecodedImageCache>,
    label: Option<FontData>,
    pages: Vec<PageInfo>,
    /// The deck holds Chinese, Japanese or Korean text.
    pub wants_cjk: bool,
}

impl Pptx {
    pub fn open(bytes: &[u8], packs: &FontPacks) -> Result<Pptx> {
        let mut deck = Presentation::open_with_options(bytes, &OpenOptions { font_source: FontSource::Backstop, ..OpenOptions::default() })?;
        let model = serde_json::to_value(deck.model()).unwrap_or_default();
        let mut families = Vec::new();
        collect_families(&model, &mut families);
        let mut fonts = HashMap::new();
        for family in families.iter().map(String::as_str).chain(["Calibri", "Arial"]) {
            for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
                if let Some((_, blob)) = packs.face_blob(family, bold, italic, LastResortOffice::PowerPoint)
                    && let Ok(id) = deck.register_font(family, bold, italic, blob.data())
                {
                    fonts.insert(id, FontData::new(blob, 0));
                }
            }
        }
        let text = model.to_string();
        let wants_cjk = cjk_text(&text);
        let scripts = ["arabic", "hebrew"].into_iter().chain(packs.has_cjk().then_some(["cjk-sc", "cjk-tc", "cjk-jp", "cjk-kr"]).into_iter().flatten());
        for handle in scripts.flat_map(|s| [false, true].map(|bold| packs.script_face(s, bold))).flatten() {
            if let Some(blob) = packs.load_blob(&handle)
                && let Ok(id) = deck.register_fallback_font(&handle.family, handle.bold, handle.italic, blob.data())
            {
                fonts.insert(id, FontData::new(blob, 0));
            }
        }
        let label = packs.face_blob("Arial", false, false, LastResortOffice::PowerPoint).map(|(_, blob)| FontData::new(blob, 0));
        let snapshot = deck.snapshot().context("snapshot opened PPTX")?;
        let (width, height) = (snapshot.width_emu as f64 / EMU_PER_PX, snapshot.height_emu as f64 / EMU_PER_PX);
        let pages = deck.slides().iter().map(|s| PageInfo { width, height, hidden: s.hidden == Some(true), notes: s.notes.trim().to_owned() }).collect();
        let media_index = deck.package().media.iter().enumerate().map(|(i, part)| (part.part_path.clone(), i)).collect();
        let decoded_images = RefCell::new(DecodedImageCache::new(DECODED_IMAGE_CACHE_BYTES));
        Ok(Pptx { deck, fonts, media_index, decoded_images, label, pages, wants_cjk })
    }

    pub fn pages(&self) -> Vec<PageInfo> {
        self.pages.clone()
    }

    pub fn scene(&self, slide: usize) -> Result<PageScene> {
        let rendered = self.deck.render_slide(slide).with_context(|| format!("layout slide {}", slide + 1))?;
        let media = &self.deck.package().media;
        let images = |asset: &str, effects: &[pptx_render::ImageEffect]| -> Result<ImageData, String> {
            let Some(&idx) = self.media_index.get(asset) else {
                return Err(format!("image asset {asset} is missing"));
            };
            let part = &media[idx];
            let mut image = self.decoded_images.borrow_mut().get_or_decode(asset, || decode_image(&part.bytes, &part.part_path))?;
            if !effects.is_empty() {
                let mut pixels = image.data.data().to_vec();
                pptx_render::apply_image_effects(&mut pixels, effects);
                image.data = Blob::from(pixels);
            }
            Ok(image)
        };
        let resources = scene::Resources { fonts: &self.fonts, images: &images, label: self.label.as_ref() };
        scene::translate_slide(&rendered.display_list, &resources).map_err(anyhow::Error::msg)
    }
}

/// Every family a deck names (`typeface`, `latin`, `fontFamily`...), theme references left out,
/// in the order met.
fn collect_families(root: &Value, out: &mut Vec<String>) {
    let mut stack = vec![(None, root)];
    while let Some((key, v)) = stack.pop() {
        if let (Some(k), Some(name)) = (key, v.as_str())
            && matches!(k, "typeface" | "latin" | "fontFamily" | "family" | "font" | "ea" | "cs")
        {
            let name = name.trim();
            if !name.is_empty() && !name.starts_with('+') && !out.iter().any(|f| f.eq_ignore_ascii_case(name)) && out.len() < 64 {
                out.push(name.to_owned());
            }
        }
        match v {
            Value::Object(map) => stack.extend(map.iter().rev().map(|(k, v)| (Some(k.as_str()), v))),
            Value::Array(items) => stack.extend(items.iter().rev().map(|v| (None, v))),
            _ => {}
        }
    }
}
