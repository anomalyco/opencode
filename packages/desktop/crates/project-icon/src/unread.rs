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
    finish: Finish,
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
        let finish = self.finish();
        let key = Key { art, px: size, finish, dark: pal.dark, forced: pal.forced, bg: color(bg), border: color(border) };
        let mut cache = self.unread.borrow_mut();
        if cache.0.len() >= 128 && !cache.0.contains_key(&key) { cache.0.clear(); cache.0.shrink_to(32); }
        let face = cache.0.entry(key).or_insert_with(|| {
            let pixels = Pixels::new();
            let mut rgba = if finish == Finish::Dome {
                let logo_buf = src.map(|s| {
                    let side = if mark { (size as f32 * 0.75).round().max(1.0) as u32 } else { size };
                    let adapted = keycap::adapt_monochrome(s, pal.dark)
                        .and_then(|px| RgbaImage::from_raw(s.width(), s.height(), px));
                    let buf = Buf::from_rgba8(adapted.as_ref().unwrap_or(s)).resize(side, side).to_rgba8();
                    (buf, side, (size - side) / 2)
                });
                let logo_ref = logo_buf.as_ref().map(|(b, side, off)| (b.as_slice(), *side, *off));
                keycap::unread_rgba(pal, chosen, logo_ref, mark, PT, size)
            } else {
                // Every face starts as the letter tile's surface, so a logo's transparent margin
                // shows the same squircle a letter sits on; under a logo it leaves the ring off,
                // since the ring is drawn once, over the logo.
                let mut rgba = if finish.lit() {
                    finish::body(pal, variant, finish, size)
                } else if src.is_some() {
                    styles::desktop_body(pal, variant, PT, size)
                } else { styles::draw(pal, "", variant, &Look::style(Style::Desktop), PT, size) };
                if let Some(src) = src {
                    let side = if mark { (size as f32 * 0.75).round().max(1.0) as u32 } else { size };
                    let logo = Buf::from_rgba8(src).resize(side, side).to_rgba8();
                    let offset = (size - side) / 2;
                    let rgb = [bg.r, bg.g, bg.b].map(|c| pixels::enc(c) * 255.0);
                    let edge = [border.r, border.g, border.b].map(|c| pixels::enc(c) * 255.0);
                    for (i, dest) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let (x, y) = (i as u32 % size, i as u32 / size);
                        let (u, v) = ((x as f32 + 0.5) / size as f32, (y as f32 + 0.5) / size as f32);
                        let inset = -styles::round_box(u - 0.5, v - 0.5, 0.5, styles::RADIUS) * PT;
                        // Desktop's ring lies over the logo, as `Icons::picture` draws it; a lit
                        // finish's light draws the edge instead.
                        let ring = if finish.ringed() { ((0.5 - inset) * size as f32 / PT + 0.5).clamp(0.0, 1.0) * border.a } else { 0.0 };
                        let sample = (x >= offset && y >= offset && x < offset + side && y < offset + side)
                            .then(|| &logo[(((y-offset)*side+x-offset)*4) as usize..]);
                        for k in 0..3 {
                            let base = if mark { rgb[k] } else { f32::from(dest[k]) };
                            let over = sample.map_or(base, |s| base + (f32::from(s[k])-base)*f32::from(s[3])/255.0);
                            dest[k] = (over + (edge[k] - over) * ring).round() as u8;
                        }
                    }
                }
                let light = finish.lit().then(|| finish::light(finish, src.is_some(), PT, size));
                if let Some(light) = &light {
                    for (i, p) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let l = &light[i * 4..];
                        for k in 0..3 { p[k] = ((u32::from(p[k])*(255-u32::from(l[3]))+u32::from(l[k])*u32::from(l[3])+127)/255) as u8; }
                    }
                }
                rgba
            };
            for (i, p) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let dx = PT - (i as u32 % size) as f32 * PT / size as f32 - 0.5 * PT / size as f32;
                let dy = (i as u32 / size) as f32 * PT / size as f32 + 0.5 * PT / size as f32;
                p[3] = (f32::from(p[3]) * (dx.hypot(dy)-4.0).clamp(0.0, 1.0)).round() as u8;
            }
            pixels.set(size, size, rgba);
            pixels
        });
        // Keep the face's usual outer-edge coverage (`Icons::mark` and `Icons::picture`).
        // The unread mask changes the top-right corner, not the other three corners.
        let mut tile = el().size(PT, PT).radius(PT * styles::RADIUS).pixels_fit(face, SurfaceFit::Fill);
        if src.is_none() {
            let name = if p.name.is_empty() { opencode_kit::path::basename(p.directory) } else { p.name };
            let first = name.chars().next().or_else(|| p.id.chars().next());
            let letter = first.map_or_else(|| "?".into(), |c| c.to_uppercase().to_string());
            let (weight, ink) = if finish == Finish::Dome { (560.0, keycap::letter_ink(pal, chosen)) } else { (530.0, pal.fg) };
            tile = tile.center().child(text(letter).font(TextStyle::new(11.0, weight).lh(PT)).color(ink));
        }
        self.lift(pal, tile, PT)
    }
}

/// A small, centre-cropped copy of a vector logo for the notched tile. Decode on the existing
/// icon worker, never on the key that first puts an unread project on screen.
pub(super) fn svg_miniature(bytes: &[u8]) -> Option<RgbaImage> {
    let rgba = rune::image::svg_rgba_cover(bytes, PX).ok()?;
    RgbaImage::from_raw(PX, PX, rgba)
}
