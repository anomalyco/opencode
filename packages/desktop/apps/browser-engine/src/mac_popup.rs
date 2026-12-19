//! macOS accelerated (`IOSurface`) OSR popup widget compositing (`PET_POPUP`).
//!
//! When no popup is open, `TabFrames::paint_view` leaves the frame untouched so `TabRenderHandler`
//! forwards CEF's `IOSurfaceRef` zero-copy over Mach ports. While a popup (`<select>`, date/color/
//! datalist picker) is open, the engine copies the latest clean `PET_VIEW` `IOSurface` into a
//! private backing `IOSurface`, caches the cropped `PET_POPUP` BGRA pixels, and composites them
//! with premultiplied src-over into a fresh output `IOSurface` (never overwriting a surface already
//! handed to the host, since macOS `FrameRead` only confirms the first accepted frame per tab).
//! On `on_popup_show(false)`, the clean backing `IOSurface` is moved out and sent immediately.

use std::ffi::c_void;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cef::{AcceleratedPaintInfo, Browser, ImplBrowser, ImplBrowserHost, PaintElementType, Rect};

use crate::frame_crop::{PaintFrame, RepaintEffect, RepaintEvent, RepaintNeed, classify, step_repaint, trace_enabled};
use crate::mach_tx;
use crate::popup_paint::{PopupRect, blend_bgra_premul_row, clip_popup_blit, popup_source_rect};

/// `IOSurfaceLockOptions::kIOSurfaceLockReadOnly` (`IOSurface/IOSurfaceTypes.h`).
const K_IOSURFACE_LOCK_READ_ONLY: u32 = 1;
/// `kCVPixelFormatType_32BGRA` (`'BGRA'`), matching `office_protocol::mach::BGRA_PIXEL_FORMAT`.
const BGRA_PIXEL_FORMAT: u32 = 0x4247_5241;
/// Minimum row alignment in bytes required by Metal for `IOSurface`-backed 2D textures.
const MIN_METAL_ROW_ALIGN: usize = 16;
/// `CFNumberType::kCFNumberSInt32Type` (`CoreFoundation/CFNumber.h`).
const K_CF_NUMBER_SINT32_TYPE: isize = 3;

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    static kIOSurfaceWidth: *const c_void;
    static kIOSurfaceHeight: *const c_void;
    static kIOSurfaceBytesPerElement: *const c_void;
    static kIOSurfaceBytesPerRow: *const c_void;
    static kIOSurfaceAllocSize: *const c_void;
    static kIOSurfacePixelFormat: *const c_void;
    static kIOSurfaceColorSpace: *const c_void;

    fn IOSurfaceCreate(properties: *const c_void) -> *mut c_void;
    fn IOSurfaceGetWidth(buffer: *const c_void) -> usize;
    fn IOSurfaceGetHeight(buffer: *const c_void) -> usize;
    fn IOSurfaceGetBytesPerElement(buffer: *const c_void) -> usize;
    fn IOSurfaceGetBytesPerRow(buffer: *const c_void) -> usize;
    fn IOSurfaceGetAllocSize(buffer: *const c_void) -> usize;
    fn IOSurfaceGetPixelFormat(buffer: *const c_void) -> u32;
    fn IOSurfaceGetPlaneCount(buffer: *const c_void) -> usize;
    fn IOSurfaceGetPropertyMaximum(property: *const c_void) -> usize;
    fn IOSurfaceAlignProperty(property: *const c_void, value: usize) -> usize;
    fn IOSurfaceLock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(buffer: *mut c_void) -> *mut c_void;
    fn IOSurfaceCopyValue(buffer: *const c_void, key: *const c_void) -> *const c_void;
    fn IOSurfaceSetValue(buffer: *mut c_void, key: *const c_void, value: *const c_void);
    fn IOSurfaceRemoveValue(buffer: *mut c_void, key: *const c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFNumberCreate(allocator: *const c_void, the_type: isize, value_ptr: *const c_void) -> *const c_void;
    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

struct CfOwned(*const c_void);

impl Drop for CfOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is a non-null owned `CFTypeRef`.
            unsafe { CFRelease(self.0) };
            self.0 = std::ptr::null();
        }
    }
}

