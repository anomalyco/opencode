//! CPU-side blitting of Office pages and sheet viewports into Rune's software effect slots.
//!
//! Matches the straight-alpha sRGB contract of `blit.wgsl` (`FilterMode::Linear`, clamp-to-edge)
//! when a window renders on `CpuPainter` (for example, software-only Windows hosts staying off
//! WARP or explicit CPU-only windows) instead of leaving the page's white paper blank.

use rune::compose::{CpuEffectSite, CpuFrame};

use super::{OfficeCompositor, collect_slots};
use crate::registry::{self, BitmapPixels};

/// Maximum edge and pixel budget requested from the sidecar for CPU-rendered slots, matching the
/// sidecar's ceiling (`MAX_GPU_FRAME_DIM` / `MAX_PIXELS`).
const MAX_CPU_DIM: u32 = office_protocol::gpu::MAX_GPU_FRAME_DIM;
const MAX_CPU_PIXELS: f64 = 4096.0 * 4096.0;
const INV_255: f32 = 1.0 / 255.0;

impl OfficeCompositor {
    /// Collects visible Office effect slots for a CPU frame, updates registry paint/size tracking,
    /// and snapshots ready RGBA8 bitmaps for [`Self::draw_cpu`].
    ///
    /// Returns `false` when no Office slot is present in the frame.
    pub fn prepare_cpu<S: 'static>(&mut self, f: &CpuFrame<'_, S>) -> bool {
        self.cpu_targets.clear();
        let slots = collect_slots(&f.rt.instances);
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            let settled_cpu = f.rt.render_tier().is_some_and(rune::RenderTier::is_cpu);
            self.set_cpu_consumer_active(!slots.is_empty() || settled_cpu);
        }
        if slots.is_empty() {
            return false;
        }
        self.prepare_cpu_erased(&slots);
        true
    }

    #[inline(never)]
    fn prepare_cpu_erased(&mut self, slots: &[(u32, [f32; 4])]) {
        let marks: Vec<u32> = slots.iter().map(|(m, _)| *m).collect();
        registry::note_painted(&marks);
        let max = f64::from(MAX_CPU_DIM);
        for &(mark, rect) in slots {
            let (w, h) = (f64::from(rect[2]).max(1.0), f64::from(rect[3]).max(1.0));
            let fit = (MAX_CPU_PIXELS / (w * h)).sqrt().min(max / w.max(h)).min(1.0);
            let want = [(w * fit).round().max(1.0) as u32, (h * fit).round().max(1.0) as u32];
            registry::need_size(mark, want);

            let Some(draw) = registry::bitmap(mark) else { continue };
            let bmp = draw.bitmap();
            registry::drawn_at(mark, f64::from(want[0]) / bmp.css_width.max(1.0));
            let rgba = match &bmp.pixels {
                BitmapPixels::Rgba(rgba) => rgba,
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                BitmapPixels::GpuPending(_) | BitmapPixels::GpuImported { .. } => {
                    registry::request_rgba_for_mark(mark, want);
                    continue;
                }
            };
            let Some(expected) = (bmp.pixel_width as usize)
                .checked_mul(bmp.pixel_height as usize)
                .and_then(|n| n.checked_mul(4))
            else {
                continue;
            };
            if bmp.pixel_width == 0 || bmp.pixel_height == 0 || rgba.len() != expected {
                continue;
            }
            if !self.cpu_targets.iter().any(|(m, _)| *m == mark) {
                self.cpu_targets.push((mark, draw));
            }
        }
    }

    /// Blits the prepared RGBA8 Office bitmap for `site.mark` into `site.target`.
    pub fn draw_cpu(&self, site: &mut CpuEffectSite<'_>) {
        let Some((_, draw)) = self.cpu_targets.iter().find(|(m, _)| *m == site.mark) else {
            return;
        };
        let bmp = draw.bitmap();
        let rgba = match &bmp.pixels {
            BitmapPixels::Rgba(rgba) => rgba,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            BitmapPixels::GpuPending(_) | BitmapPixels::GpuImported { .. } => return,
        };
        blit_rgba(site, rgba, bmp.pixel_width as usize, bmp.pixel_height as usize);
    }

    /// Releases `Arc` bitmap snapshots held for the current CPU frame so idle or closed documents
    /// stay owned solely by the registry.
    pub fn finish_cpu(&mut self) {
        self.cpu_targets.clear();
    }
}

