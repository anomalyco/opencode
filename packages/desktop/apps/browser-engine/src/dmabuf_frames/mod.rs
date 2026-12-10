//! Linux GPU frames: each CEF dmabuf is copied, on the GPU with EGL, into one of a tab's few
//! linear dmabufs, which the app imports into its Vulkan device once per buffer
//! (`rune::native_surface::linux`) after the engine passes their file descriptors over the
//! socket (`SCM_RIGHTS`).
//!
//! As on Windows (`d3d_frames.rs`), CEF's buffer is only valid during `OnAcceleratedPaint`, so
//! the copy finishes (an EGL fence the engine waits on) before the callback returns, and so
//! before the app hears of the frame. CEF 156 hands the buffer over once the GPU work that fills
//! it is submitted, not done (viz's `populates_mappable_shared_image` is false for Linux's native
//! handles), so the copy first waits for the buffer's writers (`acquire`). The app says which
//! frame of which set of buffers it has read (`HostMsg::FrameRead`) once its GPU has finished
//! copying it; a buffer is written again only after. With every buffer unread the frame is
//! dropped, and the read that frees one repaints the tab.
//!
//! At startup `Gpu::new` probes allocating and attaching a single linear `ARGB8888` GBM buffer
//! so drivers that cannot produce linear renderable dmabufs (such as NVIDIA's proprietary GBM
//! driver) start directly in `Transport::Bgra` without opening shared-texture tabs.
//!
//! When the app rejects imported dmabufs (`HostMsg::DmabufFailed`), frames are read back from
//! CEF's buffer to BGRA paints (`State::Readback`), keeping live tabs open. If a producer
//! allocation, copy, or readback fails (or readback produces an all-zero transparent buffer),
//! tabs reopen without shared textures (`Transport::Bgra`) so CEF paints BGRA directly.

mod egl;
mod sync;
mod trace;
mod watchdog;

pub use watchdog::{AccelWatchdog, WatchdogEffect};

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use sync::{AcquireNote, acquire};

use cef::sys::cef_color_type_t;
use cef::{AcceleratedPaintInfo, BrowserHost, ImplBrowserHost, PaintElementType};

use crate::frame_crop::{FrameRect, PaintFrame, RepaintEffect, RepaintEvent, RepaintNeed, classify, step_repaint, trace_enabled};
use crate::output::{Output, Paint};
use crate::wire::EngineMsg;

const SLOTS: usize = 3;
/// Small linear render-target size probed in `Gpu::new` before committing to dmabuf transport.
const PROBE_SIZE: u32 = 16;
const ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
const ABGR8888: u32 = u32::from_le_bytes(*b"AB24");
const MOD_LINEAR: u64 = 0;
const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// Ids of the engine's sets of buffers, unique for its life, so a read meant for an old set
/// frees nothing in a new one.
static POOLS: AtomicU64 = AtomicU64::new(1);

/// The engine's EGL context on the app's GPU. GL calls on it happen on CEF's UI thread only.
pub struct Gpu {
    egl: egl::Egl,
    reads_bgra: bool,
    argb_modifiers: Option<Vec<(u64, bool)>>,
    abgr_modifiers: Option<Vec<(u64, bool)>>,
    verified_copy: AtomicBool,
    seen_accel_paint: AtomicBool,
    pub node: String,
}

impl Gpu {
    /// A context on render node `node` (`/dev/dri/renderD128`), verified to allocate and render
    /// into a linear single-plane `ARGB8888` dmabuf, then released from this thread.
    pub fn new(node: &str) -> Result<Arc<Self>, String> {
        let egl = egl::Egl::open(node)?;
        if !egl.make_current() {
            return Err(format!("couldn't use the EGL context on {node}"));
        }
        let reads_bgra = egl.reads_bgra();
        let argb_modifiers = egl.query_modifiers(ARGB8888);
        let abgr_modifiers = egl.query_modifiers(ABGR8888);
        let probe = Slot::new(&egl, PROBE_SIZE, PROBE_SIZE);
        match probe {
            Ok((slot, probe_layout)) => {
                slot.destroy(&egl, true);
                egl.release();
                trace::log_gpu(
                    node,
                    reads_bgra,
                    PROBE_SIZE,
                    probe_layout,
                    argb_modifiers.as_deref(),
                    abgr_modifiers.as_deref(),
                );
                Ok(Arc::new(Self {
                    egl,
                    reads_bgra,
                    argb_modifiers,
                    abgr_modifiers,
                    verified_copy: AtomicBool::new(false),
                    seen_accel_paint: AtomicBool::new(false),
                    node: node.to_owned(),
                }))
            }
            Err(reason) => {
                egl.release();
                Err(reason)
            }
        }
    }

