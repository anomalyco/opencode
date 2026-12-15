//! Owned, validated `IOSurfaceRef` received over Mach IPC, and its hand-off to a Rune `PixelBuffer`.

use std::ffi::c_void;
use std::ptr::NonNull;

use rune::native_surface::ColorInfo;
use rune::native_surface::macos::PixelBuffer;

#[allow(unsafe_code)]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

/// Owned, validated `kCVPixelFormatType_32BGRA` `IOSurfaceRef` received via Mach IPC.
pub(crate) struct OwnedIoSurface {
    pub(super) ptr: NonNull<c_void>,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) alloc_bytes: usize,
}

// SAFETY: `IOSurfaceRef` CoreFoundation retain/release (`CFRetain`/`CFRelease`) is atomic and
// thread-safe per Apple documentation; pixels are only read by Metal while leased and immutable.
#[allow(unsafe_code)]
unsafe impl Send for OwnedIoSurface {}

// SAFETY: `OwnedIoSurface` performs no interior mutation through shared references.
#[allow(unsafe_code)]
unsafe impl Sync for OwnedIoSurface {}

impl OwnedIoSurface {
    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    pub(crate) fn height(&self) -> u32 {
        self.height
    }
}

impl Drop for OwnedIoSurface {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is a non-null owned `IOSurfaceRef` returned by
        // `IOSurfaceLookupFromMachPort` and released exactly once here.
        unsafe {
            CFRelease(self.ptr.as_ptr());
        }
    }
}

/// Wraps a leased, producer-completed `OwnedIoSurface` in a fresh Rune `PixelBuffer` with a
/// one-shot `on_release` callback that fires after every host handle, `CVMetalTexture`, and Metal
/// GPU command buffer reading the surface finishes.
#[allow(unsafe_code)]
pub(crate) fn wrap_iosurface_for_frame(
    surface: &OwnedIoSurface,
    on_release: impl FnOnce() + Send + 'static,
) -> Result<PixelBuffer, String> {
    // SAFETY: `surface.ptr` is a live validated `kCVPixelFormatType_32BGRA` `IOSurfaceRef`. The
    // producer waits for its Metal swizzle pass to complete before sending `PageGpu`/`FrameGpu`
    // and keeps the slot in `LeasedToHost` (immutable) until `on_release` returns the credit.
    // `PixelBuffer::from_iosurface` retains its own CoreVideo reference to the `IOSurface`.
    let pb = unsafe { PixelBuffer::from_iosurface(surface.ptr.as_ptr(), ColorInfo::default()) }?;
    Ok(pb.on_release(on_release))
}
