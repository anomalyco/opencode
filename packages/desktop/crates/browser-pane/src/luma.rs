//! Lock-free bottom-band luminance sampler for Focus Mode's adaptive floating HUD.
//!
//! Sampling is opt-in per [`crate::TabSurface`]: disabled tabs perform a single relaxed atomic
//! load per frame and zero pixel reads or `IOSurfaceLock` calls. When enabled, a 128-tap sorted
//! Roberts R2 sequence reads even-aligned `1×2` horizontal pixel pairs (256 encoded sRGB Rec. 709
//! pixels, or 128 when `width == 1`) across the centered bottom composer band (sized from
//! `scale_bits` when set, else percentage bounds). The quantized byte is packed into one
//! [`AtomicU32`] together with a 22-bit wrapping generation and an `ENABLED` flag (bit 31) so the
//! UI thread reads fresh samples without locks or `Tracked` invalidations and concurrent
//! `set_enabled(false)` calls cannot race with `store()`.

#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

const ENABLED: u32 = 1 << 31;
const VALID: u32 = 1 << 8;
const GEN_MASK: u32 = 0x003f_ffff;

/// 128-point Martin Roberts R2 quasi-random sequence (`g = 1.324717957244746`, `i = 0..128`),
/// quantized to `[0, 65535]` and sorted ascending by `(v, u)` so `IOSurface` reads stream
/// monotonically downward for TLB and prefetcher locality.
#[rustfmt::skip]
const R2_128: [(u16, u16); 128] = [
    (62897, 205), (44275, 933), (38998, 1344), (25654, 1662), (20377, 2073), (7032, 2391), (1755, 2801), (53946, 3119),
    (48669, 3530), (35325, 3848), (30048, 4259), (16703, 4577), (11426, 4987), (58341, 5716), (39719, 6444), (21097, 7173),
    (2476, 7902), (49390, 8630), (30768, 9359), (12147, 10088), (6870, 10498), (59061, 10816), (53784, 11227), (40439, 11545),
    (35162, 11955), (21818, 12273), (16541, 12684), (3196, 13002), (63455, 13413), (50110, 13731), (44833, 14141), (26212, 14870),
    (7590, 15598), (54505, 16327), (35883, 17056), (17261, 17784), (64176, 18513), (45554, 19242), (40277, 19652), (26932, 19970),
    (21655, 20381), (8311, 20699), (3034, 21109), (55225, 21428), (49948, 21838), (36603, 22156), (31326, 22567), (17982, 22885),
    (12705, 23295), (59619, 24024), (40998, 24753), (22376, 25481), (3754, 26210), (50669, 26938), (32047, 27667), (13425, 28396),
    (60340, 29124), (55063, 29535), (41718, 29853), (36441, 30264), (23096, 30582), (17819, 30992), (4475, 31310), (64734, 31721),
    (51389, 32039), (46112, 32449), (32768, 32768), (27490, 33178), (8869, 33907), (55783, 34635), (37162, 35364), (18540, 36093),
    (65454, 36821), (46833, 37550), (28211, 38278), (22934, 38689), (9589, 39007), (4312, 39418), (56504, 39736), (51227, 40146),
    (37882, 40464), (32605, 40875), (19260, 41193), (13983, 41604), (639, 41922), (60898, 42332), (42276, 43061), (23655, 43789),
    (5033, 44518), (51947, 45247), (33326, 45975), (14704, 46704), (61618, 47433), (56341, 47843), (42997, 48161), (37720, 48572),
    (24375, 48890), (19098, 49300), (5753, 49618), (476, 50029), (52668, 50347), (47391, 50758), (34046, 51076), (28769, 51486),
    (10148, 52215), (57062, 52944), (38440, 53672), (19819, 54401), (1197, 55129), (48111, 55858), (29490, 56587), (24213, 56997),
    (10868, 57315), (5591, 57726), (57782, 58044), (52505, 58455), (39161, 58773), (33884, 59183), (20539, 59501), (15262, 59912),
    (1917, 60230), (62176, 60640), (43555, 61369), (24933, 62098), (6312, 62826), (53226, 63555), (34604, 64284), (15983, 65012),
];

#[cfg(target_os = "macos")]
const K_IOSURFACE_LOCK_READ_ONLY: u32 = 1;
#[cfg(target_os = "macos")]
const BGRA_PIXEL_FORMAT: u32 = 0x4247_5241;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceGetWidth(buffer: *const c_void) -> usize;
    fn IOSurfaceGetHeight(buffer: *const c_void) -> usize;
    fn IOSurfaceGetBytesPerElement(buffer: *const c_void) -> usize;
    fn IOSurfaceGetBytesPerRow(buffer: *const c_void) -> usize;
    fn IOSurfaceGetAllocSize(buffer: *const c_void) -> usize;
    fn IOSurfaceGetPixelFormat(buffer: *const c_void) -> u32;
    fn IOSurfaceGetPlaneCount(buffer: *const c_void) -> usize;
    fn IOSurfaceLock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(buffer: *mut c_void) -> *mut c_void;
}