fn cf_number_i32(value: i32) -> Option<CfOwned> {
    // SAFETY: `value` lives on the stack for the duration of `CFNumberCreate`, which copies it.
    let raw = unsafe { CFNumberCreate(std::ptr::null(), K_CF_NUMBER_SINT32_TYPE, (&raw const value).cast()) };
    if raw.is_null() {
        return None;
    }
    Some(CfOwned(raw))
}

/// Owned `IOSurfaceRef` backing a private clean view snapshot or a freshly composited output frame.
pub(crate) struct OwnedIoSurface {
    ptr: *mut c_void,
    width: u32,
    height: u32,
}

// SAFETY: `IOSurfaceRef` retain/release is atomic and thread-safe per Apple documentation;
// `OwnedIoSurface` owns its sole engine reference and is never mutated across threads concurrently.
unsafe impl Send for OwnedIoSurface {}

impl Drop for OwnedIoSurface {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` is a non-null owned `IOSurfaceRef` returned by `IOSurfaceCreate`.
            unsafe { CFRelease(self.ptr.cast_const()) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

impl OwnedIoSurface {
    fn create(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        // SAFETY: `kIOSurface*` statics are immutable `CFStringRef` constants from `IOSurface.framework`.
        let (key_w, key_h, key_bpe, key_bpr, key_alloc, key_fmt) = unsafe {
            (
                kIOSurfaceWidth,
                kIOSurfaceHeight,
                kIOSurfaceBytesPerElement,
                kIOSurfaceBytesPerRow,
                kIOSurfaceAllocSize,
                kIOSurfacePixelFormat,
            )
        };
        // SAFETY: `key_w` and `key_h` are valid `IOSurface` property keys.
        let (max_w, max_h) = unsafe { (IOSurfaceGetPropertyMaximum(key_w), IOSurfaceGetPropertyMaximum(key_h)) };
        if (max_w > 0 && width as usize > max_w) || (max_h > 0 && height as usize > max_h) {
            return None;
        }
        let min_bpr = (width as usize).checked_mul(4)?.checked_next_multiple_of(MIN_METAL_ROW_ALIGN)?;
        // SAFETY: `key_bpr` and `key_alloc` are valid `IOSurface` property keys.
        let bpr = unsafe { IOSurfaceAlignProperty(key_bpr, min_bpr) }.max(min_bpr);
        let raw_alloc = bpr.checked_mul(height as usize)?;
        // SAFETY: `key_alloc` is a valid `IOSurface` property key.
        let alloc = unsafe { IOSurfaceAlignProperty(key_alloc, raw_alloc) }.max(raw_alloc);

        let w_num = cf_number_i32(i32::try_from(width).ok()?)?;
        let h_num = cf_number_i32(i32::try_from(height).ok()?)?;
        let bpe_num = cf_number_i32(4)?;
        let bpr_num = cf_number_i32(i32::try_from(bpr).ok()?)?;
        let alloc_num = cf_number_i32(i32::try_from(alloc).ok()?)?;
        let fmt_num = cf_number_i32(BGRA_PIXEL_FORMAT as i32)?;

        let keys = [key_w, key_h, key_bpe, key_bpr, key_alloc, key_fmt];
        let values = [w_num.0, h_num.0, bpe_num.0, bpr_num.0, alloc_num.0, fmt_num.0];
        // SAFETY: `keys` and `values` hold 6 valid `CFStringRef`/`CFNumberRef` pointers retained
        // by the `CfOwned` guards above; the callback statics are CoreFoundation's standard tables.
        let dict_raw = unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as isize,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        };
        if dict_raw.is_null() {
            return None;
        }
        let dict = CfOwned(dict_raw);
        // SAFETY: `dict.0` is a valid non-null `CFDictionaryRef` of `IOSurface` properties.
        let ptr = unsafe { IOSurfaceCreate(dict.0) };
        if ptr.is_null() {
            return None;
        }
        Some(Self { ptr, width, height })
    }

    pub(crate) fn as_ptr(&self) -> *const c_void {
        self.ptr.cast_const()
    }

    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    pub(crate) fn height(&self) -> u32 {
        self.height
    }

    /// Propagates the source `IOSurface`'s `kIOSurfaceColorSpace` metadata so P3/sRGB displays
    /// keep identical colors while a popup is open.
    unsafe fn copy_color_space_from(&self, src: *const c_void) {
        // SAFETY: caller guarantees `src` is a live `IOSurfaceRef`; `self.ptr` is owned and live.
        unsafe {
            let cs = IOSurfaceCopyValue(src, kIOSurfaceColorSpace);
            if cs.is_null() {
                IOSurfaceRemoveValue(self.ptr, kIOSurfaceColorSpace);
            } else {
                IOSurfaceSetValue(self.ptr, kIOSurfaceColorSpace, cs);
                CFRelease(cs);
            }
        }
    }
}

struct LockedSurface {
    ptr: *mut c_void,
    options: u32,
    base: *mut u8,
    width: u32,
    height: u32,
    bytes_per_row: usize,
}

impl Drop for LockedSurface {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was successfully locked with `self.options` and remains live for `'a`.
            unsafe {
                let _ = IOSurfaceUnlock(self.ptr, self.options, std::ptr::null_mut());
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

impl LockedSurface {
    /// Locks a single-plane `BGRA` `IOSurface` and verifies that `width × height × 4` fits inside
    /// `IOSurfaceGetAllocSize` at `IOSurfaceGetBytesPerRow`.
    unsafe fn lock(raw: *mut c_void, options: u32) -> Option<Self> {
        if raw.is_null() {
            return None;
        }
        // SAFETY: caller guarantees `raw` is a live `IOSurfaceRef`.
        unsafe {
            if IOSurfaceGetPlaneCount(raw) > 1
                || IOSurfaceGetBytesPerElement(raw) != 4
                || IOSurfaceGetPixelFormat(raw) != BGRA_PIXEL_FORMAT
            {
                return None;
            }
            let width = u32::try_from(IOSurfaceGetWidth(raw)).ok().filter(|&w| w > 0)?;
            let height = u32::try_from(IOSurfaceGetHeight(raw)).ok().filter(|&h| h > 0)?;
            let bytes_per_row = IOSurfaceGetBytesPerRow(raw);
            let alloc_size = IOSurfaceGetAllocSize(raw);
            let row_bytes = (width as usize).checked_mul(4)?;
            let needed = (height as usize - 1).checked_mul(bytes_per_row)?.checked_add(row_bytes)?;
            if bytes_per_row < row_bytes || needed > alloc_size {
                return None;
            }
            if IOSurfaceLock(raw, options, std::ptr::null_mut()) != 0 {
                return None;
            }
            let base = IOSurfaceGetBaseAddress(raw).cast::<u8>();
            if base.is_null() {
                let _ = IOSurfaceUnlock(raw, options, std::ptr::null_mut());
                return None;
            }
            Some(Self { ptr: raw, options, base, width, height, bytes_per_row })
        }
    }
}

struct ReadLock<'a>(LockedSurface, PhantomData<&'a ()>);
struct WriteLock<'a>(LockedSurface, PhantomData<&'a mut ()>);

