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
use crate::cpu_transport::{CPU_SHM_MAX_DIRTY_RECTS, DirtySet};
use crate::frame_crop::RepaintNeed;
use crate::output::Paint;

/// Damage coverage percentage (`>= 85%`) at or above which incremental uploads collapse to full.
const FULL_FRAME_COVERAGE_PCT: u64 = 85;
/// Maximum dirty rects mapped individually via `gbm_bo_map` when sparse; larger or denser sets
/// upload their tight union box in one map so write-only staging memory is always fully overwritten.
const GBM_MAX_SPARSE_RECTS: usize = 8;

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

/// Promotes a `DirtySet` to `DirtySet::Full` when its rect count exceeds the cap, its summed area
/// reaches `FULL_FRAME_COVERAGE_PCT` of `(width, height)`, or area arithmetic overflows.
fn promote_if_large(set: DirtySet, width: u32, height: u32) -> DirtySet {
    match set {
        DirtySet::Empty | DirtySet::Full => set,
        DirtySet::Rects(rects) => {
            if rects.is_empty() {
                return DirtySet::Empty;
            }
            if rects.len() > CPU_SHM_MAX_DIRTY_RECTS {
                return DirtySet::Full;
            }
            let Some(full_area) = u64::from(width).checked_mul(u64::from(height)) else {
                return DirtySet::Full;
            };
            let Some(dirty_area) = rects.iter().try_fold(0u64, |acc, r| {
                u64::from(r[2]).checked_mul(u64::from(r[3])).and_then(|area| acc.checked_add(area))
            }) else {
                return DirtySet::Full;
            };
            let too_large = match (dirty_area.checked_mul(100), full_area.checked_mul(FULL_FRAME_COVERAGE_PCT)) {
                (Some(lhs), Some(rhs)) => lhs >= rhs,
                _ => true,
            };
            if too_large { DirtySet::Full } else { DirtySet::Rects(rects) }
        }
    }
}

fn normalize_dirty(dirty: &DirtySet, width: u32, height: u32) -> DirtySet {
    let mut out = DirtySet::Empty;
    out.merge(dirty, width, height);
    promote_if_large(out, width, height)
}

/// Validates every `[x, y, w, h]` in `rects` against `(width, height)` and returns their tight
/// union bounding box `[bx, by, bw, bh]`, or `None` if `rects` is empty or any rect is empty/OOB.
fn rect_bounds(width: u32, height: u32, rects: &[[u32; 4]]) -> Option<[u32; 4]> {
    let &[fx, fy, fw, fh] = rects.first()?;
    if fw == 0 || fh == 0 {
        return None;
    }
    let mut x0 = fx;
    let mut y0 = fy;
    let mut x1 = fx.checked_add(fw)?;
    let mut y1 = fy.checked_add(fh)?;
    if x1 > width || y1 > height {
        return None;
    }
    for &[rx, ry, rw, rh] in &rects[1..] {
        if rw == 0 || rh == 0 {
            return None;
        }
        let rx1 = rx.checked_add(rw)?;
        let ry1 = ry.checked_add(rh)?;
        if rx1 > width || ry1 > height {
            return None;
        }
        x0 = x0.min(rx);
        y0 = y0.min(ry);
        x1 = x1.max(rx1);
        y1 = y1.max(ry1);
    }
    Some([x0, y0, x1 - x0, y1 - y0])
}

