//! A project tile's hue, for UI that echoes the icon (the side tabs' `Icon tint` group labels):
//! the colourful pixels of its image, else its chosen avatar colour. A neutral tile has none.

use super::{AdaptedKey, Icons, Project, Shown, chosen_color, insert_capped};

/// The OKLCH hue each of Desktop's avatar colours sits at, in `Palette::avatars` order: orange,
/// yellow, cyan, green, red, pink, blue, purple, and gray, which has none.
const AVATAR_HUES: [Option<f32>; 9] = [Some(56.0), Some(92.0), Some(206.0), Some(152.0), Some(25.0), Some(350.0), Some(254.0), Some(292.0), None];

/// An image counts as coloured once this share of its opaque pixels is.
const COLOURFUL_SHARE: f32 = 0.04;
/// OKLab chroma below which a pixel reads as gray.
const GRAY_CHROMA: f32 = 0.04;
const MAX_HUES: usize = 256;

impl Icons {
    /// The OKLCH hue (degrees) of `project`'s tile: the chroma-weighted mean of its image's
    /// colourful pixels, else its chosen avatar colour. None for a gray or letter tile.
    pub fn hue<'a>(&self, project: impl Into<Project<'a>>) -> Option<f32> {
        let project = project.into();
        let found = match self.found(&project) {
            Some(Shown::Tile(img, src) | Shown::Mark(img, src)) => Some((AdaptedKey::Raster(img.id()), src)),
            Some(Shown::Vector(_, hash, src)) => Some((AdaptedKey::Vector(hash), src)),
            None => None,
        };
        found
            .and_then(|(key, src)| self.cached_hue(key, &src))
            .or_else(|| chosen_color(project.color).and_then(|v| AVATAR_HUES[v]))
    }

    fn cached_hue(&self, key: AdaptedKey, src: &image::RgbaImage) -> Option<f32> {
        if let Some(&hue) = self.hues.borrow().get(&key) {
            return hue;
        }
        let hue = image_hue(src);
        insert_capped(&mut self.hues.borrow_mut(), MAX_HUES, key, hue);
        hue
    }
}

fn image_hue(img: &image::RgbaImage) -> Option<f32> {
    let (mut a, mut b, mut opaque, mut colourful) = (0.0_f32, 0.0_f32, 0_u32, 0_u32);
    for px in img.pixels() {
        let [r, g, bl, alpha] = px.0;
        if alpha < 32 {
            continue;
        }
        opaque += 1;
        let (pa, pb) = oklab_ab(r, g, bl);
        let chroma = (pa * pa + pb * pb).sqrt();
        if chroma < GRAY_CHROMA {
            continue;
        }
        colourful += 1;
        let weight = f32::from(alpha) / 255.0;
        a += pa * weight;
        b += pb * weight;
    }
    if opaque == 0 || (colourful as f32) < opaque as f32 * COLOURFUL_SHARE || (a == 0.0 && b == 0.0) {
        return None;
    }
    Some(b.atan2(a).to_degrees().rem_euclid(360.0))
}

/// An sRGB pixel's OKLab `a` and `b` (Björn Ottosson's matrices).
fn oklab_ab(r: u8, g: u8, b: u8) -> (f32, f32) {
    let lin = |c: u8| {
        let c = f32::from(c) / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = (lin(r), lin(g), lin(b));
    let l = (0.412_221_47 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    (1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s, 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s)
}
