//! A tab keeps one frame handle for its lifetime. The socket reader and the retained Rune
//! element share it, including when a reconnect paints before the UI has read the tab list.
//!
//! On hardware/GPU Rune renderers, frames present through [`rune::NativeSurface`] (shared
//! textures on Windows/macOS/Linux or GPU-uploaded `ByteFrame` fallback). On settled pure Rune
//! CPU (`RenderTier::SoftwareCpu`), where `El::native_surface` would trigger `NeedsGpu`, BGRA
//! software frames convert premultiplied BGRA to straight sRGB RGBA8 once and stream into a
//! retained [`rune::Pixels`] handle drawn via `El::pixels_fit` with identical anchor and 1:1
//! unscaled device-pixel placement. Only one backing retains bytes at a time, and backing updates
//! synchronize with `cpu_frame_bytes` accounting under one per-surface lock.

use std::fmt;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rune::native_surface::PlaneRecycler;
use rune::{El, NativeSurface, Pixels, SurfaceFit, Waker};

pub(crate) const MODE_NATIVE: u8 = 0;
pub(crate) const MODE_UNSETTLED_CPU: u8 = 1;
pub(crate) const MODE_SETTLED_CPU: u8 = 2;

/// Maps settled `RenderTier` and current-frame CPU status to `MODE_*` (`MODE_UNSETTLED_CPU`
/// draws via `Pixels` while buffering incoming GPU frames until the tier settles).
#[inline]
pub(crate) fn surface_mode(tier: Option<rune::RenderTier>, cpu_frame: bool) -> u8 {
    match tier { Some(t) if t.is_cpu() => MODE_SETTLED_CPU, None if cpu_frame => MODE_UNSETTLED_CPU, _ => MODE_NATIVE }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CpuBacking {
    #[default]
    None,
    Native,
    Pixels,
}

#[derive(Clone, Copy, Debug, Default)]
struct CpuFrameState {
    frame_id: u64,
    next_native_id: u64,
    shm_generation: u64,
    shm_seq: u64,
    width: u32,
    height: u32,
    bytes: usize,
    backing: CpuBacking,
}

impl CpuFrameState {
    #[inline]
    fn alloc_native_id(&mut self) -> u64 {
        self.next_native_id = self.next_native_id.wrapping_add(1).max(1);
        self.next_native_id
    }

    #[inline]
    fn clear_active(&mut self) {
        let next_native_id = self.next_native_id;
        *self = Self { next_native_id, ..Self::default() };
    }

    #[inline]
    fn set_native(&mut self, frame_id: u64, shm_generation: u64, shm_seq: u64, width: u32, height: u32, bytes: usize) {
        *self = Self { frame_id, next_native_id: self.next_native_id, shm_generation, shm_seq, width, height, bytes, backing: CpuBacking::Native };
    }

    #[inline]
    fn set_pixels(&mut self, frame_id: u64, bytes: usize) {
        let next_native_id = self.next_native_id;
        *self = Self {
            frame_id,
            next_native_id,
            bytes,
            backing: CpuBacking::Pixels,
            ..Self::default()
        };
    }
}

#[cfg_attr(not(feature = "engine"), allow(dead_code))]
struct ShmDelta<'a> {
    generation: u64,
    seq: u64,
    prev_applied_seq: u64,
    full: bool,
    rects: &'a [[u32; 4]],
}

/// Per-tab surface handle wrapping [`rune::NativeSurface`] and a lazy [`rune::Pixels`] handle
/// for pure Rune CPU rendering, with per-surface synchronized tracking of the last retained CPU
/// frame `(frame_id, vec_capacity, backing_kind)`.
///
/// Storing the state per surface instance eliminates any process-global map, avoids pointer ABA
/// reuse, drops automatically on tab close, serializes `Pixels`/`NativeSurface` backing transitions
/// with `cpu_frame_bytes` accounting, and keeps `draw()` completely lock-free on the paint path.
#[derive(Clone)]
pub struct TabSurface {
    surface: NativeSurface,
    cpu_pixels: Pixels,
    backing: Arc<Mutex<CpuFrameState>>,
    cpu_pixels_mode: Arc<AtomicU8>,
    downscaled: Arc<AtomicBool>,
    waker: Arc<Mutex<Option<Waker>>>,
    luma: Arc<crate::luma::BottomLuma>,
}

