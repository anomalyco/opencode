//! Shared linear `ARGB8888` GBM buffer allocator, dmabuf slot ring, and direct CPU BGRA upload
//! (`Transport::BgraDmabuf`).
//!
//! When CEF's `OnAcceleratedPaint` hands back implicit `DRM_FORMAT_MOD_INVALID` buffers (AMD/Mesa
//! under X11 Ozone, #1681 / #2640) or under Wayland Ozone (`shared_texture_enabled = 0`), writing
//! `OnPaint`'s linear BGRA slice directly into our verified linear dmabuf ring avoids base64
//! encoding, ~11 MiB JSON socket writes, and per-frame Vulkan texture reallocation while reusing
//! the exact existing `DmabufPool` / `DmabufFrame` / `FrameRead` protocol.

use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::sync::acquire;
use super::{ARGB8888, Effect, Event, Failure, Gpu, MOD_LINEAR, Owed, POOLS, Pool, SLOTS, State, TabFrames, egl, trace};
use crate::frame_crop::RepaintNeed;
use crate::output::Paint;

/// Verified single-plane linear `ARGB8888` GBM buffer object and its exported dmabuf fd.
pub(super) struct LinearBo {
    pub(super) bo: egl::Bo,
    pub(super) fd: OwnedFd,
    pub(super) stride: u32,
    pub(super) offset: u32,
}

impl LinearBo {
    #[allow(unsafe_code)]
    pub(super) fn alloc(egl: &egl::Egl, width: u32, height: u32) -> Result<Self, String> {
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
        let fail = |fd: Option<OwnedFd>, msg: String| -> Result<Self, String> {
            drop(fd);
            // SAFETY: `bo` was made above and nothing else holds it.
            unsafe { (api.gbm_bo_destroy)(bo) };
            Err(msg)
        };
        let Some(fd) = fd.filter(|_| planes == 1) else {
            return fail(None, format!("GBM's linear buffer isn't one exportable plane (planes={planes})"));
        };
        if modifier != MOD_LINEAR {
            return fail(Some(fd), format!("GBM returned non-linear modifier {modifier:#018x} for linear buffer"));
        }
        if u64::from(stride) < u64::from(width) * 4 {
            return fail(Some(fd), format!("GBM linear buffer stride {stride} can't hold {width} pixels"));
        }
        Ok(Self { bo, fd, stride, offset })
    }

    pub(super) fn layout(&self) -> (u32, u32, u64) {
        (self.stride, self.offset, MOD_LINEAR)
    }

