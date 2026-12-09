//! A tab keeps one frame handle for its lifetime. The socket reader and the retained Rune
//! element share it, including when a reconnect paints before the UI has read the tab list.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use rune::{El, NativeSurface, SurfaceFit, Waker};

/// Per-tab surface handle wrapping [`rune::NativeSurface`] with lock-free tracking of the last
/// software-fallback CPU `ByteFrame` `(frame_id, vec_capacity)`.
///
/// Storing the pair per surface instance eliminates any process-global map, avoids pointer ABA
/// reuse, drops automatically on tab close, and incurs zero locks on the paint path.
#[derive(Clone, Default)]
pub struct TabSurface {
    surface: NativeSurface,
    cpu_frame: Arc<(AtomicU64, AtomicUsize)>,
}

impl TabSurface {
    pub fn new() -> Self {
        Self::default()
    }

    fn record_cpu_frame(&self, frame_id: u64, capacity: usize) {
        self.cpu_frame.1.store(capacity, Ordering::Relaxed);
        self.cpu_frame.0.store(frame_id, Ordering::Release);
    }

    /// Retained CPU `ByteFrame` heap capacity when the surface's current latest frame is the
    /// recorded software-fallback frame; returns `0` for GPU-backed surfaces (`SharedTexture`,
    /// `IOSurface`, `dmabuf`) and cleared surfaces.
    pub(crate) fn cpu_frame_bytes(&self) -> usize {
        let Some(latest) = self.surface.latest() else {
            return 0;
        };
        let rec_id = self.cpu_frame.0.load(Ordering::Acquire);
        if rec_id != 0 && rec_id == latest.id {
            self.cpu_frame.1.load(Ordering::Relaxed)
        } else {
            0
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

pub(crate) fn preview() -> TabSurface {
    let surface = TabSurface::new();
    let frame = rune::native_surface::synthetic(640, 360, 0);
    let cap = frame.planes[0].capacity().saturating_add(frame.planes[1].capacity());
    surface.record_cpu_frame(1, cap);
    surface.push_bytes(frame, 1).ok();
    surface
}

pub(crate) fn wake_window(surface: &TabSurface, waker: &Waker) {
    surface.set_waker(waker.clone());
}

pub(crate) fn draw(page: El, surface: &TabSurface) -> El {
    page.native_surface(surface, SurfaceFit::Fill)
}

#[cfg(feature = "engine")]
pub(crate) fn push_bgra(surface: &TabSurface, width: u32, height: u32, bgra: Vec<u8>, frame_id: u64) {
    use rune::native_surface::{ByteFrame, ColorInfo, Format};
    let cap = bgra.capacity();
    let frame = ByteFrame { width, height, format: Format::Bgra, color: ColorInfo::default(), planes: [bgra, Vec::new()] };
    surface.record_cpu_frame(frame_id, cap);
    surface.push_bytes(frame, frame_id).ok();
}