impl<'a> ReadLock<'a> {
    unsafe fn new(raw: *const c_void) -> Option<Self> {
        // SAFETY: caller guarantees `raw` stays live for `'a`; `K_IOSURFACE_LOCK_READ_ONLY`
        // prevents writes and `ReadLock` only hands out shared slices.
        unsafe { LockedSurface::lock(raw.cast_mut(), K_IOSURFACE_LOCK_READ_ONLY) }
            .map(|inner| Self(inner, PhantomData))
    }

    fn width(&self) -> u32 {
        self.0.width
    }

    fn height(&self) -> u32 {
        self.0.height
    }

    fn row(&self, y: u32) -> &[u8] {
        debug_assert!(y < self.0.height);
        let len = (self.0.width as usize) * 4;
        // SAFETY: `LockedSurface::lock` verified `(height - 1) * bytes_per_row + width * 4 <= alloc_size`.
        unsafe { std::slice::from_raw_parts(self.0.base.add((y as usize) * self.0.bytes_per_row), len) }
    }
}

impl<'a> WriteLock<'a> {
    fn new(surface: &'a mut OwnedIoSurface) -> Option<Self> {
        // SAFETY: `surface` is exclusively borrowed for `'a` and owns a live `IOSurfaceRef`.
        unsafe { LockedSurface::lock(surface.ptr, 0) }.map(|inner| Self(inner, PhantomData))
    }