    #[allow(unsafe_code)]
    pub(super) fn destroy(self, egl: &egl::Egl) {
        drop(self.fd);
        // SAFETY: `self.bo` was created in `LinearBo::alloc` on this GBM device and is freed once.
        unsafe { (egl.api.gbm_bo_destroy)(self.bo) };
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Holds {
    Free,
    Unread(u64),
}

/// Shared pool metadata and free/unread slot tracking across GPU-blit and CPU-upload dmabuf rings.
pub(super) struct DmabufRing {
    pub(super) pool: u64,
    pub(super) size: (u32, u32),
    pub(super) layout: (u32, u32, u64),
    holds: [Holds; SLOTS],
}

impl DmabufRing {
    pub(super) fn new(size: (u32, u32)) -> Self {
        Self { pool: POOLS.fetch_add(1, Ordering::Relaxed), size, layout: (0, 0, 0), holds: [Holds::Free; SLOTS] }
    }

    pub(super) fn check_slot_layout(&mut self, i: usize, layout: (u32, u32, u64)) -> Result<(), String> {
        if i == 0 {
            self.layout = layout;
            Ok(())
        } else if layout == self.layout {
            Ok(())
        } else {
            Err(format!(
                "GBM linear pool slot {i} layout mismatch: stride={} off={} mod={:#018x} vs stride={} off={} mod={:#018x}",
                layout.0, layout.1, layout.2, self.layout.0, self.layout.1, self.layout.2,
            ))
        }
    }

    pub(super) fn pool<'a>(&self, fds: impl IntoIterator<Item = &'a OwnedFd>) -> Result<Pool, String> {
        let fds = fds.into_iter().map(OwnedFd::try_clone).collect::<Result<Vec<_>, _>>().map_err(|e| format!("dup dmabuf: {e}"))?;
        let (stride, offset, modifier) = self.layout;
        Ok(Pool { id: self.pool, width: self.size.0, height: self.size.1, stride, offset, modifier, fds })
    }

    pub(super) fn free_slot(&self) -> Option<usize> {
        self.holds.iter().position(|&h| h == Holds::Free)
    }

    pub(super) fn mark_unread(&mut self, slot: usize, frame_id: u64) -> Effect {
        self.holds[slot] = Holds::Unread(frame_id);
        Effect::SendFrame { pool: self.pool, slot, frame_id }
    }

    pub(super) fn on_read(&mut self, pool: u64, frame_id: u64, accepted: bool, owed: &mut Owed) -> Vec<Effect> {
        if self.pool != pool {
            return Vec::new();
        }
        for h in &mut self.holds {
            let release = match *h {
                Holds::Unread(f) if accepted => f <= frame_id,
                Holds::Unread(f) => f == frame_id,
                Holds::Free => false,
            };
            if release {
                *h = Holds::Free;
            }
        }
        if *owed == Owed::Repaint && self.free_slot().is_some() {
            *owed = Owed::Nothing;
            vec![Effect::Repaint]
        } else {
            Vec::new()
        }
    }
}

pub(super) fn alloc_slots<S>(
    size: (u32, u32),
    mut make: impl FnMut(u32, u32) -> Result<(S, (u32, u32, u64)), String>,
    mut destroy: impl FnMut(S),
) -> Result<(DmabufRing, Vec<S>), String> {
    let mut ring = DmabufRing::new(size);
    let mut slots = Vec::with_capacity(SLOTS);
    for i in 0..SLOTS {
        match make(size.0, size.1).and_then(|(s, l)| match ring.check_slot_layout(i, l) {
            Ok(()) => Ok(s),
            Err(e) => {
                destroy(s);
                Err(e)
            }
        }) {
            Ok(s) => slots.push(s),
            Err(e) => {
                slots.into_iter().for_each(&mut destroy);
                return Err(e);
            }
        }
    }
    Ok((ring, slots))
}

#[repr(C)]
struct DmaBufSync {
    flags: u64,
}

const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;
const DMA_BUF_SYNC_WRITE: u64 = 2;
const DMA_BUF_SYNC_START: u64 = 0;
const DMA_BUF_SYNC_END: u64 = 4;

#[allow(unsafe_code)]
fn sync_write(fd: i32, phase: u64) -> Result<(), String> {
    let mut arg = DmaBufSync { flags: phase | DMA_BUF_SYNC_WRITE };
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        // SAFETY: `fd` is an owned live dmabuf descriptor and `arg` matches `struct dma_buf_sync`.
        if unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC as _, &mut arg) } == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        let raw = err.raw_os_error();
        if matches!(raw, Some(libc::EINTR | libc::EAGAIN)) {
            if Instant::now() >= deadline {
                return Err("timed out syncing dmabuf for CPU write".into());
            }
            if raw == Some(libc::EAGAIN) {
                std::thread::yield_now();
            }
            continue;
        }
        return Err(format!("DMA_BUF_IOCTL_SYNC failed: {err}"));
    }
}

/// Copies tightly packed top-down BGRA rows (`width * 4` bytes/row) into a linear destination
/// buffer whose row pitch is `dst_stride` bytes (`dst_stride >= width * 4`).
///
/// # Safety
/// `dst` must be writable for `(height - 1) * dst_stride + width * 4` bytes and non-overlapping
/// with `src`. `src.len()` must equal `width * height * 4`.
#[allow(unsafe_code)]
unsafe fn copy_bgra_rows(src: &[u8], width: u32, height: u32, dst: *mut u8, dst_stride: u32) {
    let row_bytes = (width as usize) * 4;
    let stride = dst_stride as usize;
    if stride == row_bytes {
        // SAFETY: caller guarantees `dst` holds `height * row_bytes == src.len()` writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len()) };
        return;
    }
    for y in 0..(height as usize) {
        // SAFETY: each row lies inside `src` and `dst` per caller contract.
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr().add(y * row_bytes), dst.add(y * stride), row_bytes) };
    }
}

enum Mapping {
    Mmap { ptr: *mut u8, len: usize },
    GbmMap,
}

struct CpuSlot {
    raw: LinearBo,
    mapping: Mapping,
}