impl Default for TabSurface {
    fn default() -> Self {
        Self::with_cpu_pixels_mode(Arc::new(AtomicU8::new(MODE_NATIVE)))
    }
}

impl TabSurface {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_cpu_pixels_mode(cpu_pixels_mode: Arc<AtomicU8>) -> Self {
        Self {
            surface: NativeSurface::new(),
            cpu_pixels: Pixels::new(),
            backing: Arc::new(Mutex::new(CpuFrameState::default())),
            cpu_pixels_mode,
            downscaled: Arc::new(AtomicBool::new(false)),
            waker: Arc::new(Mutex::new(None)),
            luma: Arc::default(),
        }
    }

    pub(crate) fn bind_cpu_pixels_mode(&mut self, cpu_pixels_mode: Arc<AtomicU8>) {
        self.cpu_pixels_mode = cpu_pixels_mode;
    }

    pub fn set_waker(&self, waker: Waker) {
        self.surface.set_waker(waker.clone());
        let old = self.waker.lock().unwrap_or_else(PoisonError::into_inner).replace(waker);
        drop(old);
    }

    pub fn luma(&self) -> &crate::luma::BottomLuma { &self.luma }
    pub(crate) fn wake_if_set(&self) {
        let waker = self.waker.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(w) = waker {
            w();
        }
    }

    /// True when the currently retained CPU frame was box-downscaled (by the engine to stay under
    /// the wire cap or by the host to fit `rune::image::pixels::max_side()`), so presentation
    /// must fill the full viewport box rather than drawing 1:1 unscaled.
    pub fn is_downscaled(&self) -> bool {
        self.downscaled.load(Ordering::Acquire)
    }

    /// Clears both the GPU/native surface and any retained CPU `Pixels` frame atomically with
    /// `cpu_frame_bytes` accounting.
    pub fn clear(&self) {
        let wake_needed = {
            let mut state = self.backing.lock().unwrap_or_else(PoisonError::into_inner);
            self.surface.clear();
            if self.cpu_pixels.size() != (0, 0) {
                self.cpu_pixels.set(0, 0, Vec::new());
            }
            state.clear_active();
            self.downscaled.swap(false, Ordering::AcqRel)
        };
        if wake_needed {
            self.wake_if_set();
        }
    }

    /// Releases retained CPU frame storage (`ByteFrame` on `NativeSurface` or `Pixels` RGBA)
    /// without disturbing GPU-backed shared textures (`SharedTexture`, `IOSurface`, `dmabuf`).
    /// Returns `true` when a retained CPU frame buffer was cleared.
    pub fn release_cpu_frame(&self) -> bool {
        let (released, wake_needed) = {
            let mut state = self.backing.lock().unwrap_or_else(PoisonError::into_inner);
            let had_cpu = match state.backing {
                CpuBacking::Native => {
                    let matches = state.frame_id != 0
                        && self
                            .surface
                            .latest()
                            .is_some_and(|latest| latest.id == state.frame_id);
                    if matches {
                        self.surface.clear();
                    }
                    matches
                }
                CpuBacking::Pixels => {
                    let had = self.cpu_pixels.size() != (0, 0);
                    if had {
                        self.cpu_pixels.set(0, 0, Vec::new());
                    }
                    had
                }
                CpuBacking::None => return false,
            };
            state.clear_active();
            let wake = self.downscaled.swap(false, Ordering::AcqRel);
            (had_cpu, wake)
        };
        if wake_needed {
            self.wake_if_set();
        }
        released
    }