    fn row_mut(&mut self, y: u32) -> &mut [u8] {
        debug_assert!(y < self.0.height);
        let len = (self.0.width as usize) * 4;
        // SAFETY: `LockedSurface::lock` verified `(height - 1) * bytes_per_row + width * 4 <= alloc_size`.
        unsafe { std::slice::from_raw_parts_mut(self.0.base.add((y as usize) * self.0.bytes_per_row), len) }
    }
}

fn copy_all_rows(dst: &mut WriteLock<'_>, src: &ReadLock<'_>) {
    debug_assert_eq!(dst.0.width, src.width());
    debug_assert_eq!(dst.0.height, src.height());
    for y in 0..src.height() {
        dst.row_mut(y).copy_from_slice(src.row(y));
    }
}

#[inline]
fn same_scale(a: f32, b: f32) -> bool {
    (a.max(1.0) - b.max(1.0)).abs() <= 0.01
}

struct PopupPixels {
    width: u32,
    height: u32,
    scale: f32,
    bgra: Vec<u8>,
}

/// Lazily allocated popup overlay state (`<select>`, date/color/datalist pickers).
/// Holds zero `IOSurface`s or pixel buffers when no popup is open.
#[derive(Default)]
struct PopupOverlay {
    shown: bool,
    rect: Option<PopupRect>,
    popup: Option<PopupPixels>,
    /// Private clean `PET_VIEW` snapshot; never sent to the host until moved out via `take()`.
    view: Option<OwnedIoSurface>,
    /// Normalized display scale (`>= 1.0`) at which `view` was captured.
    view_scale: Option<f32>,
    /// True once a popup-composited frame has been handed to the host without a subsequent clean frame.
    slot_dirty: bool,
}

impl PopupOverlay {
    fn clear_surfaces(&mut self) {
        self.popup = None;
        self.view = None;
        self.view_scale = None;
        self.slot_dirty = false;
    }

    fn take_view(&mut self) -> Option<OwnedIoSurface> {
        self.view_scale = None;
        self.view.take()
    }

    /// Drops any cached clean view or popup pixels captured at a different display scale.
    /// Returns `(dropped_view, dropped_popup)`.
    fn drop_stale_scale(&mut self, scale: f32) -> (bool, bool) {
        let dropped_view = self.view.is_some() && self.view_scale.is_none_or(|s| !same_scale(s, scale));
        if dropped_view {
            self.view = None;
            self.view_scale = None;
        }
        let dropped_popup = self.popup.as_ref().is_some_and(|p| !same_scale(p.scale, scale));
        if dropped_popup {
            self.popup = None;
        }
        (dropped_view, dropped_popup)
    }

