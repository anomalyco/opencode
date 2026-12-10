//! Direct CPU BGRA upload into linear single-plane `ARGB8888` (`DRM_FORMAT_MOD_LINEAR`) GBM
//! dmabufs for Linux `OnPaint` frames (`Transport::BgraDmabuf`).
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
use super::{ARGB8888, Effect, Event, Failure, Gpu, Holds, MOD_LINEAR, POOLS, Pool, SLOTS, State, TabFrames, egl, trace};
use crate::frame_crop::RepaintNeed;
use crate::output::Paint;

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
    let rows = height as usize;
    if stride == row_bytes {
        // SAFETY: caller guarantees `dst` holds `rows * row_bytes == src.len()` writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len()) };
        return;
    }
    for y in 0..rows {
        // SAFETY: each row lies inside `src` and `dst` per caller contract.
        unsafe {
            std::ptr::copy_nonoverlapping(
                src.as_ptr().add(y * row_bytes),
                dst.add(y * stride),
                row_bytes,
            );
        }
    }
}

enum Mapping {
    /// Persistent `PROT_WRITE | MAP_SHARED` dmabuf mapping bracketed by `DMA_BUF_IOCTL_SYNC`.
    Mmap { ptr: *mut u8, len: usize },
    /// Per-frame `gbm_bo_map(GBM_BO_TRANSFER_WRITE)` fallback when direct fd `mmap` is refused
    /// (e.g. read-only PRIME export on older Mesa or non-CPU-mappable VRAM placement).
    GbmMap,
}