    pub(crate) fn note_accelerated_paint(&self) {
        self.seen_accel_paint.store(true, Ordering::Release);
    }

    pub(crate) fn seen_accelerated_paint(&self) -> bool {
        self.seen_accel_paint.load(Ordering::Acquire)
    }

    /// Verifies that an explicit DRM modifier is advertised for `fourcc` and usable with
    /// `GL_TEXTURE_2D` (i.e. not `external_only`), when the display exposes a modifier list.
    fn check_modifier(&self, fourcc: u32, modifier: u64) -> Result<(), String> {
        let list = match fourcc {
            ARGB8888 => self.argb_modifiers.as_deref(),
            ABGR8888 => self.abgr_modifiers.as_deref(),
            _ => None,
        };
        let Some(list) = list else {
            return Ok(());
        };
        let fmt = trace::format_label(fourcc);
        match list.iter().find(|&&(m, _)| m == modifier) {
            Some(&(_, false)) => Ok(()),
            Some(&(_, true)) => Err(format!("EGL reports modifier {modifier:#018x} for {fmt} as external-only")),
            None => Err(format!("EGL doesn't advertise modifier {modifier:#018x} for {fmt}")),
        }
    }
}

/// CEF's frame as an EGL image, for this paint only.
struct Source<'a> {
    gpu: &'a Gpu,
    image: egl::Image,
    crop: FrameRect,
}

impl<'a> Source<'a> {
    fn import(gpu: &'a Gpu, info: &AcceleratedPaintInfo, crop: FrameRect) -> Result<(Self, AcquireNote), String> {
        let size = (info.extra.coded_size.width.max(0) as u32, info.extra.coded_size.height.max(0) as u32);
        if info.plane_count != 1 || size.0 == 0 || size.1 == 0 {
            return Err(format!(
                "CEF gave {} planes at {}x{} (mod={:#018x})",
                info.plane_count, size.0, size.1, info.modifier
            ));
        }
        let raw_fmt = cef_color_type_t::from(info.format);
        let fourcc = match raw_fmt {
            cef_color_type_t::CEF_COLOR_TYPE_BGRA_8888 => ARGB8888,
            cef_color_type_t::CEF_COLOR_TYPE_RGBA_8888 => ABGR8888,
            _ => return Err(format!("CEF gave an unknown pixel format ({}/{})", trace::color_label(raw_fmt), raw_fmt as u32)),
        };
        let p = &info.planes[0];
        if p.fd < 0 || p.stride == 0 {
            return Err(format!("CEF gave invalid dmabuf plane (fd={} stride={} mod={:#018x})", p.fd, p.stride, info.modifier));
        }
        let Ok(offset) = u32::try_from(p.offset) else {
            return Err(format!("CEF dmabuf plane offset {} exceeds u32", p.offset));
        };
        if i32::try_from(size.0).is_err()
            || i32::try_from(size.1).is_err()
            || i32::try_from(p.stride).is_err()
            || i32::try_from(offset).is_err()
        {
            return Err(format!("CEF dmabuf layout exceeds EGLint bounds ({}x{} stride={} off={offset})", size.0, size.1, p.stride));
        }
        if info.modifier == MOD_LINEAR {
            if u64::from(p.stride) < u64::from(size.0) * 4 {
                return Err(format!("CEF linear dmabuf stride {} can't hold {} pixels", p.stride, size.0));
            }
            let min_bytes = u64::from(p.stride) * u64::from(size.1);
            if p.size > 0 && p.size < min_bytes {
                return Err(format!("CEF linear dmabuf plane size {} can't hold {min_bytes} bytes", p.size));
            }
        }
        // Reject implicit modifiers so cross-API Vulkan -> EGL import never guesses tiling
        // from BO metadata (#1681, #2640); `ProducerFailed` reopens tabs in direct CEF BGRA.
        if info.modifier == MOD_INVALID {
            return Err(format!("CEF gave implicit dmabuf modifier {MOD_INVALID:#018x} for {} ({}x{} stride={} off={offset})", trace::format_label(fourcc), size.0, size.1, p.stride));
        }
        gpu.check_modifier(fourcc, info.modifier)?;
        if !gpu.egl.make_current() {
            return Err("couldn't use the EGL context".into());
        }
        let sync = acquire(p.fd)?;
        let plane = egl::Plane { fd: p.fd, stride: p.stride, offset, modifier: info.modifier };
        let image = gpu.egl.import(plane, size.0, size.1, fourcc);
        if image.is_null() {
            let egl_err = gpu.egl.last_error();
            return Err(format!(
                "EGL couldn't import Chromium's frame (egl={egl_err:#x} fmt={} mod={:#018x} coded={}x{} stride={} off={offset})",
                trace::format_label(fourcc), info.modifier, size.0, size.1, p.stride
            ));
        }
        Ok((Self { gpu, image, crop }, sync))
    }