    fn store_clean_view(&mut self, raw: *const c_void, scale: f32) -> Option<()> {
        // SAFETY: caller guarantees `raw` is a live `IOSurfaceRef` for this call.
        let src = unsafe { ReadLock::new(raw) }?;
        let (w, h) = (src.width(), src.height());
        if !matches!(&self.view, Some(v) if v.width == w && v.height == h) {
            self.view = None;
            self.view_scale = None;
            self.view = Some(OwnedIoSurface::create(w, h)?);
        }
        let view = self.view.as_mut()?;
        // SAFETY: `raw` is live for this call.
        unsafe { view.copy_color_space_from(raw) };
        let mut dst = WriteLock::new(view)?;
        copy_all_rows(&mut dst, &src);
        self.view_scale = Some(scale.max(1.0));
        Some(())
    }

    fn composite(&mut self, scale: f32) -> MacPopupOutcome {
        let (dropped_view, dropped_popup) = self.drop_stale_scale(scale);
        let Some(rect) = self.rect else {
            return MacPopupOutcome::None;
        };
        let Some(popup) = self.popup.as_ref() else {
            return if dropped_view || dropped_popup {
                MacPopupOutcome::NeedsInvalidate { view: dropped_view || self.view.is_none(), popup: dropped_popup }
            } else {
                MacPopupOutcome::None
            };
        };
        let Some(view) = self.view.as_ref() else {
            return MacPopupOutcome::NeedsInvalidate { view: true, popup: dropped_popup };
        };
        let (pos_x, pos_y) = rect.to_device_origin(scale);
        let Some(blit) = clip_popup_blit(pos_x, pos_y, popup.width, popup.height, view.width, view.height) else {
            if std::mem::replace(&mut self.slot_dirty, false) {
                return match self.clone_view_surface() {
                    Some(surface) => MacPopupOutcome::Present { surface, invalidate_view_on_fail: true },
                    None => MacPopupOutcome::NeedsInvalidate { view: true, popup: false },
                };
            }
            return MacPopupOutcome::None;
        };
        let Some(mut out) = OwnedIoSurface::create(view.width, view.height) else {
            return MacPopupOutcome::None;
        };
        // SAFETY: `view.as_ptr()` is a live owned `IOSurfaceRef` distinct from `out`.
        unsafe { out.copy_color_space_from(view.as_ptr()) };
        {
            // SAFETY: `view.as_ptr()` is a live owned `IOSurfaceRef` distinct from `out`.
            let Some(src) = (unsafe { ReadLock::new(view.as_ptr()) }) else {
                return MacPopupOutcome::None;
            };
            let Some(mut dst) = WriteLock::new(&mut out) else {
                return MacPopupOutcome::None;
            };
            copy_all_rows(&mut dst, &src);
            let popup_stride = (popup.width as usize) * 4;
            let row_bytes = (blit.width as usize) * 4;
            let src_x_bytes = (blit.src_x as usize) * 4;
            let dst_x_bytes = (blit.dst_x as usize) * 4;
            for row in 0..blit.height {
                let s_off = ((blit.src_y + row) as usize) * popup_stride + src_x_bytes;
                let s_row = &popup.bgra[s_off..s_off + row_bytes];
                let d_row = &mut dst.row_mut(blit.dst_y + row)[dst_x_bytes..dst_x_bytes + row_bytes];
                blend_bgra_premul_row(d_row, s_row);
            }
        }
        self.slot_dirty = true;
        MacPopupOutcome::Present { surface: out, invalidate_view_on_fail: false }
    }

    fn clone_view_surface(&self) -> Option<OwnedIoSurface> {
        let view = self.view.as_ref()?;
        let mut out = OwnedIoSurface::create(view.width, view.height)?;
        // SAFETY: `view.as_ptr()` is a live owned `IOSurfaceRef` distinct from `out`.
        unsafe { out.copy_color_space_from(view.as_ptr()) };
        {
            // SAFETY: `view.as_ptr()` is a live owned `IOSurfaceRef` distinct from `out`.
            let src = unsafe { ReadLock::new(view.as_ptr()) }?;
            let mut dst = WriteLock::new(&mut out)?;
            copy_all_rows(&mut dst, &src);
        }
        Some(out)
    }
}