    /// Releases (or promotes) the inactive frame backing when switching between `Pixels` and
    /// `NativeSurface`, updating backing storage and `cpu_frame_bytes` atomically. Leaving
    /// `Pixels` with an empty `NativeSurface` promotes the retained frame to `ByteFrame` so a
    /// static CPU-delivered page stays visible without waiting on a memo rebuild or new frame.
    pub(crate) fn clear_inactive_backing(&self, cpu_pixels_active: bool) {
        let wake_needed = {
            let mut state = self.backing.lock().unwrap_or_else(PoisonError::into_inner);
            if cpu_pixels_active {
                self.surface.clear();
                if state.backing == CpuBacking::Native { state.clear_active(); self.downscaled.swap(false, Ordering::AcqRel) } else { false }
            } else {
                let mut promoted = false;
                if self.cpu_pixels.size() != (0, 0) {
                    promoted = state.backing == CpuBacking::Pixels
                        && self.surface.latest().is_none()
                        && self.cpu_pixels.with_rgba(|w, h, rgba| (w, h, rgba.to_vec()))
                            .is_some_and(|(w, h, rgba)| self.push_native_rgba(&mut state, w, h, rgba));
                    if !promoted {
                        self.cpu_pixels.set(0, 0, Vec::new());
                    }
                }
                if !promoted && state.backing == CpuBacking::Pixels { state.clear_active(); self.downscaled.swap(false, Ordering::AcqRel) } else { false }
            }
        };
        if wake_needed {
            self.wake_if_set();
        }
    }

    /// Swaps straight-alpha RGBA8 to BGRA8 in place and publishes it to `NativeSurface`
    /// (preserving straight alpha; `native_surface/video.wgsl` premultiplies during sampling).
    fn push_native_rgba(&self, state: &mut CpuFrameState, width: u32, height: u32, mut rgba: Vec<u8>) -> bool {
        use rune::native_surface::{ByteFrame, ColorInfo, Format};
        for px in rgba.chunks_exact_mut(4) { px.swap(0, 2); }
        let (cap, id) = (rgba.capacity(), state.alloc_native_id());
        let frame = ByteFrame { width, height, format: Format::Bgra, color: ColorInfo::default(), planes: [rgba, Vec::new()] };
        if self.surface.push_bytes(frame, id).is_err() { return false; }
        if self.cpu_pixels.size() != (0, 0) { self.cpu_pixels.set(0, 0, Vec::new()); }
        state.set_native(id, 0, 0, width, height, cap);
        true
    }

    /// Returns `true` unless settled on `RenderTier::SoftwareCpu`, allowing callers to buffer
    /// incoming GPU frames into `NativeSurface` while `RenderTier` is still unsettled (`None`).
    #[cfg(feature = "engine")]
    pub(crate) fn allows_gpu_frame(&self) -> bool {
        self.cpu_pixels_mode.load(Ordering::Acquire) != MODE_SETTLED_CPU
    }

    /// Returns `true` when this surface presents via `rune::Pixels` (settled or unsettled CPU).
    pub(crate) fn is_cpu_pixels_mode(&self) -> bool {
        self.cpu_pixels_mode.load(Ordering::Acquire) != MODE_NATIVE
    }

    /// Runs a fallible GPU frame push into the underlying `NativeSurface` while serialized against
    /// CPU backing transitions and `cpu_frame_bytes` accounting.
    ///
    /// Re-checks `allows_gpu_frame()` under the backing lock before pushing, and drops any
    /// retained CPU `Pixels` buffer, `cpu_frame_bytes`, and `downscaled` flag ONLY after `push`
    /// succeeds so a failed push never leaves retained CPU bytes counted as `0`.
    #[cfg(feature = "engine")]
    pub(crate) fn push_gpu_frame<E>(
        &self,
        push: impl FnOnce(&NativeSurface) -> Result<(), E>,
    ) -> Result<bool, E> {
        let wake_needed = {
            let mut state = self.backing.lock().unwrap_or_else(PoisonError::into_inner);
            if !self.allows_gpu_frame() {
                return Ok(false);
            }
            push(&self.surface)?;
            if self.cpu_pixels.size() != (0, 0) {
                self.cpu_pixels.set(0, 0, Vec::new());
            }
            state.clear_active();
            self.downscaled.swap(false, Ordering::AcqRel)
        };
        if wake_needed {
            self.wake_if_set();
        }
        Ok(true)
    }

