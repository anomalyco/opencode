//! Pixel buffers in linear light with premultiplied alpha.

#[cfg(not(target_arch = "wasm32"))]
use image::{ImageBuffer, Rgba, imageops::FilterType};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type RgbaImage = image::RgbaImage;

/// Minimal RGBA8 pixel wrapper matching `image::Rgba<u8>`'s `.0` tuple field on `wasm32`.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
pub(crate) struct RgbaPixel(pub [u8; 4]);

/// Lightweight RGBA8 buffer replacing `image::RgbaImage` on `wasm32` so the web build omits
/// pure-Rust image codecs while keeping SVG miniature analysis and unread-notch scaling intact.
#[cfg(target_arch = "wasm32")]
pub(crate) struct RgbaImage {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

#[cfg(target_arch = "wasm32")]
impl RgbaImage {
    pub(crate) fn empty() -> Self {
        Self { width: 0, height: 0, data: Vec::new() }
    }

    pub(crate) fn from_raw(width: u32, height: u32, data: Vec<u8>) -> Option<Self> {
        let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        (data.len() == expected).then_some(Self { width, height, data })
    }

    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    pub(crate) fn height(&self) -> u32 {
        self.height
    }

    pub(crate) fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub(crate) fn as_raw(&self) -> &Vec<u8> {
        &self.data
    }

    pub(crate) fn get_pixel(&self, x: u32, y: u32) -> RgbaPixel {
        let i = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        let px = self.data.get(i..i + 4).map_or([0; 4], |s| [s[0], s[1], s[2], s[3]]);
        RgbaPixel(px)
    }

    pub(crate) fn pixels(&self) -> impl Iterator<Item = RgbaPixel> + '_ {
        self.data.as_chunks::<4>().0.iter().copied().map(RgbaPixel)
    }
}

