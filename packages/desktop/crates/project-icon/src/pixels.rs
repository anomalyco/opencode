//! Pixel buffers in linear light with premultiplied alpha.

/// Minimal RGBA8 pixel wrapper holding `[r, g, b, a]`.
#[derive(Clone, Copy)]
pub(crate) struct RgbaPixel(pub [u8; 4]);

/// Lightweight RGBA8 buffer shared across native and `wasm32` targets for icon decoding,
/// monochrome adaptation, and unread-notch scaling without depending on `image`.
pub(crate) struct RgbaImage {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl RgbaImage {
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn empty() -> Self {
        Self { width: 0, height: 0, data: Vec::new() }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn new(width: u32, height: u32) -> Self {
        let len = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        Self { width, height, data: vec![0; len] }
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

fn lanczos3(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1e-6 {
        1.0
    } else if ax < 3.0 {
        let px = std::f32::consts::PI * ax;
        let px3 = px / 3.0;
        (px.sin() / px) * (px3.sin() / px3)
    } else {
        0.0
    }
}

struct AxisTaps {
    start: u32,
    weights: Vec<f32>,
}

fn lanczos_taps(src: u32, dst: u32) -> Vec<AxisTaps> {
    if src == 0 || dst == 0 {
        return Vec::new();
    }
    let ratio = src as f32 / dst as f32;
    let scale = ratio.max(1.0);
    let support = 3.0 * scale;
    let max_idx = (src - 1) as i64;
    let mut taps = Vec::with_capacity(dst as usize);
    for d in 0..dst {
        let center = (d as f32 + 0.5) * ratio - 0.5;
        let left = (center - support).ceil().max(0.0) as i64;
        let right = (center + support).floor().min(max_idx as f32) as i64;
        let (start, end) = if left <= right {
            (left, right)
        } else {
            let c = center.round().clamp(0.0, max_idx as f32) as i64;
            (c, c)
        };
        let mut weights = Vec::with_capacity((end - start + 1) as usize);
        let mut sum = 0.0f32;
        for s in start..=end {
            let w = lanczos3((s as f32 - center) / scale);
            weights.push(w);
            sum += w;
        }
        if sum.abs() > 1e-6 {
            let inv = 1.0 / sum;
            for w in &mut weights {
                *w *= inv;
            }
        } else if !weights.is_empty() {
            weights.fill(0.0);
            let mid = weights.len() / 2;
            weights[mid] = 1.0;
        }
        taps.push(AxisTaps { start: start as u32, weights });
    }
    taps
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

    /// Halves with a box filter while that stays at least 4× the target, then resamples with a
    /// separable Lanczos-3 filter in linear premultiplied light.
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
        let x_taps = lanczos_taps(b.w, w);
        let mut tmp = Buf::new(w, b.h);
        for y in 0..b.h {
            let src_row = (y * b.w) as usize;
            let dst_row = (y * w) as usize;
            for (x, tap) in x_taps.iter().enumerate() {
                let mut acc = [0.0f32; 4];
                for (k, &weight) in tap.weights.iter().enumerate() {
                    let p = b.px[src_row + tap.start as usize + k];
                    for c in 0..4 {
                        acc[c] += p[c] * weight;
                    }
                }
                tmp.px[dst_row + x] = acc;
            }
        }
        let y_taps = lanczos_taps(b.h, h);
        let mut out = Buf::new(w, h);
        for (y, tap) in y_taps.iter().enumerate() {
            let dst_row = y * w as usize;
            for x in 0..w as usize {
                let mut acc = [0.0f32; 4];
                for (k, &weight) in tap.weights.iter().enumerate() {
                    let p = tmp.px[(tap.start as usize + k) * w as usize + x];
                    for c in 0..4 {
                        acc[c] += p[c] * weight;
                    }
                }
                let a = if acc[3].is_finite() { acc[3].clamp(0.0, 1.0) } else { 0.0 };
                let ch = |c: f32| if c.is_finite() { c.clamp(0.0, a) } else { 0.0 };
                out.px[dst_row + x] = [ch(acc[0]), ch(acc[1]), ch(acc[2]), a];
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

impl super::Icons {
    /// The same adapted repository or custom image for inline glyphs, without tile chrome.
    pub fn pixels<'a>(&self, project: impl Into<super::Project<'a>>, size_pt: f32, dark: bool) -> Option<rune::Pixels> {
        Some(self.source_image(self.found(&project.into())?, size_pt, dark).0.pixels().clone())
    }
}