    /// Draws this tab's latest frame onto `page`, choosing retained `Pixels` on pure Rune CPU
    /// (avoiding `NeedsGpu::NativeSurface`) and `NativeSurface` on GPU renderers.
    ///
    /// Downscaled CPU frames use `SurfaceFit::Stretch` (paired with `surface_unscaled(false)`)
    /// so reduced pixels fill the full viewport box 1:1 with pointer hit targets; full-resolution
    /// frames keep `SurfaceFit::Fill` (paired with `surface_unscaled(true)`).
    pub fn draw(&self, page: El) -> El {
        let fit = if self.is_downscaled() { SurfaceFit::Stretch } else { SurfaceFit::Fill };
        if self.is_cpu_pixels_mode() {
            page.pixels_fit(&self.cpu_pixels, fit)
        } else {
            page.native_surface(&self.surface, fit)
        }
    }

    /// Retained CPU frame heap capacity (`ByteFrame` or `Pixels` RGBA) when the surface's current
    /// latest frame is a software-fallback frame; returns `0` for GPU-backed surfaces
    /// (`SharedTexture`, `IOSurface`, `dmabuf`) and cleared surfaces.
    pub(crate) fn cpu_frame_bytes(&self) -> usize {
        let state = self.backing.lock().unwrap_or_else(PoisonError::into_inner);
        match state.backing {
            CpuBacking::Native => {
                let Some(latest) = self.surface.latest() else {
                    return 0;
                };
                if state.frame_id != 0 && state.frame_id == latest.id {
                    state.bytes
                } else {
                    0
                }
            }
            CpuBacking::Pixels => {
                if self.cpu_pixels.size() == (0, 0) {
                    0
                } else {
                    state.bytes
                }
            }
            CpuBacking::None => 0,
        }
    }
}

impl Deref for TabSurface {
    type Target = NativeSurface;

    fn deref(&self) -> &Self::Target {
        &self.surface
    }
}

impl fmt::Debug for TabSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.surface.fmt(f)
    }
}

/// Converts top-down premultiplied sRGB BGRA8 (CEF `OnPaint`) to straight-alpha sRGB RGBA8
/// (Rune `Pixels::set`) in place in one pass.
#[cfg_attr(not(feature = "engine"), allow(dead_code))]
pub(crate) fn bgra_premul_to_straight_rgba_in_place(buf: &mut [u8]) {
    // Q16 reciprocal table: `((c * RECIP[a] + (1 << 15)) >> 16).min(255)` is bit-exact with
    // `((c * 255 + (a >> 1)) / a).min(255)` for all `c` in `0..=255`, `a` in `1..=255`.
    // Peak intermediate is `255 * (255 << 16) + (1 << 15) = 4_261_511_168 <= u32::MAX`.
    const RECIP: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut a = 1u32;
        while a < 256 {
            table[a as usize] = (255u32 << 16).div_ceil(a);
            a += 1;
        }
        table
    };

    for px in buf.chunks_exact_mut(4) {
        let a = px[3];
        if a == 255 {
            px.swap(0, 2);
        } else if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else {
            let b = px[0];
            let g = px[1];
            let r = px[2];
            let recip = RECIP[usize::from(a)];
            px[0] = ((u32::from(r) * recip + (1 << 15)) >> 16).min(255) as u8;
            px[1] = ((u32::from(g) * recip + (1 << 15)) >> 16).min(255) as u8;
            px[2] = ((u32::from(b) * recip + (1 << 15)) >> 16).min(255) as u8;
        }
    }
}

/// Computes aspect-preserving dimensions inside `limit × limit` (`1 <= out <= limit`).
fn fit_within_max_side(width: u32, height: u32, limit: u32) -> (u32, u32) {
    if width <= limit && height <= limit {
        return (width, height);
    }
    let (w, h, lim) = (u64::from(width), u64::from(height), u64::from(limit));
    if w >= h {
        let out_h = ((h * lim + (w / 2)) / w).clamp(1, lim) as u32;
        (limit, out_h)
    } else {
        let out_w = ((w * lim + (h / 2)) / h).clamp(1, lim) as u32;
        (out_w, limit)
    }
}