    /// Runs `f` with the image bound as the read framebuffer. False when it can't be.
    fn bound(&self, f: impl FnOnce(&egl::Api)) -> bool {
        let api = &self.gpu.egl.api;
        let (mut texture, mut framebuffer) = (0, 0);
        // SAFETY: GL calls on the current context; the texture and framebuffer live for this call.
        unsafe {
            while (api.get_error)() != egl::NO_ERROR {}
            (api.gen_textures)(1, &mut texture);
            (api.bind_texture)(egl::TEXTURE_2D, texture);
            (api.image_target_texture)(egl::TEXTURE_2D, self.image);
            (api.gen_framebuffers)(1, &mut framebuffer);
            (api.bind_framebuffer)(egl::READ_FRAMEBUFFER, framebuffer);
            (api.framebuffer_texture_2d)(egl::READ_FRAMEBUFFER, egl::COLOR_ATTACHMENT0, egl::TEXTURE_2D, texture, 0);
            let complete = (api.get_error)() == egl::NO_ERROR
                && (api.check_framebuffer_status)(egl::READ_FRAMEBUFFER) == egl::FRAMEBUFFER_COMPLETE;
            if complete {
                f(api);
            }
            (api.bind_framebuffer)(egl::READ_FRAMEBUFFER, 0);
            (api.bind_texture)(egl::TEXTURE_2D, 0);
            (api.delete_framebuffers)(1, &framebuffer);
            (api.delete_textures)(1, &texture);
            complete
        }
    }

    /// The frame's pixels, top row first, BGRA.
    fn read_back(&self, frame_id: u64) -> Result<Paint, String> {
        let (x, y, w, h) = (self.crop.x, self.crop.y, self.crop.width, self.crop.height);
        let mut bgra = vec![0u8; w as usize * h as usize * 4];
        let mut bgr = self.gpu.reads_bgra;
        let mut gl_err = egl::NO_ERROR;
        let read = self.bound(|api| {
            // SAFETY: `bgra` holds w × h tightly packed 4-byte pixels (GL's default pack alignment is 4).
            unsafe {
                while (api.get_error)() != egl::NO_ERROR {}
                let format = if bgr { egl::BGRA_EXT } else { egl::RGBA };
                (api.read_pixels)(x as i32, y as i32, w as i32, h as i32, format, egl::UNSIGNED_BYTE, bgra.as_mut_ptr().cast());
                gl_err = (api.get_error)();
                // GLES 3 always accepts `RGBA/UNSIGNED_BYTE`, whereas `BGRA_EXT` can still fail
                // with `GL_INVALID_OPERATION` on an EGLImage attachment even when the extension is
                // advertised. Retry with `RGBA` before giving up on readback.
                if bgr && gl_err != egl::NO_ERROR {
                    bgr = false;
                    while (api.get_error)() != egl::NO_ERROR {}
                    (api.read_pixels)(x as i32, y as i32, w as i32, h as i32, egl::RGBA, egl::UNSIGNED_BYTE, bgra.as_mut_ptr().cast());
                    gl_err = (api.get_error)();
                }
            }
        });
        if !read || gl_err != egl::NO_ERROR {
            return Err(if !read {
                "GL couldn't read Chromium's frame".into()
            } else {
                format!("GL readPixels failed ({gl_err:#x})")
            });
        }
        // Every engine browser paints over an opaque `BASE_COLOR`, so an all-zero buffer (every
        // pixel transparent) means readback did not receive Chromium's pixels (e.g. NVIDIA EGL
        // external-image readback). Reject it so the engine reopens tabs in direct BGRA mode.
        if bgra.iter().all(|&b| b == 0) {
            return Err("GL readback returned an empty frame".into());
        }
        if !bgr {
            for pixel in bgra.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
        Ok(Paint { frame_id, width: w, height: h, bgra })
    }
}

impl Drop for Source<'_> {
    fn drop(&mut self) {
        // SAFETY: the image was made in `import` and is destroyed once.
        unsafe { (self.gpu.egl.api.destroy_image)(self.gpu.egl.display, self.image) };
    }
}

/// A set of buffers the app imports before the frames in them: one fd per buffer, in order.
pub struct Pool {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
    pub modifier: u64,
    pub fds: Vec<OwnedFd>,
}