enum MacPopupOutcome {
    /// Tab is in software mode; caller should fall through to `cpu_popup`.
    Unhandled,
    None,
    Present { surface: OwnedIoSurface, invalidate_view_on_fail: bool },
    NeedsInvalidate { view: bool, popup: bool },
}

pub(crate) enum ViewPaintOutcome {
    Skip,
    ForwardRaw { width: u32, height: u32, invalidate_popup: bool },
    PresentOwned(OwnedIoSurface),
}

/// Per-tab macOS accelerated frame state: transient-resize repaint recovery plus optional
/// `IOSurface` popup compositing (disabled when the tab runs in software mode).
pub struct TabFrames {
    repaint: RepaintNeed,
    popup: Option<PopupOverlay>,
}

impl TabFrames {
    pub fn new(shared_texture: bool) -> Self {
        Self { repaint: RepaintNeed::Idle, popup: shared_texture.then(PopupOverlay::default) }
    }

    /// Resets transient-resize recovery and drops cached popup backing surfaces whose size or
    /// scale is now stale. Returns `true` when an open popup needs fresh `VIEW`/`POPUP` paints
    /// after a display-scale change.
    pub fn on_resize(&mut self, scale_changed: bool) -> bool {
        step_repaint(&mut self.repaint, RepaintEvent::Resized);
        let Some(p) = &mut self.popup else {
            return false;
        };
        p.view = None;
        p.view_scale = None;
        if scale_changed {
            p.popup = None;
            return p.shown;
        }
        false
    }

    pub fn clear(&mut self) {
        step_repaint(&mut self.repaint, RepaintEvent::Cleared);
        if let Some(p) = &mut self.popup {
            p.clear_surfaces();
        }
    }

    pub fn wake_at(&self, now: Instant, slot_retry: Duration) -> Option<Instant> {
        self.repaint.wake_at(now, slot_retry)
    }

    pub fn poll_repaint(&mut self, now: Instant) -> bool {
        step_repaint(&mut self.repaint, RepaintEvent::Poll { now, has_free_slot: true }) == RepaintEffect::Invalidate
    }

    fn on_popup_show(&mut self, show: bool, awake: bool) -> MacPopupOutcome {
        let Some(p) = &mut self.popup else {
            return MacPopupOutcome::Unhandled;
        };
        if show {
            p.shown = true;
            p.popup = None;
            return if awake && p.view.is_none() {
                MacPopupOutcome::NeedsInvalidate { view: true, popup: false }
            } else {
                MacPopupOutcome::None
            };
        }
        p.shown = false;
        p.rect = None;
        p.popup = None;
        let was_dirty = std::mem::replace(&mut p.slot_dirty, false);
        let clean = p.take_view();
        if !was_dirty || !awake {
            return MacPopupOutcome::None;
        }
        match clean {
            Some(surface) => MacPopupOutcome::Present { surface, invalidate_view_on_fail: true },
            None => MacPopupOutcome::NeedsInvalidate { view: true, popup: false },
        }
    }

    fn on_popup_size(&mut self, rect: Option<PopupRect>, scale: f32, awake: bool) -> MacPopupOutcome {
        let Some(p) = &mut self.popup else {
            return MacPopupOutcome::Unhandled;
        };
        let (dropped_view, dropped_popup) = p.drop_stale_scale(scale);
        let Some(next) = rect else {
            p.rect = None;
            p.popup = None;
            if awake && std::mem::replace(&mut p.slot_dirty, false) {
                return match p.take_view() {
                    Some(surface) => MacPopupOutcome::Present { surface, invalidate_view_on_fail: true },
                    None => MacPopupOutcome::NeedsInvalidate { view: true, popup: false },
                };
            }
            return MacPopupOutcome::None;
        };
        if p.rect.is_some_and(|prev| prev.width != next.width || prev.height != next.height) {
            p.popup = None;
        }
        let moved = p.rect != Some(next);
        p.rect = Some(next);
        if (dropped_view || dropped_popup) && awake && p.shown {
            return MacPopupOutcome::NeedsInvalidate {
                view: dropped_view || p.view.is_none(),
                popup: dropped_popup || p.popup.is_none(),
            };
        }
        if moved && awake && p.shown && p.popup.is_some() {
            p.composite(scale)
        } else {
            MacPopupOutcome::None
        }
    }