/// Copies `rects` (`[x, y, w, h]`) of top-down BGRA pixels from `src` (row pitch `src_stride`) into
/// a linear destination buffer `dst` (row pitch `dst_stride`) anchored at frame pixel `origin`.
///
/// # Safety
/// Every `[x, y, w, h]` in `rects` must have `w > 0`, `h > 0`, `x >= origin[0]`, `y >= origin[1]`,
/// and satisfy `src_stride >= (x + w) * 4` and `(y + h - 1) * src_stride + (x + w) * 4 <= src.len()`.
/// `dst` must be non-overlapping with `src` and writable for
/// `(y - origin[1] + h - 1) * dst_stride + (x - origin[0] + w) * 4` bytes, with all byte offsets
/// `<= isize::MAX`.
#[allow(unsafe_code)]
unsafe fn copy_bgra_rows(
    src: &[u8],
    src_stride: usize,
    dst: *mut u8,
    dst_stride: usize,
    rects: &[[u32; 4]],
    origin: [u32; 2],
) {
    for &[rx, ry, rw, rh] in rects {
        let row_bytes = (rw as usize) * 4;
        let rows = rh as usize;
        let src_base = (ry as usize) * src_stride + (rx as usize) * 4;
        let dst_base = ((ry - origin[1]) as usize) * dst_stride + ((rx - origin[0]) as usize) * 4;
        if src_stride == row_bytes && dst_stride == row_bytes {
            // SAFETY: caller guarantees `src_base + rows * row_bytes <= src.len()` and
            // `dst_base + rows * row_bytes` fits inside writable, non-overlapping `dst`.
            unsafe { std::ptr::copy_nonoverlapping(src.as_ptr().add(src_base), dst.add(dst_base), rows * row_bytes) };
            continue;
        }
        for y in 0..rows {
            // SAFETY: each row lies inside `src` and writable, non-overlapping `dst` per caller contract.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    src.as_ptr().add(src_base + y * src_stride),
                    dst.add(dst_base + y * dst_stride),
                    row_bytes,
                );
            }
        }
    }
}

enum Mapping {
    Mmap { ptr: *mut u8, len: usize },
    GbmMap,
}