/// A tab's buffers on the engine's GPU.
pub struct Buffers {
    gpu: Arc<Gpu>,
    pool: u64,
    size: (u32, u32),
    layout: (u32, u32, u64),
    slots: Vec<Slot>,
}

/// What a buffer holds.
#[derive(Clone, Copy, PartialEq)]
enum Holds {
    Free,
    /// A frame the app hasn't read yet.
    Unread(u64),
}

struct Slot {
    bo: egl::Bo,
    fd: OwnedFd,
    image: egl::Image,
    texture: u32,
    framebuffer: u32,
    holds: Holds,
}

impl Slot {
    /// Allocates one linear `ARGB8888` GBM buffer, exports its dmabuf fd, imports it as an EGL
    /// image, and attaches it to a GLES draw framebuffer (context must be current).
    fn new(egl: &egl::Egl, width: u32, height: u32) -> Result<(Self, (u32, u32, u64)), String> {
        let api = &egl.api;
        let bo = egl.linear_bo(width, height, ARGB8888);
        if bo.is_null() {
            return Err("GBM couldn't make a linear buffer".into());
        }
        // SAFETY: queries and fd export on the live buffer; wrap valid fd immediately so early
        // returns never leak it.
        let (raw_fd, stride, offset, modifier, planes) = unsafe {
            (
                (api.gbm_bo_get_fd)(bo),
                (api.gbm_bo_get_stride)(bo),
                (api.gbm_bo_get_offset)(bo, 0),
                (api.gbm_bo_get_modifier)(bo),
                (api.gbm_bo_get_plane_count)(bo),
            )
        };
        let fd = (raw_fd >= 0).then(|| {
            // SAFETY: `gbm_bo_get_fd` returns a new fd the caller owns.
            unsafe { OwnedFd::from_raw_fd(raw_fd) }
        });
        let Some(fd) = fd.filter(|_| planes == 1) else {
            // SAFETY: the buffer was made above and nothing else holds it.
            unsafe { (api.gbm_bo_destroy)(bo) };
            return Err(format!("GBM's linear buffer isn't one exportable plane (planes={planes})"));
        };
        if modifier != MOD_LINEAR {
            // SAFETY: the buffer was made above and nothing else holds it.
            unsafe { (api.gbm_bo_destroy)(bo) };
            return Err(format!("GBM returned non-linear modifier {modifier:#018x} for linear buffer"));
        }
        if u64::from(stride) < u64::from(width) * 4 {
            // SAFETY: the buffer was made above and nothing else holds it.
            unsafe { (api.gbm_bo_destroy)(bo) };
            return Err(format!("GBM linear buffer stride {stride} can't hold {width} pixels"));
        }
        if i32::try_from(width).is_err()
            || i32::try_from(height).is_err()
            || i32::try_from(stride).is_err()
            || i32::try_from(offset).is_err()
        {
            // SAFETY: the buffer was made above and nothing else holds it.
            unsafe { (api.gbm_bo_destroy)(bo) };
            return Err(format!("GBM linear buffer layout exceeds EGLint bounds ({width}x{height} stride={stride} off={offset})"));
        }
        let plane = egl::Plane { fd: fd.as_raw_fd(), stride, offset, modifier: MOD_LINEAR };
        let image = egl.import(plane, width, height, ARGB8888);
        let egl_err = image.is_null().then(|| egl.last_error());
        let (mut texture, mut framebuffer) = (0, 0);
        // SAFETY: GL calls on the current context over the image made above.
        let complete = !image.is_null()
            && unsafe {
                while (api.get_error)() != egl::NO_ERROR {}
                (api.gen_textures)(1, &mut texture);
                (api.bind_texture)(egl::TEXTURE_2D, texture);
                (api.image_target_texture)(egl::TEXTURE_2D, image);
                (api.gen_framebuffers)(1, &mut framebuffer);
                (api.bind_framebuffer)(egl::DRAW_FRAMEBUFFER, framebuffer);
                (api.framebuffer_texture_2d)(egl::DRAW_FRAMEBUFFER, egl::COLOR_ATTACHMENT0, egl::TEXTURE_2D, texture, 0);
                let ok = (api.get_error)() == egl::NO_ERROR
                    && (api.check_framebuffer_status)(egl::DRAW_FRAMEBUFFER) == egl::FRAMEBUFFER_COMPLETE;
                (api.bind_framebuffer)(egl::DRAW_FRAMEBUFFER, 0);
                (api.bind_texture)(egl::TEXTURE_2D, 0);
                ok
            };
        let slot = Slot { bo, fd, image, texture, framebuffer, holds: Holds::Free };
        if !complete {
            slot.destroy(egl, true);
            return Err(match egl_err {
                Some(code) => format!("EGL can't import a linear buffer (egl={code:#x} stride={stride} off={offset})"),
                None => "EGL can't render to a linear buffer".into(),
            });
        }
        Ok((slot, (stride, offset, MOD_LINEAR)))
    }