pub(crate) fn lin(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

pub(crate) fn enc(c: f32) -> f32 {
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

pub(crate) struct Buf {
    pub w: u32,
    pub h: u32,
    pub px: Vec<[f32; 4]>,
}

impl Buf {
    pub(crate) fn new(w: u32, h: u32) -> Buf {
        Buf { w, h, px: vec![[0.0; 4]; (w * h) as usize] }
    }

    pub(crate) fn from_rgba8(img: &RgbaImage) -> Buf {
        // A stack LUT indexed by `u8`: no heap allocation, and the index is always in bounds.
        let table: [f32; 256] = std::array::from_fn(|i| lin(i as f32 / 255.0));
        let px = img.pixels().map(|p| {
            let [r, g, b, alpha] = p.0;
            let a = f32::from(alpha) / 255.0;
            [table[usize::from(r)] * a, table[usize::from(g)] * a, table[usize::from(b)] * a, a]
        });
        Buf { w: img.width(), h: img.height(), px: px.collect() }
    }

    pub(crate) fn to_rgba8(&self) -> Vec<u8> {
        let q = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.px
            .iter()
            .flat_map(|&[r, g, b, a]| {
                if a <= 1e-4 {
                    return [0, 0, 0, 0];
                }
                [q(enc(r / a)), q(enc(g / a)), q(enc(b / a)), q(a)]
            })
            .collect()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn coverage(&self) -> f32 {
        self.px.iter().map(|p| p[3]).sum::<f32>() / self.px.len().max(1) as f32
    }

    /// Crops to the visible pixels, as a centred square.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn trim(self) -> Buf {
        let (mut x0, mut y0, mut x1, mut y1) = (self.w, self.h, 0, 0);
        for y in 0..self.h {
            for x in 0..self.w {
                if self.px[(y * self.w + x) as usize][3] > 0.03 {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x + 1);
                    y1 = y1.max(y + 1);
                }
            }
        }
        if x1 <= x0 || y1 <= y0 {
            return self;
        }
        let side = (x1 - x0).max(y1 - y0);
        if side == self.w && side == self.h {
            return self;
        }
        let (cx, cy) = ((x0 + x1) as i64, (y0 + y1) as i64);
        let (ox, oy) = ((cx - side as i64) / 2, (cy - side as i64) / 2);
        let mut out = Buf::new(side, side);
        out.over(&self, -ox, -oy);
        out
    }

    /// The centred square a square box shows of it under `object-fit: cover`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn cover(self) -> Buf {
        let side = self.w.min(self.h);
        if self.w == self.h {
            return self;
        }
        let mut out = Buf::new(side, side);
        out.over(&self, -(((self.w - side) / 2) as i64), -(((self.h - side) / 2) as i64));
        out
    }

    /// Draws `src` over this at (`ox`, `oy`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn over(&mut self, src: &Buf, ox: i64, oy: i64) {
        for y in 0..src.h as i64 {
            let ty = y + oy;
            if ty < 0 || ty >= self.h as i64 {
                continue;
            }
            for x in 0..src.w as i64 {
                let tx = x + ox;
                if tx < 0 || tx >= self.w as i64 {
                    continue;
                }
                let s = src.px[(y * src.w as i64 + x) as usize];
                let d = &mut self.px[(ty * self.w as i64 + tx) as usize];
                for c in 0..4 {
                    d[c] = s[c] + d[c] * (1.0 - s[3]);
                }
            }
        }
    }

    /// Halves with a box filter while that stays at least twice the target, then Lanczos.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn resize(self, w: u32, h: u32) -> Buf {
        let mut b = self;
        while b.w >= w * 4 && b.h >= h * 4 {
            b = b.halve();
        }
        if b.w == w && b.h == h {
            return b;
        }
        let img: ImageBuffer<Rgba<f32>, Vec<f32>> =
            ImageBuffer::from_fn(b.w, b.h, |x, y| Rgba(b.px.get((y * b.w + x) as usize).copied().unwrap_or_default()));
        let out = image::imageops::resize(&img, w, h, FilterType::Lanczos3);
        let raw = out.into_raw();
        let px = raw.as_chunks::<4>().0.iter().map(|c| {
            let a = c[3].clamp(0.0, 1.0);
            [c[0].clamp(0.0, a), c[1].clamp(0.0, a), c[2].clamp(0.0, a), a]
        });
        Buf { w, h, px: px.collect() }
    }

    /// Halves with a box filter while at least 4× the target, then bilinearly resamples in linear
    /// premultiplied light (`wasm32` path without pulling `image::imageops`).
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn resize(self, w: u32, h: u32) -> Buf {
        let mut b = self;
        if b.w == 0 || b.h == 0 || w == 0 || h == 0 {
            return Buf::new(w, h);
        }
        while b.w >= w.saturating_mul(4) && b.h >= h.saturating_mul(4) {
            b = b.halve();
        }
        if b.w == w && b.h == h {
            return b;
        }
        let mut out = Buf::new(w, h);
        let sx_step = b.w as f32 / w as f32;
        let sy_step = b.h as f32 / h as f32;
        let max_x = b.w - 1;
        let max_y = b.h - 1;
        for y in 0..h {
            let sy = ((y as f32 + 0.5) * sy_step - 0.5).clamp(0.0, max_y as f32);
            let y0 = sy.floor() as u32;
            let y1 = (y0 + 1).min(max_y);
            let fy = sy - y0 as f32;
            for x in 0..w {
                let sx = ((x as f32 + 0.5) * sx_step - 0.5).clamp(0.0, max_x as f32);
                let x0 = sx.floor() as u32;
                let x1 = (x0 + 1).min(max_x);
                let fx = sx - x0 as f32;
                let sample = |px: u32, py: u32| b.px[(py * b.w + px) as usize];
                let (p00, p10) = (sample(x0, y0), sample(x1, y0));
                let (p01, p11) = (sample(x0, y1), sample(x1, y1));
                let c: [f32; 4] = std::array::from_fn(|i| {
                    let top = p00[i] + (p10[i] - p00[i]) * fx;
                    let bot = p01[i] + (p11[i] - p01[i]) * fx;
                    top + (bot - top) * fy
                });
                let a = c[3].clamp(0.0, 1.0);
                out.px[(y * w + x) as usize] = [c[0].clamp(0.0, a), c[1].clamp(0.0, a), c[2].clamp(0.0, a), a];
            }
        }
        out
    }

    pub(crate) fn halve(&self) -> Buf {
        let (w, h) = (self.w / 2, self.h / 2);
        let mut out = Buf::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let at = |dx: u32, dy: u32| self.px[((y * 2 + dy) * self.w + x * 2 + dx) as usize];
                let (a, b, c, d) = (at(0, 0), at(1, 0), at(0, 1), at(1, 1));
                out.px[(y * w + x) as usize] = std::array::from_fn(|i| (a[i] + b[i] + c[i] + d[i]) * 0.25);
            }
        }
        out
    }
}