struct CpuSlot {
    raw: LinearBo,
    mapping: Mapping,
    last_seq: u64,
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
        Ok((Self { raw, mapping, last_seq: 0 }, layout))
    }

    #[allow(unsafe_code)]
    fn write(&self, egl: &egl::Egl, size: (u32, u32), bgra: &[u8], rects: &[[u32; 4]]) -> Result<(), String> {
        let (width, height) = size;
        let src_stride = (width as usize)
            .checked_mul(4)
            .ok_or_else(|| "BGRA row stride overflow".to_owned())?;
        let src_total = src_stride
            .checked_mul(height as usize)
            .ok_or_else(|| "BGRA frame dimensions overflow".to_owned())?;
        if bgra.len() != src_total {
            return Err(format!("BGRA frame size {} != expected {src_total}", bgra.len()));
        }
        let Some(bounds) = rect_bounds(width, height, rects) else {
            return Err("BGRA dirty rect list is empty or out of bounds".into());
        };
        let fd = self.raw.fd.as_raw_fd();
        match self.mapping {
            Mapping::Mmap { ptr, len } => {
                let offset = self.raw.offset as usize;
                let dst_stride = self.raw.stride as usize;
                let needed = dst_stride
                    .checked_mul(height as usize)
                    .and_then(|n| n.checked_add(offset));
                if dst_stride < src_stride || needed.is_none_or(|n| n > len || n > isize::MAX as usize) {
                    return Err(format!(
                        "GBM mmap layout invalid ({width}x{height} stride={dst_stride} off={offset} len={len})"
                    ));
                }
                sync_write(fd, DMA_BUF_SYNC_START)?;
                // SAFETY: verified `offset + dst_stride * height <= len <= isize::MAX`,
                // `dst_stride >= src_stride`, `bgra.len() == src_stride * height`, and `rect_bounds`
                // verified every rect is non-empty and lies inside `(width, height)`.
                unsafe { copy_bgra_rows(bgra, src_stride, ptr.add(offset), dst_stride, rects, [0, 0]) };
                sync_write(fd, DMA_BUF_SYNC_END)
            }
            Mapping::GbmMap => {
                // `GBM_BO_TRANSFER_WRITE` without `READ` may allocate uninitialized staging memory
                // and flush the entire mapped box back on unmap, so overwrite every pixel of every
                // mapped rect instead of leaving unwritten gaps inside a union box.
                let write_gbm_rect = |rect: [u32; 4]| -> Result<(), String> {
                    let [rx, ry, rw, rh] = rect;
                    if rw == 0 || rh == 0 {
                        return Ok(());
                    }
                    let mut map_stride = 0u32;
                    let mut map_data: *mut c_void = std::ptr::null_mut();
                    let ptr = egl.bo_map_rect(
                        self.raw.bo,
                        rect,
                        egl::GBM_BO_TRANSFER_WRITE,
                        &mut map_stride,
                        &mut map_data,
                    );
                    if ptr.is_null() {
                        return Err("gbm_bo_map failed for BGRA upload".into());
                    }
                    let dst_stride = map_stride as usize;
                    let map_span = ((rh - 1) as usize)
                        .checked_mul(dst_stride)
                        .and_then(|n| n.checked_add((rw as usize).checked_mul(4)?));
                    if u64::from(map_stride) < u64::from(rw) * 4 || map_span.is_none_or(|n| n > isize::MAX as usize) {
                        egl.bo_unmap(self.raw.bo, map_data);
                        return Err(format!("gbm_bo_map stride {map_stride} can't hold {rw}x{rh} pixels"));
                    }
                    // SAFETY: `gbm_bo_map` returned a writable mapping anchored at `(rx, ry)`
                    // covering `(rw, rh)` with row pitch `map_stride >= rw * 4` and span
                    // `<= isize::MAX`; `rect_bounds` guarantees `rect` lies inside `(width, height)`.
                    // Passing `&[rect]` with origin `[rx, ry]` overwrites every pixel in the map.
                    unsafe { copy_bgra_rows(bgra, src_stride, ptr.cast::<u8>(), dst_stride, &[rect], [rx, ry]) };
                    egl.bo_unmap(self.raw.bo, map_data);
                    Ok(())
                };
                let sum_area = rects.iter().fold(0u64, |acc, r| {
                    acc.saturating_add(u64::from(r[2]) * u64::from(r[3]))
                });
                let union_area = u64::from(bounds[2]) * u64::from(bounds[3]);
                if rects.len() <= GBM_MAX_SPARSE_RECTS && sum_area.saturating_mul(2) < union_area {
                    for &rect in rects {
                        write_gbm_rect(rect)?;
                    }
                } else {
                    write_gbm_rect(bounds)?;
                }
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

struct HistoryEntry {
    seq: u64,
    dirty: DirtySet,
}

impl HistoryEntry {
    const EMPTY: Self = Self { seq: 0, dirty: DirtySet::Empty };
}

enum UploadPlan<'a> {
    Skip,
    Full,
    Borrowed(&'a [[u32; 4]]),
    Owned(Vec<[u32; 4]>),
}

fn upload_plan(history: &[HistoryEntry; SLOTS], size: (u32, u32), last_seq: u64, seq: u64) -> UploadPlan<'_> {
    if last_seq == 0 || last_seq > seq || seq.saturating_sub(last_seq) > SLOTS as u64 {
        return UploadPlan::Full;
    }
    if last_seq == seq {
        return UploadPlan::Skip;
    }
    let (width, height) = size;
    if last_seq + 1 == seq {
        let entry = &history[(seq % SLOTS as u64) as usize];
        if entry.seq != seq {
            return UploadPlan::Full;
        }
        return match &entry.dirty {
            DirtySet::Empty => UploadPlan::Skip,
            DirtySet::Full => UploadPlan::Full,
            DirtySet::Rects(rects) if rects.is_empty() => UploadPlan::Skip,
            DirtySet::Rects(rects) => UploadPlan::Borrowed(rects.as_slice()),
        };
    }
    let mut combined = DirtySet::Empty;
    for s in (last_seq + 1)..=seq {
        let entry = &history[(s % SLOTS as u64) as usize];
        if entry.seq != s {
            return UploadPlan::Full;
        }
        combined.merge(&entry.dirty, width, height);
        if matches!(combined, DirtySet::Full) {
            return UploadPlan::Full;
        }
    }
    match promote_if_large(combined, width, height) {
        DirtySet::Empty => UploadPlan::Skip,
        DirtySet::Full => UploadPlan::Full,
        DirtySet::Rects(rects) if rects.is_empty() => UploadPlan::Skip,
        DirtySet::Rects(rects) => UploadPlan::Owned(rects),
    }
}

/// A tab's CPU-writable linear `ARGB8888` dmabuf ring (`Transport::BgraDmabuf`).
pub struct CpuBuffers {
    gpu: Arc<Gpu>,
    pub(super) ring: DmabufRing,
    slots: Vec<CpuSlot>,
    seq: u64,
    history: [HistoryEntry; SLOTS],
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
        Ok(Self { gpu: gpu.clone(), ring, slots, seq: 0, history: [HistoryEntry::EMPTY; SLOTS] })
    }

    pub(super) fn pool(&self) -> Result<Pool, String> {
        self.ring.pool(self.slots.iter().map(|s| &s.raw.fd))
    }

    /// Forces every ring slot back to a full-frame upload on its next write.
    pub(super) fn invalidate_history(&mut self) {
        self.history = [HistoryEntry::EMPTY; SLOTS];
        for slot in &mut self.slots {
            slot.last_seq = 0;
        }
    }

    /// Advances the monotonic frame sequence and records `dirty` in the `SLOTS`-deep history ring,
    /// even when a frame is dropped because all slots are unread.
    pub(super) fn record_delta(&mut self, dirty: &DirtySet) {
        let (w, h) = self.ring.size;
        let normalized = normalize_dirty(dirty, w, h);
        let next = match self.seq.checked_add(1) {
            Some(s) => s,
            None => {
                self.invalidate_history();
                1
            }
        };
        self.seq = next;
        self.history[(next % SLOTS as u64) as usize] = HistoryEntry { seq: next, dirty: normalized };
    }

    pub(super) fn write_bgra(&mut self, slot: usize, bgra: &[u8], dirty: &DirtySet) -> Result<(), String> {
        let size = self.ring.size;
        let expected = (size.0 as usize)
            .checked_mul(size.1 as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "BGRA frame dimensions overflow".to_owned())?;
        if bgra.len() != expected {
            self.invalidate_history();
            return Err(format!("BGRA frame size {} != expected {expected}", bgra.len()));
        }
        self.record_delta(dirty);
        let seq = self.seq;
        let Some(target) = self.slots.get_mut(slot) else {
            return Err(format!("BGRA dmabuf slot {slot} out of range"));
        };
        let prev_seq = std::mem::replace(&mut target.last_seq, 0);
        let result = match upload_plan(&self.history, size, prev_seq, seq) {
            UploadPlan::Skip => Ok(()),
            UploadPlan::Full => target.write(&self.gpu.egl, size, bgra, &[[0, 0, size.0, size.1]]),
            UploadPlan::Borrowed(rects) => target.write(&self.gpu.egl, size, bgra, rects),
            UploadPlan::Owned(rects) => target.write(&self.gpu.egl, size, bgra, &rects),
        };
        if result.is_ok() {
            target.last_seq = seq;
        }
        result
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

    /// Uploads a tightly packed top-down BGRA `OnPaint` slice into a free linear dmabuf slot,
    /// copying only the coalesced dirty rectangles accumulated since that slot's last upload.
    pub fn paint_cpu(
        &mut self,
        width: u32,
        height: u32,
        bgra: &[u8],
        dirty: &DirtySet,
        frame_id: u64,
    ) -> Option<Vec<Effect>> {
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
        let State::CpuShared { buffers, .. } = &mut self.state else { return Some(effects) };
        let Some(slot) = buffers.ring.free_slot() else {
            buffers.record_delta(dirty);
            effects.extend(self.step(Event::Full));
            return Some(effects);
        };
        if let Err(e) = buffers.write_bgra(slot, bgra, dirty) {
            return Some(fail_open(self, e));
        }
        effects.extend(self.step(Event::Copied { slot, frame_id }));
        Some(effects)
    }
}