    fn destroy(self, egl: &egl::Egl, current: bool) {
        // SAFETY: the slot's GL objects, image and buffer were made in `new` on this context,
        // and are freed once here. `self.fd` closes on drop.
        unsafe {
            if current {
                if self.framebuffer != 0 {
                    (egl.api.delete_framebuffers)(1, &self.framebuffer);
                }
                if self.texture != 0 {
                    (egl.api.delete_textures)(1, &self.texture);
                }
            }
            if !self.image.is_null() {
                (egl.api.destroy_image)(egl.display, self.image);
            }
            (egl.api.gbm_bo_destroy)(self.bo);
        }
    }
}

// SAFETY: only CEF's UI thread touches these, behind the tab's mutex.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new(gpu: &Arc<Gpu>, (width, height): (u32, u32)) -> Result<Self, String> {
        let egl = &gpu.egl;
        let mut buffers = Buffers {
            gpu: gpu.clone(),
            pool: POOLS.fetch_add(1, Ordering::Relaxed),
            size: (width, height),
            layout: (0, 0, 0),
            slots: Vec::with_capacity(SLOTS),
        };
        for i in 0..SLOTS {
            let (slot, layout) = Slot::new(egl, width, height)?;
            if i == 0 {
                buffers.layout = layout;
            } else if layout != buffers.layout {
                slot.destroy(egl, true);
                return Err(format!(
                    "GBM linear pool slot {i} layout mismatch: stride={} off={} mod={:#018x} vs stride={} off={} mod={:#018x}",
                    layout.0, layout.1, layout.2, buffers.layout.0, buffers.layout.1, buffers.layout.2,
                ));
            }
            buffers.slots.push(slot);
        }
        trace::log_pool(buffers.pool, buffers.slots.len(), buffers.size, buffers.layout);
        Ok(buffers)
    }

    /// The set as the app receives it, with copies of the buffers' descriptors.
    fn pool(&self) -> Result<Pool, String> {
        let fds = self.slots.iter().map(|s| s.fd.try_clone()).collect::<Result<Vec<_>, _>>().map_err(|e| format!("dup dmabuf: {e}"))?;
        let (stride, offset, modifier) = self.layout;
        Ok(Pool { id: self.pool, width: self.size.0, height: self.size.1, stride, offset, modifier, fds })
    }

    /// Copies `source` into buffer `slot`, finished on the GPU when this returns.
    fn copy(&self, source: &Source, slot: usize) -> Result<(), String> {
        let (sx, sy) = (source.crop.x as i32, source.crop.y as i32);
        let (w, h) = (self.size.0 as i32, self.size.1 as i32);
        let target = self.slots[slot].framebuffer;
        let mut gl_err = egl::NO_ERROR;
        let bound = source.bound(|api| {
            // SAFETY: GL calls on the current context; the slot's framebuffer lives as long as it.
            unsafe {
                (api.bind_framebuffer)(egl::DRAW_FRAMEBUFFER, target);
                (api.blit_framebuffer)(sx, sy, sx + w, sy + h, 0, 0, w, h, egl::COLOR_BUFFER_BIT, egl::NEAREST);
                gl_err = (api.get_error)();
                (api.bind_framebuffer)(egl::DRAW_FRAMEBUFFER, 0);
            }
        });
        if !bound || gl_err != egl::NO_ERROR {
            return Err(if !bound {
                "GL couldn't read Chromium's frame".into()
            } else {
                format!("GL blitFramebuffer failed ({gl_err:#x})")
            });
        }
        if !self.gpu.egl.finish() {
            return Err("the GPU couldn't copy Chromium's frame".into());
        }
        self.verify_copy(slot)?;
        Ok(())
    }

    /// One-time probe on the first copied dmabuf frame: every engine browser paints over opaque
    /// `BASE_COLOR`, so all-zero sampled pixels (alpha 0 everywhere) mean the GPU blit did not
    /// receive Chromium's pixels. Once a non-zero pixel is observed (or the driver rejects the
    /// readback probe), subsequent frames skip the probe with zero readback cost.
    fn verify_copy(&self, slot: usize) -> Result<(), String> {
        if self.gpu.verified_copy.load(Ordering::Acquire) {
            return Ok(());
        }
        let (w, h) = (self.size.0 as i32, self.size.1 as i32);
        let (rx, by) = ((w - 1).max(0), (h - 1).max(0));
        let points = [(0, 0), (rx, 0), (0, by), (rx, by), (w / 2, h / 2)];
        let api = &self.gpu.egl.api;
        let mut any_nonzero = false;
        let mut gl_err = egl::NO_ERROR;
        // SAFETY: GLES 3 `READ_FRAMEBUFFER` + 1x1 `GL_RGBA/GL_UNSIGNED_BYTE` read on the current
        // context over `self.slots[slot].framebuffer`, which is live for this call.
        unsafe {
            for _ in 0..16 {
                if (api.get_error)() == egl::NO_ERROR {
                    break;
                }
            }
            (api.bind_framebuffer)(egl::READ_FRAMEBUFFER, self.slots[slot].framebuffer);
            for (px, py) in points {
                let mut rgba = [0u8; 4];
                (api.read_pixels)(px, py, 1, 1, egl::RGBA, egl::UNSIGNED_BYTE, rgba.as_mut_ptr().cast());
                gl_err = (api.get_error)();
                if gl_err != egl::NO_ERROR {
                    break;
                }
                if rgba != [0, 0, 0, 0] {
                    any_nonzero = true;
                    break;
                }
            }
            (api.bind_framebuffer)(egl::READ_FRAMEBUFFER, 0);
        }
        if gl_err != egl::NO_ERROR {
            self.gpu.verified_copy.store(true, Ordering::Release);
            return Ok(());
        }
        if !any_nonzero {
            return Err("GL dmabuf copy returned an empty frame".into());
        }
        self.gpu.verified_copy.store(true, Ordering::Release);
        Ok(())
    }

    fn free_slot(&self) -> Option<usize> {
        self.slots.iter().position(|s| s.holds == Holds::Free)
    }
}

