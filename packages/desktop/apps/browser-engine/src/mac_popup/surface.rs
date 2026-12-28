//! CoreFoundation and `IOSurface` FFI wrappers with balanced RAII ownership for macOS `PET_POPUP`.

use std::ffi::c_void;
use std::marker::PhantomData;

use crate::popup_paint::BlitRect;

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
    fn IOSurfaceIsInUse(buffer: *const c_void) -> u8;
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
    fn CFRetain(cf: *const c_void) -> *const c_void;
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

/// Owned `IOSurfaceRef` backing a private clean view snapshot, a reusable popup ring slot, or a
/// retained handle handed to `mach_tx::send_pooled_surface` outside `TabFrames`'s mutex.
pub(super) struct OwnedIoSurface {
    ptr: *mut c_void,
    width: u32,
    height: u32,
}

// SAFETY: `IOSurfaceRef` retain/release (`CFRetain`/`CFRelease`) is atomic and thread-safe per
// Apple documentation; pixel writes occur only through `lock_write` while the `TabFrames` mutex is
// held and the slot is neither leased to the host nor marked `IOSurfaceIsInUse`.
unsafe impl Send for OwnedIoSurface {}

impl Drop for OwnedIoSurface {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` is a non-null owned `IOSurfaceRef` from `IOSurfaceCreate` or `CFRetain`.
            unsafe { CFRelease(self.ptr.cast_const()) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

impl OwnedIoSurface {
    pub(super) fn create(width: u32, height: u32) -> Option<Self> {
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
        // SAFETY: `key_bpr` is a valid `IOSurface` property key.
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

    pub(super) fn retain(&self) -> Self {
        debug_assert!(!self.ptr.is_null());
        // SAFETY: `self.ptr` is a live non-null owned `IOSurfaceRef`; `CFRetain` adds one
        // CoreFoundation reference, balanced by `CFRelease` in `Drop`.
        let retained = unsafe { CFRetain(self.ptr.cast_const()) };
        Self { ptr: retained.cast_mut(), width: self.width, height: self.height }
    }

    /// Returns `true` when any process (including WindowServer/Metal) currently holds a non-zero
    /// `IOSurface` use count on this surface.
    pub(super) fn is_in_use(&self) -> bool {
        debug_assert!(!self.ptr.is_null());
        // SAFETY: `self.ptr` is a live non-null owned `IOSurfaceRef`.
        unsafe { IOSurfaceIsInUse(self.ptr.cast_const()) != 0 }
    }

    pub(super) fn as_ptr(&self) -> *const c_void {
        self.ptr.cast_const()
    }

    pub(super) fn width(&self) -> u32 {
        self.width
    }

    pub(super) fn height(&self) -> u32 {
        self.height
    }

    pub(super) fn lock_read(&self) -> Option<ReadLock<'_>> {
        // SAFETY: `self` owns a live `IOSurfaceRef` for the returned `ReadLock`'s lifetime.
        unsafe { ReadLock::new(self.as_ptr()) }
    }

    pub(super) fn lock_write(&mut self) -> Option<WriteLock<'_>> {
        WriteLock::new(self)
    }

    pub(super) fn copy_color_space_from_owned(&self, src: &Self) {
        // SAFETY: `src` owns a live `IOSurfaceRef` for the duration of this call.
        unsafe { self.copy_color_space_from(src.as_ptr()) };
    }

    /// Propagates the source `IOSurface`'s `kIOSurfaceColorSpace` metadata so P3/sRGB displays
    /// keep identical colors while a popup is open.
    pub(super) unsafe fn copy_color_space_from(&self, src: *const c_void) {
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
            // SAFETY: `self.ptr` was successfully locked with `self.options` and remains live.
            let _status = unsafe { IOSurfaceUnlock(self.ptr, self.options, std::ptr::null_mut()) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

impl LockedSurface {
    /// Locks a single-plane `BGRA` `IOSurface` (without `kIOSurfaceLockAvoidSync`) and verifies
    /// that `width × height × 4` fits inside `IOSurfaceGetAllocSize` at `IOSurfaceGetBytesPerRow`.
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
                let _status = IOSurfaceUnlock(raw, options, std::ptr::null_mut());
                return None;
            }
            Some(Self { ptr: raw, options, base, width, height, bytes_per_row })
        }
    }
}

pub(super) struct ReadLock<'a>(LockedSurface, PhantomData<&'a ()>);
pub(super) struct WriteLock<'a>(LockedSurface, PhantomData<&'a mut ()>);

impl ReadLock<'_> {
    pub(super) unsafe fn new(raw: *const c_void) -> Option<Self> {
        // SAFETY: caller guarantees `raw` stays live for the returned lock's lifetime;
        // `K_IOSURFACE_LOCK_READ_ONLY` prevents writes and `ReadLock` hands out only shared slices.
        unsafe { LockedSurface::lock(raw.cast_mut(), K_IOSURFACE_LOCK_READ_ONLY) }
            .map(|inner| Self(inner, PhantomData))
    }

    pub(super) fn width(&self) -> u32 {
        self.0.width
    }

    pub(super) fn height(&self) -> u32 {
        self.0.height
    }

    pub(super) fn row(&self, y: u32) -> &[u8] {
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

    pub(super) fn width(&self) -> u32 {
        self.0.width
    }

    pub(super) fn height(&self) -> u32 {
        self.0.height
    }

    pub(super) fn row_mut(&mut self, y: u32) -> &mut [u8] {
        debug_assert!(y < self.0.height);
        let len = (self.0.width as usize) * 4;
        // SAFETY: `LockedSurface::lock` verified `(height - 1) * bytes_per_row + width * 4 <= alloc_size`.
        unsafe { std::slice::from_raw_parts_mut(self.0.base.add((y as usize) * self.0.bytes_per_row), len) }
    }
}

pub(super) fn copy_all_rows(dst: &mut WriteLock<'_>, src: &ReadLock<'_>) {
    debug_assert_eq!(dst.width(), src.width());
    debug_assert_eq!(dst.height(), src.height());
    for y in 0..src.height() {
        dst.row_mut(y).copy_from_slice(src.row(y));
    }
}

/// Copies the destination sub-rectangle of `rect` from `src` into `dst`, honoring each surface's
/// own `IOSurfaceGetBytesPerRow` stride. Returns `false` if dimensions differ or `rect` is OOB.
pub(super) fn copy_rect(dst: &mut WriteLock<'_>, src: &ReadLock<'_>, rect: BlitRect) -> bool {
    if dst.width() != src.width()
        || dst.height() != src.height()
        || rect.dst_x.checked_add(rect.width).is_none_or(|end| end > dst.width())
        || rect.dst_y.checked_add(rect.height).is_none_or(|end| end > dst.height())
    {
        return false;
    }
    let x_bytes = (rect.dst_x as usize) * 4;
    let row_bytes = (rect.width as usize) * 4;
    for row in 0..rect.height {
        let y = rect.dst_y + row;
        dst.row_mut(y)[x_bytes..x_bytes + row_bytes]
            .copy_from_slice(&src.row(y)[x_bytes..x_bytes + row_bytes]);
    }
    true
}