    fn paint_popup(&mut self, info: &AcceleratedPaintInfo, scale: f32) -> MacPopupOutcome {
        let Some(p) = &mut self.popup else {
            return MacPopupOutcome::Unhandled;
        };
        let raw = info.shared_texture_io_surface;
        if !p.shown || raw.is_null() {
            return MacPopupOutcome::None;
        }
        let _ = p.drop_stale_scale(scale);
        // SAFETY: `info.shared_texture_io_surface` is a valid `IOSurfaceRef` during `on_accelerated_paint`.
        let Some(src) = (unsafe { ReadLock::new(raw) }) else {
            return MacPopupOutcome::None;
        };
        let src_rect = popup_source_rect(info, src.width(), src.height());
        if src_rect.width == 0 || src_rect.height == 0 {
            return MacPopupOutcome::None;
        }
        let Some(total) = (src_rect.width as usize).checked_mul(src_rect.height as usize).and_then(|n| n.checked_mul(4)) else {
            return MacPopupOutcome::None;
        };
        let mut bgra = match p.popup.take() {
            Some(prev) if prev.bgra.len() == total => prev.bgra,
            _ => vec![0u8; total],
        };
        let row_bytes = (src_rect.width as usize) * 4;
        let x_bytes = (src_rect.x as usize) * 4;
        for row in 0..src_rect.height {
            let s_row = &src.row(src_rect.y + row)[x_bytes..x_bytes + row_bytes];
            let d_off = (row as usize) * row_bytes;
            bgra[d_off..d_off + row_bytes].copy_from_slice(s_row);
        }
        drop(src);
        p.popup = Some(PopupPixels { width: src_rect.width, height: src_rect.height, scale: scale.max(1.0), bgra });
        p.composite(scale)
    }

    pub(crate) fn paint_view(&mut self, tab_id: u64, info: &AcceleratedPaintInfo, scale: f32) -> ViewPaintOutcome {
        let tex_w = info.extra.coded_size.width.max(0) as u32;
        let tex_h = info.extra.coded_size.height.max(0) as u32;
        let kind = classify(info, tex_w, tex_h);
        if trace_enabled() && kind != PaintFrame::Full {
            eprintln!(
                "browser-frame tab={tab_id} kind={kind:?} coded={tex_w}x{tex_h} content=({},{},{}x{})",
                info.extra.content_rect.x,
                info.extra.content_rect.y,
                info.extra.content_rect.width,
                info.extra.content_rect.height,
            );
        }
        let present = if kind == PaintFrame::Full {
            step_repaint(&mut self.repaint, RepaintEvent::Delivered);
            true
        } else {
            // macOS forwards IOSurfaces zero-copy without a crop pass: skip transient
            // padded/scaled frames until Chromium reallocates, failing open after retries.
            step_repaint(&mut self.repaint, RepaintEvent::SkippedTransient { now: Instant::now() })
                == RepaintEffect::PresentFallback
        };
        if !present {
            return ViewPaintOutcome::Skip;
        }
        let Some(p) = &mut self.popup else {
            return ViewPaintOutcome::ForwardRaw { width: tex_w, height: tex_h, invalidate_popup: false };
        };
        if !p.shown {
            p.clear_surfaces();
            return ViewPaintOutcome::ForwardRaw { width: tex_w, height: tex_h, invalidate_popup: false };
        }
        let (_, dropped_popup) = p.drop_stale_scale(scale);
        let raw = info.shared_texture_io_surface;
        if raw.is_null() || tex_w == 0 || tex_h == 0 || p.store_clean_view(raw, scale).is_none() {
            p.view = None;
            p.view_scale = None;
            p.slot_dirty = false;
            return ViewPaintOutcome::ForwardRaw { width: tex_w, height: tex_h, invalidate_popup: dropped_popup };
        }
        if let (Some(popup), Some(rect), Some(view)) = (p.popup.as_ref(), p.rect, p.view.as_ref()) {
            let (pos_x, pos_y) = rect.to_device_origin(scale);
            if clip_popup_blit(pos_x, pos_y, popup.width, popup.height, view.width, view.height).is_some()
                && let MacPopupOutcome::Present { surface, .. } = p.composite(scale)
            {
                return ViewPaintOutcome::PresentOwned(surface);
            }
        }
        p.slot_dirty = false;
        ViewPaintOutcome::ForwardRaw { width: tex_w, height: tex_h, invalidate_popup: dropped_popup }
    }
}