#[cfg(target_os = "macos")]
struct IoSurfaceReadGuard(*mut c_void);

#[cfg(target_os = "macos")]
impl Drop for IoSurfaceReadGuard {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.0` was successfully locked read-only by `IOSurfaceLock` and stays live
        // until the enclosing `sample_iosurface` call returns.
        let _status = unsafe { IOSurfaceUnlock(self.0, K_IOSURFACE_LOCK_READ_ONLY, std::ptr::null_mut()) };
    }
}

/// Per-tab atomic holder for real-pixel bottom-band luminance, display scale, and a monotonic
/// scroll counter.
#[derive(Default)]
pub struct BottomLuma {
    packed: AtomicU32,
    scale_bits: AtomicU32,
    scroll_seq: AtomicU64,
}

impl BottomLuma {
    /// Sets the view's device-pixel-per-point scale used to size the centered bottom composer band.
    /// Non-finite or non-positive values clear it to `0` (falling back to percentage bounds).
    #[inline]
    pub fn set_scale(&self, scale: f32) {
        let bits = if scale.is_finite() && scale > 0.0 { scale.to_bits() } else { 0 };
        self.scale_bits.store(bits, Ordering::Relaxed);
    }

    #[inline]
    fn scale(&self) -> f32 {
        f32::from_bits(self.scale_bits.load(Ordering::Relaxed))
    }
    /// Enables or disables sampling for this tab. Disabling atomically clears `ENABLED` and any
    /// stored sample so concurrent `store()` calls are ignored and stale readings are never reused.
    /// Enabling transitions `0 -> ENABLED` (with `VALID = 0`) and is a no-op if already enabled.
    pub fn set_enabled(&self, on: bool) {
        if on {
            self.packed
                .try_update(Ordering::AcqRel, Ordering::Acquire, |prev| {
                    (prev & ENABLED == 0).then_some(ENABLED)
                })
                .ok();
        } else {
            self.packed.store(0, Ordering::Release);
        }
    }

    /// Returns whether real-pixel bottom-band luminance sampling is currently enabled.
    #[inline]
    pub fn is_enabled(&self) -> bool {
        (self.packed.load(Ordering::Relaxed) & ENABLED) != 0
    }

    /// Records a forwarded wheel or scroll-key input without mutating `Tracked` host state.
    #[inline]
    pub fn note_scroll(&self) {
        self.scroll_seq.fetch_add(1, Ordering::Relaxed);
    }

    /// Returns the monotonic scroll-input sequence counter for this tab.
    #[inline]
    pub fn scroll_seq(&self) -> u64 {
        self.scroll_seq.load(Ordering::Relaxed)
    }

    /// Reads the latest valid `(generation, luma)` sample (`luma` in `0.0..=1.0`), if enabled and valid.
    pub fn read(&self) -> Option<(u32, f32)> {
        let v = self.packed.load(Ordering::Acquire);
        if (v & (ENABLED | VALID)) != (ENABLED | VALID) {
            return None;
        }
        Some(((v >> 9) & GEN_MASK, (v & 0xff) as f32 / 255.0))
    }

    /// Atomically stores `luma` (clamped to `0.0..=1.0`) when enabled and either previously invalid
    /// or at least `4/255` away from the last published byte, advancing the 22-bit wrapping
    /// generation. Smaller deltas leave `packed` untouched so drift stays bounded to `<= 3/255`
    /// with zero noise-only generation bumps. Atomically ignores disabled or non-finite calls.
    /// Returns `true` whenever a new sample was published and the UI should wake.
    pub fn store(&self, luma: f32) -> bool {
        if !luma.is_finite() {
            return false;
        }
        let byte = (luma.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.packed
            .try_update(Ordering::AcqRel, Ordering::Acquire, |prev| {
                if (prev & ENABLED) == 0 {
                    return None;
                }
                if (prev & VALID) != 0 && byte.abs_diff((prev & 0xff) as u8) < 4 {
                    return None;
                }
                let next_gen = (prev >> 9).wrapping_add(1) & GEN_MASK;
                Some(ENABLED | (next_gen << 9) | VALID | u32::from(byte))
            })
            .is_ok()
    }

    /// Measures a BGRA8 buffer without storing yet (for paths that move the owned `Vec<u8>` into a
    /// fallible frame push before committing the reading via [`Self::store`]).
    #[cfg(feature = "engine")]
    pub(crate) fn measure_bgra(
        &self,
        bytes: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        premul: bool,
    ) -> Option<f32> {
        self.is_enabled()
            .then(|| compute_luma(bytes, width, height, stride, true, premul, self.scale()))
            .flatten()
    }

    /// Samples a BGRA8 pixel buffer when enabled and stores the resulting luminance.
    /// Returns `true` if a new sample was published (shifted enough to wake the UI).
    pub fn sample_bgra(
        &self,
        bytes: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        premul: bool,
    ) -> bool {
        if !self.is_enabled() {
            return false;
        }
        compute_luma(bytes, width, height, stride, true, premul, self.scale())
            .is_some_and(|l| self.store(l))
    }

    /// Samples an RGBA8 pixel buffer when enabled and stores the resulting luminance.
    /// Returns `true` if a new sample was published (shifted enough to wake the UI).
    pub fn sample_rgba(
        &self,
        bytes: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        premul: bool,
    ) -> bool {
        if !self.is_enabled() {
            return false;
        }
        compute_luma(bytes, width, height, stride, false, premul, self.scale())
            .is_some_and(|l| self.store(l))
    }

    /// Samples a macOS premultiplied 32-bit BGRA `IOSurface` under a read-only lock when enabled.
    /// Returns `true` if a new sample was published (shifted enough to wake the UI).
    ///
    /// # Safety
    /// If `surface` is non-null, the caller must guarantee it is a live `IOSurfaceRef` retained
    /// for the entire duration of this call.
    #[cfg(target_os = "macos")]
    #[allow(unsafe_code)]
    pub unsafe fn sample_iosurface(&self, surface: *mut c_void) -> bool {
        if !self.is_enabled() || surface.is_null() {
            return false;
        }
        // SAFETY: `surface` is non-null and guaranteed live by caller; read-only lock takes a
        // nullable seed output pointer.
        if unsafe { IOSurfaceLock(surface, K_IOSURFACE_LOCK_READ_ONLY, std::ptr::null_mut()) } != 0 {
            return false;
        }
        let guard = IoSurfaceReadGuard(surface);
        let raw_const = surface.cast_const();
        // SAFETY: `surface` is a live, read-locked `IOSurfaceRef`.
        let (plane_count, bpe, pixel_format, w, h, bpr, alloc_size, base) = unsafe {
            (
                IOSurfaceGetPlaneCount(raw_const),
                IOSurfaceGetBytesPerElement(raw_const),
                IOSurfaceGetPixelFormat(raw_const),
                IOSurfaceGetWidth(raw_const),
                IOSurfaceGetHeight(raw_const),
                IOSurfaceGetBytesPerRow(raw_const),
                IOSurfaceGetAllocSize(raw_const),
                IOSurfaceGetBaseAddress(surface),
            )
        };
        let Some(row_bytes) = w.checked_mul(4) else {
            return false;
        };
        let fits = h > 0
            && (h - 1)
                .checked_mul(bpr)
                .and_then(|o| o.checked_add(row_bytes))
                .is_some_and(|end| end <= alloc_size);
        if plane_count > 1 || bpe != 4 || pixel_format != BGRA_PIXEL_FORMAT || w == 0 || bpr < row_bytes || !fits || base.is_null() {
            return false;
        }
        let (x0, bw, y0, bh) = composer_band(w, h, self.scale());
        let base_u8 = base.cast::<u8>().cast_const();
        let mut sum = 0.0f32;
        let mut count = 0u32;
        for &(u, v) in &R2_128 {
            let row_off = tap_coord(y0, bh, v) * bpr;
            if w >= 2 {
                let x = tap_coord(x0, bw, u).min(w - 2) & !1;
                let off = row_off + x * 4;
                let mut px = [0u8; 8];
                // SAFETY: `base_u8` points to a read-locked `IOSurface` of at least `alloc_size`
                // bytes; `composer_band` and `tap_coord` guarantee `y < h`, and `w >= 2` with
                // `x = raw_x.min(w - 2) & !1` guarantees `x + 1 < w` for both even and odd `w`,
                // so `x * 4 + 8 <= w * 4 <= bpr`. `fits` verified
                // `(h - 1) * bpr + w * 4 <= alloc_size`, so `off + 8 <= alloc_size`. `px` is a
                // disjoint 8-byte stack buffer and `copy_nonoverlapping` on `u8` requires alignment 1.
                unsafe {
                    std::ptr::copy_nonoverlapping(base_u8.wrapping_byte_add(off), px.as_mut_ptr(), 8);
                }
                accum_pixel(&mut sum, &mut count, px[2], px[1], px[0], px[3], true);
                accum_pixel(&mut sum, &mut count, px[6], px[5], px[4], px[7], true);
            } else {
                let mut px = [0u8; 4];
                // SAFETY: `base_u8` points to a read-locked `IOSurface` of at least `alloc_size`
                // bytes; `w == 1`, `x == 0`, `y < h`, and `fits` verified
                // `(h - 1) * bpr + 4 <= alloc_size`, so `row_off + 4 <= alloc_size`. `px` is a
                // disjoint 4-byte stack buffer.
                unsafe {
                    std::ptr::copy_nonoverlapping(base_u8.wrapping_byte_add(row_off), px.as_mut_ptr(), 4);
                }
                accum_pixel(&mut sum, &mut count, px[2], px[1], px[0], px[3], true);
            }
        }
        drop(guard);
        count > 0 && self.store(sum / count as f32)
    }
}

/// Returns `(x0, bw, y0, bh)` for the centered bottom composer band (caller ensures `w >= 1` and
/// `h >= 1`). Guarantees `bw >= 1`, `bh >= 1`, `x0 + bw <= w`, and `y0 + bh <= h`.
fn composer_band(w: usize, h: usize, scale: f32) -> (usize, usize, usize, usize) {
    if scale.is_finite() && scale > 0.0 {
        let wf = w as f32;
        let hf = h as f32;
        let hx = (360.0 * scale).min(0.28 * wf);
        let x0 = ((wf * 0.5 - hx).floor().max(0.0) as usize).min(w - 1);
        let x1 = ((wf * 0.5 + hx).ceil().max(0.0) as usize).clamp(x0 + 1, w);
        let y0 = ((hf - 108.0 * scale).floor().max(0.0) as usize).min(h - 1);
        let y1 = ((hf - 16.0 * scale).ceil().max(0.0) as usize).clamp(y0 + 1, h);
        (x0, x1 - x0, y0, y1 - y0)
    } else {
        let x0 = pct_coord(w, 22).min(w - 1);
        let x1 = pct_coord(w, 78).clamp(x0 + 1, w);
        let y0 = pct_coord(h, 86).min(h - 1);
        let y1 = pct_coord(h, 97).clamp(y0 + 1, h);
        (x0, x1 - x0, y0, y1 - y0)
    }
}

#[inline]
fn pct_coord(len: usize, pct: usize) -> usize {
    (len / 100) * pct + ((len % 100) * pct) / 100
}

#[inline]
fn tap_coord(origin: usize, span: usize, q: u16) -> usize {
    origin + ((u64::from(q) * (span - 1) as u64) >> 16) as usize
}

#[inline]
fn accum_pixel(sum: &mut f32, count: &mut u32, r: u8, g: u8, b: u8, a: u8, premul: bool) {
    if let Some(l) = pixel_luma(r, g, b, a, premul) {
        *sum += l;
        *count += 1;
    }
}

#[inline]
fn pixel_luma(r: u8, g: u8, b: u8, a: u8, premul: bool) -> Option<f32> {
    if a == 0 {
        return None;
    }
    let (r, g, b) = if premul && a < 255 {
        let alpha = u32::from(a);
        (
            ((u32::from(r) * 255) / alpha).min(255) as f32,
            ((u32::from(g) * 255) / alpha).min(255) as f32,
            ((u32::from(b) * 255) / alpha).min(255) as f32,
        )
    } else {
        (f32::from(r), f32::from(g), f32::from(b))
    };
    Some((0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0)
}

fn compute_luma(
    bytes: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    bgra: bool,
    premul: bool,
    scale: f32,
) -> Option<f32> {
    let row_bytes = width.checked_mul(4)?;
    if width == 0 || height == 0 || stride < row_bytes {
        return None;
    }
    let fits = (height - 1)
        .checked_mul(stride)
        .and_then(|o| o.checked_add(row_bytes))
        .is_some_and(|end| end <= bytes.len());
    if !fits {
        return None;
    }
    let (x0, bw, y0, bh) = composer_band(width, height, scale);
    let mut sum = 0.0f32;
    let mut count = 0u32;
    let mut sample_at = |off: usize| {
        let (r, g, b, a) = if bgra {
            (bytes[off + 2], bytes[off + 1], bytes[off], bytes[off + 3])
        } else {
            (bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3])
        };
        accum_pixel(&mut sum, &mut count, r, g, b, a, premul);
    };
    for &(u, v) in &R2_128 {
        let row_off = tap_coord(y0, bh, v) * stride;
        if width >= 2 {
            let x = tap_coord(x0, bw, u).min(width - 2) & !1;
            let off = row_off + x * 4;
            sample_at(off);
            sample_at(off + 4);
        } else {
            sample_at(row_off);
        }
    }
    (count > 0).then(|| sum / count as f32)
}