/// Downscales a tightly packed `src_w × src_h` BGRA frame into `dst_w × dst_h` (`<= max_side()`)
/// via integer box sampling so oversized software OSR frames (e.g. 4K HiDPI viewports) present
/// the full page cleanly instead of silently cropping to the top-left corner.
///
/// Note: C5.1 still carries `CpuFrame` over base64 NDJSON (bounded by the 32 MiB socket line cap
/// in `transport/line.rs`, with the engine downscaling >23 MiB raw 4K payloads before encoding);
/// C5.2 replaces base64 `CpuFrame` transport with shared-memory (SHM) rings so full-resolution
/// >32 MiB 4K payloads transfer zero-copy while this helper remains the client `max_side()` bound.
fn downscale_bgra(bgra: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (src_w as usize, src_h as usize, dst_w as usize, dst_h as usize);
    let mut out = vec![0u8; dw.saturating_mul(dh).saturating_mul(4)];
    let x_ranges: Vec<(usize, usize)> = (0..dw)
        .map(|dx| {
            let x0 = ((dx as u64) * u64::from(src_w) / u64::from(dst_w)) as usize;
            let x1 = (((dx as u64 + 1) * u64::from(src_w)).div_ceil(u64::from(dst_w)) as usize)
                .clamp(x0 + 1, sw);
            (x0, x1)
        })
        .collect();
    for dy in 0..dh {
        let y0 = ((dy as u64) * u64::from(src_h) / u64::from(dst_h)) as usize;
        let y1 = (((dy as u64 + 1) * u64::from(src_h)).div_ceil(u64::from(dst_h)) as usize)
            .clamp(y0 + 1, sh);
        let dst_row = &mut out[dy * dw * 4..(dy + 1) * dw * 4];
        for (dx, &(x0, x1)) in x_ranges.iter().enumerate() {
            let (mut b, mut g, mut r, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in y0..y1 {
                let row_off = sy * sw * 4;
                for sx in x0..x1 {
                    let off = row_off + sx * 4;
                    b += u64::from(bgra[off]);
                    g += u64::from(bgra[off + 1]);
                    r += u64::from(bgra[off + 2]);
                    a += u64::from(bgra[off + 3]);
                    n += 1;
                }
            }
            let half = n / 2;
            let dst_off = dx * 4;
            dst_row[dst_off] = ((b + half) / n) as u8;
            dst_row[dst_off + 1] = ((g + half) / n) as u8;
            dst_row[dst_off + 2] = ((r + half) / n) as u8;
            dst_row[dst_off + 3] = ((a + half) / n) as u8;
        }
    }
    out
}

fn prepare_pixels_rgba(width: u32, height: u32, bgra: Vec<u8>) -> (u32, u32, Vec<u8>, bool) {
    let limit = rune::image::pixels::max_side().max(1);
    let (out_w, out_h, mut rgba, downscaled) = if width <= limit && height <= limit {
        (width, height, bgra, false)
    } else {
        let (dw, dh) = fit_within_max_side(width, height, limit);
        (dw, dh, downscale_bgra(&bgra, width, height, dw, dh), true)
    };
    bgra_premul_to_straight_rgba_in_place(&mut rgba);
    (out_w, out_h, rgba, downscaled)
}

#[allow(clippy::too_many_arguments)]
fn publish_cpu_frame(
    surface: &TabSurface,
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    frame_id: u64,
    wire_downscaled: bool,
    shm_delta: Option<ShmDelta<'_>>,
    recycler: Option<Arc<dyn PlaneRecycler>>,
) -> bool {
    let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
    if width == 0 || height == 0 || bgra.len() != expected {
        return false;
    }
    if surface.is_cpu_pixels_mode() {
        let (out_w, out_h, rgba, pixels_downscaled) = prepare_pixels_rgba(width, height, bgra);
        let cap = rgba.capacity();
        let next_downscaled = wire_downscaled || pixels_downscaled;
        let (wake_needed, accepted) = {
            let mut state = surface.backing.lock().unwrap_or_else(PoisonError::into_inner);
            if !surface.is_cpu_pixels_mode() {
                let can_push = surface.surface.latest().is_none() || state.backing == CpuBacking::Native;
                if can_push && surface.push_native_rgba(&mut state, out_w, out_h, rgba) {
                    (surface.downscaled.swap(next_downscaled, Ordering::AcqRel) != next_downscaled, true)
                } else {
                    (false, false)
                }
            } else {
                if state.backing != CpuBacking::Pixels {
                    surface.surface.clear();
                }
                surface.cpu_pixels.set(out_w, out_h, rgba);
                state.set_pixels(frame_id, cap);
                (surface.downscaled.swap(next_downscaled, Ordering::AcqRel) != next_downscaled, true)
            }
        };
        if wake_needed {
            surface.wake_if_set();
        }
        return accepted;
    }
    use rune::native_surface::{ByteFrame, ByteFrameDelta, ColorInfo, Format, StridedByteFrame};
    let cap = bgra.capacity();
    let frame = ByteFrame { width, height, format: Format::Bgra, color: ColorInfo::default(), planes: [bgra, Vec::new()] };
    let (wake_needed, accepted) = {
        let mut state = surface.backing.lock().unwrap_or_else(PoisonError::into_inner);
        if surface.is_cpu_pixels_mode() {
            let [raw, _] = frame.planes;
            let (out_w, out_h, rgba, pixels_downscaled) = prepare_pixels_rgba(width, height, raw);
            let rgba_cap = rgba.capacity();
            let next_downscaled = wire_downscaled || pixels_downscaled;
            if state.backing != CpuBacking::Pixels {
                surface.surface.clear();
            }
            surface.cpu_pixels.set(out_w, out_h, rgba);
            state.set_pixels(frame_id, rgba_cap);
            (surface.downscaled.swap(next_downscaled, Ordering::AcqRel) != next_downscaled, true)
        } else {
            let native_id = state.alloc_native_id();
            let delta = if let Some(ref d) = shm_delta
                && !d.full
                && !wire_downscaled
                && !d.rects.is_empty()
                && state.backing == CpuBacking::Native
                && state.frame_id != 0
                && state.shm_generation == d.generation
                && state.shm_seq == d.prev_applied_seq
                && state.width == width
                && state.height == height
            {
                Some(ByteFrameDelta::new(state.frame_id, d.rects))
            } else {
                None
            };
            let push_res = match (delta, recycler) {
                (Some(delta), Some(recycler)) => {
                    let stride = (width as usize).saturating_mul(4);
                    let strided = StridedByteFrame::new(frame, stride).with_delta(delta);
                    surface.surface.push_strided_bytes_with_recycler(strided, native_id, recycler)
                }
                (Some(delta), None) => surface.surface.push_bytes_with_delta(frame, delta, native_id),
                (None, Some(recycler)) => surface.surface.push_bytes_with_recycler(frame, native_id, recycler),
                (None, None) => surface.surface.push_bytes(frame, native_id),
            };
            if push_res.is_ok() {
                if surface.cpu_pixels.size() != (0, 0) {
                    surface.cpu_pixels.set(0, 0, Vec::new());
                }
                let (shm_generation, shm_seq) = shm_delta.map_or((0, 0), |d| (d.generation, d.seq));
                state.set_native(native_id, shm_generation, shm_seq, width, height, cap);
                (surface.downscaled.swap(wire_downscaled, Ordering::AcqRel) != wire_downscaled, true)
            } else {
                (false, false)
            }
        }
    };
    if wake_needed {
        surface.wake_if_set();
    }
    accepted
}

pub(crate) fn preview_with_mode(cpu_pixels_mode: Arc<AtomicU8>) -> TabSurface {
    let surface = TabSurface::with_cpu_pixels_mode(cpu_pixels_mode);
    if surface.is_cpu_pixels_mode() {
        // `rune::native_surface::synthetic` emits NV12; build a compact opaque BGRA frame for pure-CPU `Pixels`.
        const W: u32 = 640;
        const H: u32 = 360;
        let mut bgra = vec![0u8; (W as usize) * (H as usize) * 4];
        for (y, row) in bgra.chunks_exact_mut((W as usize) * 4).enumerate() {
            let luma = (24 + (y * 180) / (H as usize)) as u8;
            for px in row.chunks_exact_mut(4) {
                px[0] = luma;
                px[1] = luma;
                px[2] = luma;
                px[3] = 255;
            }
        }
        publish_cpu_frame(&surface, W, H, bgra, 1, false, None, None);
    } else {
        let frame = rune::native_surface::synthetic(640, 360, 0);
        let cap = frame.planes[0].capacity().saturating_add(frame.planes[1].capacity());
        let mut state = surface.backing.lock().unwrap_or_else(PoisonError::into_inner);
        let native_id = state.alloc_native_id();
        if surface.surface.push_bytes(frame, native_id).is_ok() {
            state.set_native(native_id, 0, 0, 640, 360, cap);
        }
    }
    surface
}

pub(crate) fn wake_window(surface: &TabSurface, waker: &Waker) {
    surface.set_waker(waker.clone());
}

pub(crate) fn draw(page: El, surface: &TabSurface) -> El {
    surface.draw(page)
}

#[cfg(feature = "engine")]
pub(crate) fn push_bgra(
    surface: &TabSurface,
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    frame_id: u64,
    downscaled: bool,
    recycler: Option<Arc<dyn PlaneRecycler>>,
) -> bool {
    publish_cpu_frame(surface, width, height, bgra, frame_id, downscaled, None, recycler)
}

/// Publishes an owned software-fallback BGRA8 SHM frame by move without cloning, returning its
/// plane buffer to `recycler` once Rune finishes with the frame, and attaching
/// [`rune::native_surface::ByteFrameDelta`] sub-rectangle upload metadata (`rune#6533`) whenever
/// the frame continues the active SHM generation and `prev_applied_seq` at matching dimensions.
#[cfg(feature = "engine")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_shm_bgra(
    surface: &TabSurface,
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    recycler: Arc<dyn PlaneRecycler>,
    rects: &[[u32; 4]],
    generation: u64,
    seq: u64,
    prev_applied_seq: u64,
    full: bool,
) -> bool {
    publish_cpu_frame(
        surface,
        width,
        height,
        bgra,
        seq,
        false,
        Some(ShmDelta { generation, seq, prev_applied_seq, full, rects }),
        Some(recycler),
    )
}