impl Drop for Buffers {
    fn drop(&mut self) {
        let egl = &self.gpu.egl;
        let current = egl.make_current();
        for slot in self.slots.drain(..) {
            slot.destroy(egl, current);
        }
    }
}

/// How a tab's frames reach the app.
pub enum State {
    /// No buffers: the next paint makes them (the first paint, and after a resize, a new app
    /// connection or the tab being hidden).
    Empty,
    /// Buffers the app has; `owed` when a frame was dropped with every buffer unread.
    Shared { buffers: Buffers, owed: Owed },
    /// The app can't use the buffers: frames are read back to BGRA paints.
    Readback,
    /// Producer allocation, copy, or readback failed; waiting for tabs to reopen without shared
    /// textures.
    Failed,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Owed {
    Nothing,
    Repaint,
}

pub enum Event {
    /// New buffers for the tab's size, and their pool for the app.
    Made(Buffers, Pool),
    Copied { slot: usize, frame_id: u64 },
    /// A frame came with every buffer unread.
    Full,
    /// The app has read `frame_id`, and every earlier frame, of pool `pool`.
    Read { pool: u64, frame_id: u64 },
    /// The tab was hidden, or a new app connected: the buffers go.
    Released,
    /// The app rejected imported dmabufs: read frames back from now on.
    ReadBack,
    /// The engine couldn't allocate, copy, or read frames: reopen tabs without shared textures.
    ProducerFailed(String),
}

pub enum Effect {
    SendPool(Pool),
    SendFrame { pool: u64, slot: usize, frame_id: u64 },
    SendBgra(Paint),
    Repaint,
    Failed(Failure),
}

/// Why frames can't come as dmabufs.
#[derive(Debug)]
pub enum Failure {
    /// The app couldn't import the engine's dmabufs: try reading frames back first.
    Share(String),
    /// The engine couldn't allocate, copy, or read frames: reopen tabs without shared textures.
    Read(String),
}

pub fn step(state: &mut State, event: Event) -> Vec<Effect> {
    match event {
        Event::Made(buffers, pool) => {
            *state = State::Shared { buffers, owed: Owed::Nothing };
            vec![Effect::SendPool(pool)]
        }
        Event::Copied { slot, frame_id } => match state {
            State::Shared { buffers, .. } => {
                buffers.slots[slot].holds = Holds::Unread(frame_id);
                vec![Effect::SendFrame { pool: buffers.pool, slot, frame_id }]
            }
            State::Empty | State::Readback | State::Failed => Vec::new(),
        },
        Event::Full => {
            if let State::Shared { owed, .. } = state {
                *owed = Owed::Repaint;
            }
            Vec::new()
        }
        Event::Read { pool, frame_id } => match state {
            State::Shared { buffers, owed } if buffers.pool == pool => {
                // The app shows only the newest frame, so a read of a frame frees every earlier one.
                for slot in &mut buffers.slots {
                    if matches!(slot.holds, Holds::Unread(f) if f <= frame_id) {
                        slot.holds = Holds::Free;
                    }
                }
                if *owed == Owed::Repaint && buffers.free_slot().is_some() {
                    *owed = Owed::Nothing;
                    vec![Effect::Repaint]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        },
        Event::Released => {
            if let State::Shared { .. } = state {
                *state = State::Empty;
            }
            Vec::new()
        }
        Event::ReadBack => match state {
            State::Empty | State::Shared { .. } => {
                *state = State::Readback;
                vec![Effect::Repaint]
            }
            State::Readback | State::Failed => Vec::new(),
        },
        Event::ProducerFailed(reason) => match state {
            State::Failed => Vec::new(),
            State::Empty | State::Shared { .. } | State::Readback => {
                *state = State::Failed;
                vec![Effect::Failed(Failure::Read(reason))]
            }
        },
    }
}

/// One tab's frames.
pub struct TabFrames {
    gpu: Arc<Gpu>,
    state: State,
    repaint: RepaintNeed,
    last_trace: Option<trace::FrameSignature>,
}

impl TabFrames {
    pub fn new(gpu: Arc<Gpu>, read_back: bool) -> Self {
        Self {
            gpu,
            state: if read_back { State::Readback } else { State::Empty },
            repaint: RepaintNeed::Idle,
            last_trace: None,
        }
    }

    pub fn on_resize(&mut self) {
        step_repaint(&mut self.repaint, RepaintEvent::Resized);
    }

    pub fn clear_repaint(&mut self) {
        step_repaint(&mut self.repaint, RepaintEvent::Cleared);
    }

    pub fn wake_at(&self, now: std::time::Instant, slot_retry: std::time::Duration) -> Option<std::time::Instant> {
        self.repaint.wake_at(now, slot_retry)
    }

    pub fn poll_repaint(&mut self, now: std::time::Instant) -> bool {
        step_repaint(&mut self.repaint, RepaintEvent::Poll { now, has_free_slot: true })
            == RepaintEffect::Invalidate
    }

    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        if matches!(event, Event::Released | Event::ReadBack | Event::ProducerFailed(_)) {
            step_repaint(&mut self.repaint, RepaintEvent::Cleared);
        }
        step(&mut self.state, event)
    }

    /// CEF painted frame `frame_id` (its buffer valid during this call only).
    pub fn paint(&mut self, info: &AcceleratedPaintInfo, frame_id: u64) -> Vec<Effect> {
        self.gpu.note_accelerated_paint();
        if matches!(self.state, State::Failed) {
            return Vec::new();
        }
        let coded_w = info.extra.coded_size.width.max(0) as u32;
        let coded_h = info.extra.coded_size.height.max(0) as u32;
        let kind = classify(info, coded_w, coded_h);
        let traced = trace::log_frame_if_changed(&mut self.last_trace, info, frame_id, kind);
        if trace_enabled() && kind != PaintFrame::Full {
            eprintln!(
                "browser-frame id={} kind={kind:?} coded={}x{} content=({},{},{}x{}) has_src={} src={}x{}",
                frame_id,
                coded_w,
                coded_h,
                info.extra.content_rect.x,
                info.extra.content_rect.y,
                info.extra.content_rect.width,
                info.extra.content_rect.height,
                info.extra.has_source_size,
                info.extra.source_size.width,
                info.extra.source_size.height,
            );
        }
        let (crop, was_fallback) = match kind {
            PaintFrame::Full => (FrameRect { x: 0, y: 0, width: coded_w, height: coded_h }, false),
            PaintFrame::Cropped(rect) => (rect, false),
            PaintFrame::ScaledDrop => {
                if step_repaint(&mut self.repaint, RepaintEvent::SkippedTransient { now: Instant::now() })
                    != RepaintEffect::PresentFallback
                {
                    return Vec::new();
                }
                (FrameRect { x: 0, y: 0, width: coded_w, height: coded_h }, true)
            }
        };
        let gpu = self.gpu.clone();
        let (source, sync) = match Source::import(&gpu, info, crop) {
            Ok(imported) => imported,
            Err(e) => return self.step(Event::ProducerFailed(e)),
        };
        trace::log_acquire(frame_id, sync, traced);
        let out_size = (source.crop.width, source.crop.height);
        let mut effects = Vec::new();
        match &self.state {
            State::Readback => {
                return match source.read_back(frame_id) {
                    Ok(paint) => {
                        if !was_fallback {
                            step_repaint(&mut self.repaint, RepaintEvent::Delivered);
                        }
                        vec![Effect::SendBgra(paint)]
                    }
                    Err(e) => self.step(Event::ProducerFailed(e)),
                };
            }
            State::Failed => return Vec::new(),
            State::Shared { buffers, .. } if buffers.size == out_size => {}
            State::Shared { .. } | State::Empty => {
                // The old buffers go first, so a resize never holds two sets.
                self.state = State::Empty;
                match Buffers::new(&gpu, out_size).and_then(|b| b.pool().map(|p| (b, p))) {
                    Ok((buffers, pool)) => effects.extend(self.step(Event::Made(buffers, pool))),
                    Err(e) => return self.step(Event::ProducerFailed(e)),
                }
            }
        }
        let State::Shared { buffers, .. } = &self.state else { return effects };
        let Some(slot) = buffers.free_slot() else {
            effects.extend(self.step(Event::Full));
            return effects;
        };
        match buffers.copy(&source, slot) {
            Ok(()) => {
                if !was_fallback {
                    step_repaint(&mut self.repaint, RepaintEvent::Delivered);
                }
                effects.extend(self.step(Event::Copied { slot, frame_id }));
            }
            Err(e) => return self.step(Event::ProducerFailed(e)),
        }
        effects
    }
}

/// Runs tab `tab_id`'s effects: messages to the app, repaints, and failures for the engine.
pub fn run(effects: Vec<Effect>, tab_id: u64, out: &Output, host: Option<&BrowserHost>, failed: &dyn Fn(Failure)) {
    for effect in effects {
        match effect {
            Effect::SendPool(p) => {
                let msg = EngineMsg::DmabufPool {
                    tab_id,
                    pool: p.id,
                    buffers: p.fds.len() as u32,
                    width: p.width,
                    height: p.height,
                    stride: p.stride,
                    offset: p.offset,
                    modifier: p.modifier,
                };
                let _ = out.send_with(msg, p.fds);
            }
            Effect::SendFrame { pool, slot, frame_id } => {
                let _ = out.send(EngineMsg::DmabufFrame { tab_id, frame_id, pool, slot: slot as u32 });
            }
            Effect::SendBgra(paint) => out.paint(tab_id, paint),
            Effect::Repaint => {
                if let Some(host) = host {
                    host.invalidate(PaintElementType::default());
                }
            }
            Effect::Failed(failure) => failed(failure),
        }
    }
}

/// How the engine's frames reach the app. It starts with dmabufs when the app asked for them
/// and the engine's EGL context came up. When the app can't use them, frames are read back to
/// BGRA paints; when Chromium's own frames can't be read, tabs are opened again without shared
/// textures, painting BGRA on the CPU path. Both last for the engine's life.
pub enum Transport {
    Dmabuf(Arc<Gpu>),
    Readback(Arc<Gpu>),
    Bgra,
}

pub enum TransportEffect {
    /// Every tab reads its frames back from now on.
    ReadBackTabs,
    /// Open every tab again without shared textures.
    ReopenTabs,
}

impl Transport {
    pub fn step(&mut self, failure: Failure) -> Option<TransportEffect> {
        let (next, effect) = match (&*self, failure) {
            (Transport::Dmabuf(gpu), Failure::Share(reason)) => {
                eprintln!("browser engine: transport=readback ({reason})");
                (Transport::Readback(gpu.clone()), TransportEffect::ReadBackTabs)
            }
            (Transport::Dmabuf(_) | Transport::Readback(_), Failure::Read(reason)) => {
                eprintln!("browser engine: transport=bgra ({reason})");
                (Transport::Bgra, TransportEffect::ReopenTabs)
            }
            (Transport::Readback(_), Failure::Share(_)) | (Transport::Bgra, _) => return None,
        };
        *self = next;
        Some(effect)
    }

    /// Whether any `OnAcceleratedPaint` callback has arrived on this transport (always true once
    /// in direct BGRA mode).
    pub fn seen_accelerated_paint(&self) -> bool {
        match self {
            Transport::Dmabuf(gpu) | Transport::Readback(gpu) => gpu.seen_accelerated_paint(),
            Transport::Bgra => true,
        }
    }

    /// A new tab's frames: None when it paints without shared textures.
    pub fn frames(&self) -> Option<TabFrames> {
        match self {
            Transport::Dmabuf(gpu) => Some(TabFrames::new(gpu.clone(), false)),
            Transport::Readback(gpu) => Some(TabFrames::new(gpu.clone(), true)),
            Transport::Bgra => None,
        }
    }
}