impl CpuSlot {
    #[allow(unsafe_code)]
    fn new(egl: &egl::Egl, width: u32, height: u32) -> Result<(Self, (u32, u32, u64)), String> {
        if cfg!(not(target_endian = "little")) {
            return Err("CPU dmabuf upload requires little-endian byte order".into());
        }
        if width == 0 || height == 0 {
            return Err("zero-sized linear BGRA buffer".into());
        }
        let raw = LinearBo::alloc(egl, width, height)?;
        let (stride, offset) = (raw.stride, raw.offset);
        let needed = u64::from(stride).checked_mul(u64::from(height)).and_then(|p| p.checked_add(u64::from(offset)));
        let Some((needed, map_len)) = needed.and_then(|n| Some((n, usize::try_from(n).ok()?))) else {
            raw.destroy(egl);
            return Err(format!("GBM linear BGRA buffer layout invalid ({width}x{height} stride={stride} off={offset})"));
        };
        // SAFETY: `lseek` on the owned dmabuf fd verifies its backing size matches Rune's check.
        let file_len = unsafe {
            let end = libc::lseek(raw.fd.as_raw_fd(), 0, libc::SEEK_END);
            let _ = libc::lseek(raw.fd.as_raw_fd(), 0, libc::SEEK_SET);
            end
        };
        if file_len < 0 || (file_len as u64) < needed {
            raw.destroy(egl);
            return Err(format!("GBM linear BGRA dmabuf size {file_len} can't hold {needed} bytes"));
        }
        let mapping = match try_mmap(raw.fd.as_raw_fd(), map_len) {
            Ok(m) => m,
            Err(mmap_err) => match probe_gbm_map(egl, raw.bo, width, height) {
                Ok(()) => Mapping::GbmMap,
                Err(gbm_err) => {
                    raw.destroy(egl);
                    return Err(format!("couldn't map linear dmabuf ({mmap_err}; {gbm_err})"));
                }
            },
        };
        let layout = raw.layout();
        Ok((Self { raw, mapping }, layout))
    }

    #[allow(unsafe_code)]
    fn write(&self, egl: &egl::Egl, width: u32, height: u32, bgra: &[u8]) -> Result<(), String> {
        let fd = self.raw.fd.as_raw_fd();
        match self.mapping {
            Mapping::Mmap { ptr, len } => {
                debug_assert!((self.raw.offset as usize) + (self.raw.stride as usize) * (height as usize) <= len);
                sync_write(fd, DMA_BUF_SYNC_START)?;
                // SAFETY: `CpuSlot::new` verified `offset + stride * height <= len` and
                // `stride >= width * 4`; caller verified `bgra.len() == width * height * 4`.
                unsafe { copy_bgra_rows(bgra, width, height, ptr.add(self.raw.offset as usize), self.raw.stride) };
                sync_write(fd, DMA_BUF_SYNC_END)
            }
            Mapping::GbmMap => {
                let mut map_stride = 0u32;
                let mut map_data: *mut c_void = std::ptr::null_mut();
                let ptr = egl.bo_map(self.raw.bo, width, height, egl::GBM_BO_TRANSFER_WRITE, &mut map_stride, &mut map_data);
                if ptr.is_null() {
                    return Err("gbm_bo_map failed for BGRA upload".into());
                }
                if u64::from(map_stride) < u64::from(width) * 4 {
                    egl.bo_unmap(self.raw.bo, map_data);
                    return Err(format!("gbm_bo_map stride {map_stride} can't hold {width} pixels"));
                }
                // SAFETY: `gbm_bo_map` returned a writable mapping for `(0, 0, width, height)`
                // with row pitch `map_stride >= width * 4`.
                unsafe { copy_bgra_rows(bgra, width, height, ptr.cast::<u8>(), map_stride) };
                egl.bo_unmap(self.raw.bo, map_data);
                acquire(fd).map(|_| ())
            }
        }
    }

    #[allow(unsafe_code)]
    fn destroy(self, egl: &egl::Egl) {
        if let Mapping::Mmap { ptr, len } = self.mapping {
            // SAFETY: `ptr` and `len` came from `libc::mmap` in `try_mmap`.
            unsafe { libc::munmap(ptr.cast::<c_void>(), len) };
        }
        self.raw.destroy(egl);
    }
}

#[allow(unsafe_code)]
fn try_mmap(fd: i32, len: usize) -> Result<Mapping, String> {
    // SAFETY: `fd` is a valid linear dmabuf descriptor of length >= `len`.
    let raw = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
    if raw == libc::MAP_FAILED {
        return Err(format!("mmap: {}", std::io::Error::last_os_error()));
    }
    if let Err(err) = sync_write(fd, DMA_BUF_SYNC_START).and_then(|()| sync_write(fd, DMA_BUF_SYNC_END)) {
        // SAFETY: `raw` came from `libc::mmap` above.
        unsafe { libc::munmap(raw, len) };
        return Err(err);
    }
    Ok(Mapping::Mmap { ptr: raw.cast::<u8>(), len })
}