/// True when `(width, height)` exceeds `rune::image::pixels::max_side()` and must be
/// box-downscaled in premultiplied BGRA space before unpremultiplying to straight RGBA.
#[cfg(feature = "engine")]
pub(crate) fn needs_pixels_downscale(width: u32, height: u32) -> bool {
    let limit = rune::image::pixels::max_side().max(1);
    width > limit || height > limit
}

/// Box-downscales a straight-alpha RGBA8 buffer by weighting RGB by alpha (premultiplied box
/// filter) before unpremultiplying so semi-transparent edges have zero dark alpha fringes.
#[cfg(feature = "engine")]
fn downscale_straight_rgba(rgba: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (src_w as usize, src_h as usize, dst_w as usize, dst_h as usize);
    let mut out = vec![0u8; dw.saturating_mul(dh).saturating_mul(4)];
    let x_ranges: Vec<(usize, usize)> = (0..dw)
        .map(|dx| {
            let x0 = ((dx as u64) * u64::from(src_w) / u64::from(dst_w)) as usize;
            let x1 = (((dx as u64 + 1) * u64::from(src_w)).div_ceil(u64::from(dst_w)) as usize)
                .clamp(x0 + 1, sw);
            (x0, x1)
        })
        .collect();
    for dy in 0..dh {
        let y0 = ((dy as u64) * u64::from(src_h) / u64::from(dst_h)) as usize;
        let y1 = (((dy as u64 + 1) * u64::from(src_h)).div_ceil(u64::from(dst_h)) as usize)
            .clamp(y0 + 1, sh);
        let dst_row = &mut out[dy * dw * 4..(dy + 1) * dw * 4];
        for (dx, &(x0, x1)) in x_ranges.iter().enumerate() {
            let (mut r_sum, mut g_sum, mut b_sum, mut a_sum, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in y0..y1 {
                let row_off = sy * sw * 4;
                for sx in x0..x1 {
                    let off = row_off + sx * 4;
                    let a = u64::from(rgba[off + 3]);
                    r_sum += u64::from(rgba[off]) * a;
                    g_sum += u64::from(rgba[off + 1]) * a;
                    b_sum += u64::from(rgba[off + 2]) * a;
                    a_sum += a;
                    n += 1;
                }
            }
            let dst_off = dx * 4;
            if a_sum == 0 {
                dst_row[dst_off..dst_off + 4].fill(0);
            } else {
                let half_a = a_sum / 2;
                dst_row[dst_off] = ((r_sum + half_a) / a_sum).min(255) as u8;
                dst_row[dst_off + 1] = ((g_sum + half_a) / a_sum).min(255) as u8;
                dst_row[dst_off + 2] = ((b_sum + half_a) / a_sum).min(255) as u8;
                dst_row[dst_off + 3] = ((a_sum + n / 2) / n).min(255) as u8;
            }
        }
    }
    out
}

/// Box-downscales a premultiplied BGRA8 SHM staging frame within `rune::image::pixels::max_side()`
/// BEFORE unpremultiplying to straight-alpha RGBA8, eliminating alpha fringes on semi-transparent
/// pixels without cloning the oversized source buffer.
#[cfg(feature = "engine")]
pub(crate) fn push_shm_premul_bgra_downscaled(
    surface: &TabSurface,
    width: u32,
    height: u32,
    bgra: &[u8],
    frame_id: u64,
) -> bool {
    let Some(expected) = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)) else {
        return false;
    };
    if width == 0 || height == 0 || bgra.len() != expected {
        return false;
    }
    let limit = rune::image::pixels::max_side().max(1);
    let (out_w, out_h) = fit_within_max_side(width, height, limit);
    let downscaled = out_w != width || out_h != height;
    let mut rgba = if downscaled {
        downscale_bgra(bgra, width, height, out_w, out_h)
    } else {
        bgra.to_vec()
    };
    bgra_premul_to_straight_rgba_in_place(&mut rgba);
    let cap = rgba.capacity();
    let wake_needed = {
        let mut state = surface.backing.lock().unwrap_or_else(PoisonError::into_inner);
        if !surface.is_cpu_pixels_mode() {
            return false;
        }
        if state.backing != CpuBacking::Pixels {
            surface.surface.clear();
        }
        surface.cpu_pixels.set(out_w, out_h, rgba);
        state.set_pixels(frame_id, cap);
        surface.downscaled.swap(downscaled, Ordering::AcqRel) != downscaled
    };
    if wake_needed {
        surface.wake_if_set();
    }
    true
}