fn lock_frames(frames: &Mutex<TabFrames>) -> MutexGuard<'_, TabFrames> {
    frames.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn invalidate(browser: Option<&Browser>, view: bool, popup: bool) {
    if let Some(host) = browser.and_then(|b| b.host()) {
        if view {
            host.invalidate(PaintElementType::VIEW);
        }
        if popup {
            host.invalidate(PaintElementType::POPUP);
        }
    }
}

fn send_owned(tab_id: u64, surface: OwnedIoSurface, mach_port: &AtomicU32, frame_seq: &AtomicU64) -> bool {
    let id = frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
    let port = mach_port.load(Ordering::Relaxed);
    // SAFETY: `surface` owns a live, unlocked `IOSurfaceRef` for the duration of `send_surface`.
    unsafe { mach_tx::send_surface(port, tab_id, id, surface.width(), surface.height(), surface.as_ptr()) }
}

fn emit_outcome(
    tab_id: u64,
    browser: Option<&Browser>,
    outcome: MacPopupOutcome,
    frames: &Mutex<TabFrames>,
    mach_port: &AtomicU32,
    frame_seq: &AtomicU64,
) -> bool {
    match outcome {
        MacPopupOutcome::Unhandled => false,
        MacPopupOutcome::None => true,
        MacPopupOutcome::Present { surface, invalidate_view_on_fail } => {
            if !send_owned(tab_id, surface, mach_port, frame_seq) && invalidate_view_on_fail {
                {
                    let mut guard = lock_frames(frames);
                    if let Some(p) = &mut guard.popup {
                        p.slot_dirty = true;
                    }
                }
                invalidate(browser, true, false);
            }
            true
        }
        MacPopupOutcome::NeedsInvalidate { view, popup } => {
            invalidate(browser, view, popup);
            true
        }
    }
}

pub(crate) fn on_show(
    tab_id: u64,
    browser: Option<&Browser>,
    show: bool,
    awake: bool,
    frames: &Mutex<TabFrames>,
    mach_port: &AtomicU32,
    frame_seq: &AtomicU64,
) -> bool {
    let outcome = lock_frames(frames).on_popup_show(show, awake);
    emit_outcome(tab_id, browser, outcome, frames, mach_port, frame_seq)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn on_size(
    tab_id: u64,
    browser: Option<&Browser>,
    rect: Option<&Rect>,
    scale: f32,
    awake: bool,
    frames: &Mutex<TabFrames>,
    mach_port: &AtomicU32,
    frame_seq: &AtomicU64,
) -> bool {
    let parsed = rect.and_then(PopupRect::from_cef);
    let outcome = lock_frames(frames).on_popup_size(parsed, scale, awake);
    emit_outcome(tab_id, browser, outcome, frames, mach_port, frame_seq)
}

pub(crate) fn on_popup_paint(
    tab_id: u64,
    browser: Option<&Browser>,
    info: &AcceleratedPaintInfo,
    scale: f32,
    frames: &Mutex<TabFrames>,
    mach_port: &AtomicU32,
    frame_seq: &AtomicU64,
) {
    let outcome = lock_frames(frames).paint_popup(info, scale);
    let _ = emit_outcome(tab_id, browser, outcome, frames, mach_port, frame_seq);
}