#[inline(never)]
fn blit_rgba(site: &mut CpuEffectSite<'_>, rgba: &[u8], bw: usize, bh: usize) {
    let [rx, ry, rw, rh] = site.instance.rect;
    let [ox, oy] = site.origin;
    if bw == 0
        || bh == 0
        || rgba.len() != bw.saturating_mul(bh).saturating_mul(4)
        || !rx.is_finite()
        || !ry.is_finite()
        || !rw.is_finite()
        || !rh.is_finite()
        || !ox.is_finite()
        || !oy.is_finite()
        || rw <= 0.0
        || rh <= 0.0
    {
        return;
    }
    let opacity = if site.opacity.is_finite() { site.opacity.clamp(0.0, 1.0) } else { 0.0 };
    if opacity <= 0.0 {
        return;
    }
    let [sx, sy, sw, sh] = site.scissor;
    if sw == 0 || sh == 0 {
        return;
    }
    let sx1 = sx.saturating_add(sw);
    let sy1 = sy.saturating_add(sh);
    let local_x0 = rx - ox;
    let local_y0 = ry - oy;
    if local_x0 >= sx1 as f32 || local_y0 >= sy1 as f32 {
        return;
    }
    let x_start = sx.max(local_x0.floor().max(0.0) as u32);
    let y_start = sy.max(local_y0.floor().max(0.0) as u32);
    let x_end = sx1.min((local_x0 + rw).ceil().max(0.0) as u32);
    let y_end = sy1.min((local_y0 + rh).ceil().max(0.0) as u32);
    if x_start >= x_end || y_start >= y_end {
        return;
    }
    let step_x = bw as f32 / rw;
    let step_y = bh as f32 / rh;
    if !step_x.is_finite() || !step_y.is_finite() {
        return;
    }
    let exact_1to1 = local_x0.fract() == 0.0
        && local_y0.fract() == 0.0
        && local_x0.abs() < 1.0e9
        && local_y0.abs() < 1.0e9
        && rw == bw as f32
        && rh == bh as f32;
    let origin_tx = local_x0 as i64;
    let origin_ty = local_y0 as i64;
    let max_x = bw as i64 - 1;
    let max_y = bh as i64 - 1;

    for y in y_start..y_end {
        let py = oy + y as f32 + 0.5;
        let ty_i = i64::from(y).saturating_sub(origin_ty).clamp(0, max_y) as usize;
        let ty_f = (py - ry) * step_y - 0.5;
        let row_off = ty_i * bw;
        for x in x_start..x_end {
            let p = [ox + x as f32 + 0.5, py];
            let cov = site.box_coverage(p);
            if cov <= 0.0 {
                continue;
            }
            let clip = site.clip_alpha(p);
            if clip <= 0.0 {
                continue;
            }
            let mask = cov * clip * opacity;
            if exact_1to1 {
                let tx_i = i64::from(x).saturating_sub(origin_tx).clamp(0, max_x) as usize;
                let off = (row_off + tx_i) * 4;
                let a_u8 = rgba[off + 3];
                if a_u8 == 0 {
                    continue;
                }
                if a_u8 == 255 && mask >= 1.0 {
                    site.target.write_bgra(x, y, [rgba[off + 2], rgba[off + 1], rgba[off], 255]);
                    continue;
                }
                let a = f32::from(a_u8) * INV_255 * mask;
                let scale = INV_255 * a;
                site.target.blend_over_rgba(
                    x,
                    y,
                    [
                        f32::from(rgba[off]) * scale,
                        f32::from(rgba[off + 1]) * scale,
                        f32::from(rgba[off + 2]) * scale,
                        a,
                    ],
                );
            } else {
                let tx_f = (p[0] - rx) * step_x - 0.5;
                let [r, g, b, sa] = sample_bilinear(rgba, bw, bh, tx_f, ty_f);
                let a = sa * mask;
                if a <= 0.0 {
                    continue;
                }
                site.target.blend_over_rgba(x, y, [r * a, g * a, b * a, a]);
            }
        }
    }
}

#[inline]
fn sample_bilinear(rgba: &[u8], bw: usize, bh: usize, tx: f32, ty: f32) -> [f32; 4] {
    let cx = tx.clamp(0.0, (bw - 1) as f32);
    let cy = ty.clamp(0.0, (bh - 1) as f32);
    let x0 = cx as usize;
    let y0 = cy as usize;
    let x1 = (x0 + 1).min(bw - 1);
    let y1 = (y0 + 1).min(bh - 1);
    let fx = cx - x0 as f32;
    let fy = cy - y0 as f32;
    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;
    let row0 = y0 * bw;
    let row1 = y1 * bw;
    let i00 = (row0 + x0) * 4;
    let i10 = (row0 + x1) * 4;
    let i01 = (row1 + x0) * 4;
    let i11 = (row1 + x1) * 4;
    let mut out = [0.0f32; 4];
    for (c, dst) in out.iter_mut().enumerate() {
        *dst = (f32::from(rgba[i00 + c]) * w00
            + f32::from(rgba[i10 + c]) * w10
            + f32::from(rgba[i01 + c]) * w01
            + f32::from(rgba[i11 + c]) * w11)
            * INV_255;
    }
    out
}