/// Publishes a full straight-alpha sRGB RGBA8 frame and clipped `[x, y, w, h]` dirty rectangles
/// into `surface.cpu_pixels` via [`rune::Pixels::update_rects`], clearing any inactive
/// `NativeSurface` backing so software mode never retains dual CPU+GPU full frames.
#[cfg(feature = "engine")]
pub(crate) fn push_shm_rgba(
    surface: &TabSurface,
    width: u32,
    height: u32,
    rgba: &[u8],
    rects: &[[u32; 4]],
    frame_id: u64,
    full: bool,
) -> bool {
    let Some(expected) = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)) else {
        return false;
    };
    if width == 0 || height == 0 || rgba.len() != expected {
        return false;
    }
    let limit = rune::image::pixels::max_side().max(1);
    let (downscaled_buf, out_w, out_h, downscaled) = if width <= limit && height <= limit {
        (None, width, height, false)
    } else {
        let (dw, dh) = fit_within_max_side(width, height, limit);
        (Some(downscale_straight_rgba(rgba, width, height, dw, dh)), dw, dh, true)
    };
    let full_rect = [[0, 0, out_w, out_h]];
    let wake_needed = {
        let mut state = surface.backing.lock().unwrap_or_else(PoisonError::into_inner);
        if !surface.is_cpu_pixels_mode() {
            return false;
        }
        if state.backing != CpuBacking::Pixels {
            surface.surface.clear();
        }
        let retained_bytes = if let Some(scaled) = downscaled_buf {
            let cap = scaled.capacity();
            surface.cpu_pixels.set(out_w, out_h, scaled);
            cap
        } else if full {
            surface.cpu_pixels.update_rects(out_w, out_h, rgba, &full_rect);
            expected
        } else {
            surface.cpu_pixels.update_rects(out_w, out_h, rgba, rects);
            expected
        };
        state.set_pixels(frame_id, retained_bytes);
        surface.downscaled.swap(downscaled, Ordering::AcqRel) != downscaled
    };
    if wake_needed {
        surface.wake_if_set();
    }
    true
}