fn probe_gbm_map(egl: &egl::Egl, bo: egl::Bo, width: u32, height: u32) -> Result<(), String> {
    if !egl.can_bo_map() {
        return Err("gbm_bo_map unavailable".into());
    }
    let mut map_stride = 0u32;
    let mut map_data: *mut c_void = std::ptr::null_mut();
    let ptr = egl.bo_map(bo, width, height, egl::GBM_BO_TRANSFER_WRITE, &mut map_stride, &mut map_data);
    if ptr.is_null() {
        return Err(format!("gbm_bo_map: {}", std::io::Error::last_os_error()));
    }
    egl.bo_unmap(bo, map_data);
    if u64::from(map_stride) < u64::from(width) * 4 {
        return Err(format!("gbm_bo_map stride {map_stride} < {}", u64::from(width) * 4));
    }
    Ok(())
}

/// A tab's CPU-writable linear `ARGB8888` dmabuf ring (`Transport::BgraDmabuf`).
pub struct CpuBuffers {
    gpu: Arc<Gpu>,
    pub(super) ring: DmabufRing,
    slots: Vec<CpuSlot>,
}

// SAFETY: only CEF's UI thread touches these, behind the tab's mutex.
unsafe impl Send for CpuBuffers {}

impl CpuBuffers {
    pub(super) fn new(gpu: &Arc<Gpu>, size: (u32, u32)) -> Result<Self, String> {
        let egl = &gpu.egl;
        let (ring, slots) = alloc_slots(size, |w, h| CpuSlot::new(egl, w, h), |s| s.destroy(egl))?;
        let mode = match (
            slots.iter().all(|s| matches!(s.mapping, Mapping::Mmap { .. })),
            slots.iter().all(|s| matches!(s.mapping, Mapping::GbmMap)),
        ) {
            (true, _) => "mmap",
            (_, true) => "gbm_map",
            _ => "mixed",
        };
        trace::log_cpu_pool(ring.pool, slots.len(), mode, ring.size, ring.layout);
        Ok(Self { gpu: gpu.clone(), ring, slots })
    }

    pub(super) fn pool(&self) -> Result<Pool, String> {
        self.ring.pool(self.slots.iter().map(|s| &s.raw.fd))
    }

    pub(super) fn write_bgra(&self, slot: usize, bgra: &[u8]) -> Result<(), String> {
        let (w, h) = self.ring.size;
        let expected = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "BGRA frame dimensions overflow".to_owned())?;
        if bgra.len() != expected {
            return Err(format!("BGRA frame size {} != expected {expected}", bgra.len()));
        }
        self.slots[slot].write(&self.gpu.egl, w, h, bgra)
    }
}

impl Drop for CpuBuffers {
    fn drop(&mut self) {
        let egl = &self.gpu.egl;
        for slot in self.slots.drain(..) {
            slot.destroy(egl);
        }
    }
}

impl TabFrames {
    /// Creates a tab frame ring for direct CPU BGRA uploads (`Transport::BgraDmabuf`).
    pub fn new_cpu(gpu: Arc<Gpu>) -> Self {
        Self { gpu, state: State::CpuEmpty, repaint: RepaintNeed::Idle, accepted_frame: false, last_trace: None }
    }

    /// Uploads a tightly packed top-down BGRA `OnPaint` slice into a free linear dmabuf slot.
    pub fn paint_cpu(&mut self, width: u32, height: u32, bgra: &[u8], frame_id: u64) -> Option<Vec<Effect>> {
        if width == 0 || height == 0 {
            return None;
        }
        let fail_open = |this: &mut Self, reason: String| -> Vec<Effect> {
            this.state = State::Failed;
            vec![
                Effect::SendBgra(Paint { frame_id, width, height, bgra: bgra.to_vec() }),
                Effect::Failed(Failure::Read(reason)),
            ]
        };
        let gpu = self.gpu.clone();
        let mut effects = Vec::new();
        match &self.state {
            State::CpuShared { buffers, .. } if buffers.ring.size == (width, height) => {}
            State::CpuShared { .. } | State::CpuEmpty => {
                self.state = State::CpuEmpty;
                match CpuBuffers::new(&gpu, (width, height)).and_then(|b| b.pool().map(|p| (b, p))) {
                    Ok((buffers, pool)) => effects.extend(self.step(Event::CpuMade(buffers, pool))),
                    Err(e) => return Some(fail_open(self, e)),
                }
            }
            State::Empty | State::Shared { .. } | State::Readback | State::Failed => return None,
        }
        let State::CpuShared { buffers, .. } = &self.state else { return Some(effects) };
        let Some(slot) = buffers.ring.free_slot() else {
            effects.extend(self.step(Event::Full));
            return Some(effects);
        };
        if let Err(e) = buffers.write_bgra(slot, bgra) {
            return Some(fail_open(self, e));
        }
        effects.extend(self.step(Event::Copied { slot, frame_id }));
        Some(effects)
    }
}
