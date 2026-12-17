//! The 16 pt project face with room for its unread dot. Cut the coverage of the tile itself,
//! rather than masking a subtree: every row then samples a small ordinary image. The gap is
//! transparent, including over a selected row. The dot and the letter remain native elements.

use super::*;
use crate::pixels::{Buf, RgbaImage};
use rune::Pixels;

#[derive(Hash, PartialEq, Eq)]
enum Art { Letter, Tile([u8; 32]), Mark([u8; 32]), Vector(u64) }

#[derive(Hash, PartialEq, Eq)]
struct Key {
    art: Art,
    px: u32,
    dark: bool,
    forced: bool,
    bg: [u32; 4],
    border: [u32; 4],
}

#[derive(Default)]
pub(super) struct Tiles(HashMap<Key, Pixels>);

impl Tiles {
    pub(super) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .0
            .capacity()
            .saturating_mul(std::mem::size_of::<Key>() + std::mem::size_of::<Pixels>() + 1);
        for px in self.0.values() {
            let (w, h) = px.size();
            total = total.saturating_add((w as usize).saturating_mul(h as usize).saturating_mul(4));
        }
        total
    }
}

fn color(c: Color) -> [u32; 4] { [c.r, c.g, c.b, c.a].map(f32::to_bits) }

impl Icons {
    /// Desktop's session badge (`project-avatar.css`, `[data-unread]`). Letter tiles of the
    /// same colour share their notched face, independent of the letter. Logos keep their art.
    #[inline]
    pub fn unread_face<'a>(&self, pal: &Palette, project: impl Into<Project<'a>>) -> El {
        self.unread_face_inner(pal, project.into())
    }

    fn unread_face_inner(&self, pal: &Palette, p: Project<'_>) -> El {
        const PT: f32 = 16.0;
        let size = (PT * self.scale()).round().clamp(1.0, 256.0) as u32;
        let variant = chosen_color(p.color).unwrap_or(8);
        let chosen = (variant < 8).then_some(variant);
        let image = self.found(&p);
        let (art, src) = match &image {
            Some(Shown::Tile(i, src)) if src.width() > 0 && src.height() > 0 => (Art::Tile(i.id()), Some(src)),
            Some(Shown::Mark(i, src)) if src.width() > 0 && src.height() > 0 => (Art::Mark(i.id()), Some(src)),
            Some(Shown::Vector(_, hash, src)) if src.width() > 0 && src.height() > 0 => (Art::Vector(*hash), Some(src)),
            _ => (Art::Letter, None),
        };
        let mark = matches!(art, Art::Mark(_));
        let (bg, border) = if mark { (pal.tile, pal.ring) } else { pal.avatars[variant] };
        let key = Key { art, px: size, dark: pal.dark, forced: pal.forced, bg: color(bg), border: color(border) };
        let mut cache = self.unread.borrow_mut();
        if cache.0.len() >= 128 && !cache.0.contains_key(&key) { cache.0.clear(); cache.0.shrink_to(32); }
        let face = cache.0.entry(key).or_insert_with(|| {
            let pixels = Pixels::new();
            let logo_buf = src.map(|s| {
                let side = if mark { (size as f32 * 0.75).round().max(1.0) as u32 } else { size };
                let adapted = keycap::adapt_monochrome(s, pal.dark)
                    .and_then(|px| RgbaImage::from_raw(s.width(), s.height(), px));
                let buf = Buf::from_rgba8(adapted.as_ref().unwrap_or(s)).resize(side, side).to_rgba8();
                (buf, side, (size - side) / 2)
            });
            let logo_ref = logo_buf.as_ref().map(|(b, side, off)| (b.as_slice(), *side, *off));
            let mut rgba = keycap::unread_rgba(pal, chosen, logo_ref, mark, PT, size);
            for (i, p) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let dx = PT - (i as u32 % size) as f32 * PT / size as f32 - 0.5 * PT / size as f32;
                let dy = (i as u32 / size) as f32 * PT / size as f32 + 0.5 * PT / size as f32;
                p[3] = (f32::from(p[3]) * (dx.hypot(dy) - 4.0).clamp(0.0, 1.0)).round() as u8;
            }
            pixels.set(size, size, rgba);
            pixels
        });
        // Keep the face's usual outer-edge coverage (`Icons::mark` and `Icons::found_view`).
        // The unread mask changes the top-right corner, not the other three corners.
        let mut tile = el().size(PT, PT).radius(PT * styles::RADIUS).pixels_fit(face, SurfaceFit::Fill);
        if src.is_none() {
            let name = if p.name.is_empty() { opencode_kit::path::basename(p.directory) } else { p.name };
            let first = name.chars().next().or_else(|| p.id.chars().next());
            let letter = first.map_or_else(|| "?".into(), |c| c.to_uppercase().to_string());
            let ink = keycap::letter_ink(pal, chosen);
            tile = tile.center().child(text(letter).font(TextStyle::new(11.0, 560.0).lh(PT)).color(ink));
        }
        keycap::lift(pal, tile, PT).a11y_hidden()
    }
}

/// A small, centre-cropped copy of a vector logo for the notched tile. Decode on the existing
/// icon worker, never on the key that first puts an unread project on screen.
pub(super) fn svg_miniature(bytes: &[u8]) -> Option<RgbaImage> {
    let rgba = rune::image::svg_rgba_cover(bytes, PX).ok()?;
    RgbaImage::from_raw(PX, PX, rgba)
}