struct CpuSlot {
    bo: egl::Bo,
    fd: OwnedFd,
    offset: u32,
    stride: u32,
    mapping: Mapping,
    holds: Holds,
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
        let api = &egl.api;
        let bo = egl.linear_bo(width, height, ARGB8888);
        if bo.is_null() {
            return Err("GBM couldn't make a linear buffer for BGRA upload".into());
        }
        // SAFETY: queries and fd export on the live BO; wrap valid fd immediately so early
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
            // SAFETY: `bo` was just allocated and nothing else holds it.
            unsafe { (api.gbm_bo_destroy)(bo) };
            return Err(format!("GBM linear BGRA buffer isn't one exportable plane (planes={planes})"));
        };
        let min_row = u64::from(width) * 4;
        let needed = u64::from(stride)
            .checked_mul(u64::from(height))
            .and_then(|plane| plane.checked_add(u64::from(offset)));
        let map_len = needed.and_then(|n| usize::try_from(n).ok());
        if modifier != MOD_LINEAR || u64::from(stride) < min_row || map_len.is_none() {
            // SAFETY: `bo` is owned exclusively here.
            unsafe { (api.gbm_bo_destroy)(bo) };
            return Err(format!(
                "GBM linear BGRA buffer layout invalid ({width}x{height} stride={stride} off={offset} mod={modifier:#018x})"
            ));
        }
        let map_len = map_len.unwrap();
        let needed = needed.unwrap();
        // SAFETY: `lseek` on the owned dmabuf fd verifies its backing size matches Rune's check.
        let file_len = unsafe {
            let end = libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END);
            let _ = libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET);
            end
        };
        if file_len < 0 || (file_len as u64) < needed {
            // SAFETY: `bo` is owned exclusively here.
            unsafe { (api.gbm_bo_destroy)(bo) };
            return Err(format!("GBM linear BGRA dmabuf size {file_len} can't hold {needed} bytes"));
        }
        let mapping = match try_mmap(fd.as_raw_fd(), map_len) {
            Ok(m) => m,
            Err(mmap_err) => match probe_gbm_map(egl, bo, width, height) {
                Ok(()) => Mapping::GbmMap,
                Err(gbm_err) => {
                    // SAFETY: `bo` is owned exclusively here.
                    unsafe { (api.gbm_bo_destroy)(bo) };
                    return Err(format!("couldn't map linear dmabuf ({mmap_err}; {gbm_err})"));
                }
            },
        };
        Ok((
            Self { bo, fd, offset, stride, mapping, holds: Holds::Free },
            (stride, offset, MOD_LINEAR),
        ))
    }

    #[allow(unsafe_code)]
    fn write(&self, egl: &egl::Egl, width: u32, height: u32, bgra: &[u8]) -> Result<(), String> {
        let fd = self.fd.as_raw_fd();
        match self.mapping {
            Mapping::Mmap { ptr, len } => {
                debug_assert!(
                    (self.offset as usize) + (self.stride as usize) * (height as usize) <= len
                );
                sync_write(fd, DMA_BUF_SYNC_START)?;
                // SAFETY: `CpuSlot::new` verified `offset + stride * height <= len` and
                // `stride >= width * 4`; caller verified `bgra.len() == width * height * 4`.
                unsafe {
                    copy_bgra_rows(bgra, width, height, ptr.add(self.offset as usize), self.stride);
                }
                sync_write(fd, DMA_BUF_SYNC_END)
            }
            Mapping::GbmMap => {
                let mut map_stride = 0u32;
                let mut map_data: *mut c_void = std::ptr::null_mut();
                let ptr = egl.bo_map(
                    self.bo,
                    width,
                    height,
                    egl::GBM_BO_TRANSFER_WRITE,
                    &mut map_stride,
                    &mut map_data,
                );
                if ptr.is_null() {
                    return Err("gbm_bo_map failed for BGRA upload".into());
                }
                if u64::from(map_stride) < u64::from(width) * 4 {
                    egl.bo_unmap(self.bo, map_data);
                    return Err(format!("gbm_bo_map stride {map_stride} can't hold {width} pixels"));
                }
                // SAFETY: `gbm_bo_map` returned a writable mapping for `(0, 0, width, height)`
                // with row pitch `map_stride >= width * 4`.
                unsafe { copy_bgra_rows(bgra, width, height, ptr.cast::<u8>(), map_stride) };
                egl.bo_unmap(self.bo, map_data);
                // If the driver executed an async staging blit on unmap, wait for its write fence.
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
        drop(self.fd);
        // SAFETY: `self.bo` was created in `CpuSlot::new` on this GBM device and is freed once.
        unsafe { (egl.api.gbm_bo_destroy)(self.bo) };
    }
}

#[allow(unsafe_code)]
fn try_mmap(fd: i32, len: usize) -> Result<Mapping, String> {
    // SAFETY: `fd` is a valid linear dmabuf descriptor of length >= `len`.
    let raw = unsafe {
        libc::mmap(std::ptr::null_mut(), len, libc::PROT_WRITE, libc::MAP_SHARED, fd, 0)
    };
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
    pub(super) pool: u64,
    pub(super) size: (u32, u32),
    layout: (u32, u32, u64),
    slots: Vec<CpuSlot>,
}

// SAFETY: only CEF's UI thread touches these, behind the tab's mutex.
unsafe impl Send for CpuBuffers {}

impl CpuBuffers {
    pub(super) fn new(gpu: &Arc<Gpu>, (width, height): (u32, u32)) -> Result<Self, String> {
        let egl = &gpu.egl;
        let mut buffers = Self {
            gpu: gpu.clone(),
            pool: POOLS.fetch_add(1, Ordering::Relaxed),
            size: (width, height),
            layout: (0, 0, 0),
            slots: Vec::with_capacity(SLOTS),
        };
        for i in 0..SLOTS {
            let (slot, layout) = CpuSlot::new(egl, width, height)?;
            if i == 0 {
                buffers.layout = layout;
            } else if layout != buffers.layout {
                slot.destroy(egl);
                return Err(format!(
                    "GBM linear BGRA pool slot {i} layout mismatch: stride={} off={} mod={:#018x} vs stride={} off={} mod={:#018x}",
                    layout.0, layout.1, layout.2, buffers.layout.0, buffers.layout.1, buffers.layout.2,
                ));
            }
            buffers.slots.push(slot);
        }
        let mode = match (
            buffers.slots.iter().all(|s| matches!(s.mapping, Mapping::Mmap { .. })),
            buffers.slots.iter().all(|s| matches!(s.mapping, Mapping::GbmMap)),
        ) {
            (true, _) => "mmap",
            (_, true) => "gbm_map",
            _ => "mixed",
        };
        trace::log_cpu_pool(buffers.pool, buffers.slots.len(), mode, buffers.size, buffers.layout);
        Ok(buffers)
    }

    pub(super) fn pool(&self) -> Result<Pool, String> {
        let fds = self
            .slots
            .iter()
            .map(|s| s.fd.try_clone())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("dup dmabuf: {e}"))?;
        let (stride, offset, modifier) = self.layout;
        Ok(Pool { id: self.pool, width: self.size.0, height: self.size.1, stride, offset, modifier, fds })
    }

    pub(super) fn write_bgra(&self, slot: usize, bgra: &[u8]) -> Result<(), String> {
        let expected = (self.size.0 as usize)
            .checked_mul(self.size.1 as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "BGRA frame dimensions overflow".to_owned())?;
        if bgra.len() != expected {
            return Err(format!("BGRA frame size {} != expected {expected}", bgra.len()));
        }
        self.slots[slot].write(&self.gpu.egl, self.size.0, self.size.1, bgra)
    }

    pub(super) fn free_slot(&self) -> Option<usize> {
        self.slots.iter().position(|s| s.holds == Holds::Free)
    }

    pub(super) fn mark_unread(&mut self, slot: usize, frame_id: u64) {
        self.slots[slot].holds = Holds::Unread(frame_id);
    }

    pub(super) fn release_through(&mut self, frame_id: u64) {
        for slot in &mut self.slots {
            if matches!(slot.holds, Holds::Unread(f) if f <= frame_id) {
                slot.holds = Holds::Free;
            }
        }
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
        Self { gpu, state: State::CpuEmpty, repaint: RepaintNeed::Idle, last_trace: None }
    }

    /// Uploads a tightly packed top-down BGRA `OnPaint` slice into a free linear dmabuf slot.
    /// Returns `None` when this tab is not using CPU dmabuf upload (caller sends `CpuFrame`).
    /// On pool allocation or write failure, emits BOTH this frame as `Effect::SendBgra` (so no
    /// frame is lost) and `Effect::Failed(Failure::Read)` to disable CPU dmabuf engine-wide.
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
            State::CpuShared { buffers, .. } if buffers.size == (width, height) => {}
            State::CpuShared { .. } | State::CpuEmpty => {
                // Drop old buffers first so a resize never retains two pools simultaneously.
                self.state = State::CpuEmpty;
                match CpuBuffers::new(&gpu, (width, height)).and_then(|b| b.pool().map(|p| (b, p))) {
                    Ok((buffers, pool)) => effects.extend(self.step(Event::CpuMade(buffers, pool))),
                    Err(e) => return Some(fail_open(self, e)),
                }
            }
            State::Empty | State::Shared { .. } | State::Readback | State::Failed => return None,
        }
        let State::CpuShared { buffers, .. } = &self.state else { return Some(effects) };
        let Some(slot) = buffers.free_slot() else {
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
