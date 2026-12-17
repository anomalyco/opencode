//! Host-owned bounded shared-memory ring slots for software CEF OSR frames (Wave C5.2).
//!
//! Allocates process-bound anonymous shared memory (sealed `memfd_create` / unlinked `shm_open`
//! over `SCM_RIGHTS` on Unix; unnamed pagefile sections duplicated into the OS-verified engine
//! process via `DuplicateHandle` on Windows), enforces strict per-slot / per-tab / global byte
//! quotas, reads dirty premultiplied BGRA sub-rectangles via raw-pointer volatile I/O into a
//! single per-tab staging buffer, and feeds straight-alpha sRGB RGBA8 + dirty rects into
//! `rune::Pixels::update_rects` (downscaling oversized frames in premultiplied BGRA space first).

mod os;

#[cfg(unix)]
pub(super) use os::{PendingGrantFds, write_with_fds};
#[cfg(windows)]
pub(super) use os::{WinOwnedHandle, resolve_verified_peer_process};

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering, fence};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::Surfaces;
use crate::frame;
use crate::protocol::{CPU_SHM_PROTOCOL_VERSION, CpuPixelFormat, HostMsg};
use os::HostShmSlot;

/// Maximum dirty sub-rectangles accepted per `CpuShmFrame`.
const CPU_SHM_MAX_DIRTY_RECTS: usize = 64;
/// Maximum pixel side accepted for shared-memory frames (matches Rune `MAX_SIDE`).
const CPU_SHM_MAX_SIDE: u32 = 8192;
/// Hard byte cap per single frame slot (64 MiB; covers 4K and 5K RGBA/BGRA).
const CPU_SHM_MAX_SLOT_BYTES: usize = 64 * 1024 * 1024;
/// Hard total byte cap across all slots of one tab (128 MiB).
const CPU_SHM_MAX_TAB_BYTES: usize = 128 * 1024 * 1024;
/// Hard global byte cap across all tabs on one engine connection (256 MiB).
const CPU_SHM_MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;

/// SplitMix64 finalizer for whitening fallback entropy into a non-predictable 64-bit value.
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Monotonically non-resetting SHM generation counter across reconnects and host restarts.
fn next_shm_generation() -> u64 {
    use ring::rand::{SecureRandom, SystemRandom};
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(1);
    static NEXT: OnceLock<AtomicU64> = OnceLock::new();
    let counter = NEXT.get_or_init(|| {
        let mut seed = [0u8; 4];
        let raw_prefix = if SystemRandom::new().fill(&mut seed).is_ok() {
            u32::from_le_bytes(seed) ^ std::process::id()
        } else {
            #[allow(clippy::disallowed_methods)]
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0u128, |d| d.as_nanos());
            let now = Instant::now();
            let seq = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
            let stack_addr = (&raw const seed).addr() as u64;
            let mut hasher = DefaultHasher::new();
            nanos.hash(&mut hasher);
            now.hash(&mut hasher);
            seq.hash(&mut hasher);
            stack_addr.hash(&mut hasher);
            std::process::id().hash(&mut hasher);
            let mixed = splitmix64(
                hasher.finish()
                    ^ (nanos as u64)
                    ^ ((nanos >> 64) as u64)
                    ^ stack_addr
                    ^ seq,
            );
            (mixed as u32) ^ ((mixed >> 32) as u32)
        };
        let prefix = u64::from(raw_prefix).max(1);
        AtomicU64::new((prefix << 32) | 1)
    });
    counter.fetch_add(1, Ordering::Relaxed)
}

/// Exact pixel coherence relationship between `buffers[1 - active]` (spare) and `buffers[active]`.
#[derive(Default)]
enum SpareSync {
    /// Spare buffer is unallocated or differs outside tracked sub-rectangles (requires full sync).
    #[default]
    Unsynced,
    /// Spare buffer is byte-identical to `buffers[active]` everywhere outside `rects`.
    BehindBy(Vec<[u32; 4]>),
}

/// Alternating double-buffered BGRA staging slots for `NativeSurface` software fallback
/// (`pixels_mode == false`).
///
/// Keeps both `Arc<Vec<u8>>` slots resident across frames, cloning only the `Arc` handle when
/// publishing and reusing whichever slot has `Arc::get_mut` (`strong_count == 1`) once
/// `NativeSurface` releases the prior frame while preserving full-frame coherence across swaps.
#[derive(Default)]
struct DoubleBgra {
    buffers: [Option<Arc<Vec<u8>>>; 2],
    active: usize,
    initialized: bool,
    spare_sync: SpareSync,
}

impl DoubleBgra {
    fn reset(&mut self) {
        self.buffers = [None, None];
        self.active = 0;
        self.initialized = false;
        self.spare_sync = SpareSync::Unsynced;
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_frame(
        &mut self,
        slot: &HostShmSlot,
        width: u32,
        height: u32,
        stride: u32,
        frame_bytes: usize,
        full: bool,
        rects: &[[u32; 4]],
    ) -> Option<Arc<Vec<u8>>> {
        if self.buffers.iter().flatten().any(|b| b.len() != frame_bytes) {
            self.reset();
        }
        let spare = 1 - self.active;
        if full {
            // Full-frame repaint overwrites every pixel: reuse `spare` or `active` in place via
            // `Arc::get_mut` when exclusively owned, or allocate a fresh buffer if both are held.
            let target = if self.buffers[spare].as_mut().and_then(Arc::get_mut).is_some() {
                Some(spare)
            } else if self.buffers[self.active].as_mut().and_then(Arc::get_mut).is_some() {
                Some(self.active)
            } else {
                None
            };
            if let Some(idx) = target {
                let dst = Arc::get_mut(self.buffers[idx].as_mut()?)?;
                if !copy_bgra_rects(dst, slot, width, height, stride, rects) {
                    self.buffers[idx] = None;
                    if idx == self.active {
                        self.initialized = false;
                    }
                    self.spare_sync = SpareSync::Unsynced;
                    return None;
                }
                self.active = idx;
                self.initialized = true;
                self.spare_sync = SpareSync::Unsynced;
                return self.buffers[idx].clone();
            }
            let mut fresh = vec![0u8; frame_bytes];
            if !copy_bgra_rects(&mut fresh, slot, width, height, stride, rects) {
                return None;
            }
            let arc = Arc::new(fresh);
            self.buffers[spare] = Some(Arc::clone(&arc));
            self.active = spare;
            self.initialized = true;
            self.spare_sync = SpareSync::Unsynced;
            return Some(arc);
        }

        // Partial delta update: requires a valid initialized `active` baseline (Frame N-1).
        if !self.initialized || self.buffers[self.active].is_none() {
            return None;
        }
        // Fast path 1: `active` (Frame N-1) is already exclusively owned (`strong_count == 1`),
        // so apply Frame N's dirty rects directly in place and accumulate `spare`'s behind-delta.
        if self.buffers[self.active].as_mut().and_then(Arc::get_mut).is_some() {
            let dst = Arc::get_mut(self.buffers[self.active].as_mut()?)?;
            if !copy_bgra_rects(dst, slot, width, height, stride, rects) {
                self.buffers[self.active] = None;
                self.initialized = false;
                self.spare_sync = SpareSync::Unsynced;
                return None;
            }
            match &mut self.spare_sync {
                SpareSync::BehindBy(prev)
                    if prev.len().saturating_add(rects.len()) <= CPU_SHM_MAX_DIRTY_RECTS =>
                {
                    prev.extend_from_slice(rects);
                }
                SpareSync::BehindBy(_) | SpareSync::Unsynced => {
                    self.spare_sync = SpareSync::Unsynced;
                }
            }
            return self.buffers[self.active].clone();
        }

        let active_arc = Arc::clone(self.buffers[self.active].as_ref()?);
        // Fast path 2: `spare` (Frame N-2) is exclusively owned (`strong_count == 1`). Sync
        // `spare` up to Frame N-1 coherence (via `BehindBy` dirty rects or full baseline copy)
        // strictly BEFORE applying Frame N's dirty rects.
        if self.buffers[spare].as_mut().and_then(Arc::get_mut).is_some() {
            let prior_sync = std::mem::take(&mut self.spare_sync);
            let dst = Arc::get_mut(self.buffers[spare].as_mut()?)?;
            match prior_sync {
                SpareSync::BehindBy(prev) => {
                    if !copy_bgra_subrects(dst, active_arc.as_slice(), width, height, &prev) {
                        self.buffers[spare] = None;
                        self.spare_sync = SpareSync::Unsynced;
                        return None;
                    }
                }
                SpareSync::Unsynced => {
                    dst.copy_from_slice(active_arc.as_slice());
                }
            }
            if !copy_bgra_rects(dst, slot, width, height, stride, rects) {
                self.buffers[spare] = None;
                self.spare_sync = SpareSync::Unsynced;
                return None;
            }
            self.active = spare;
            self.spare_sync = SpareSync::BehindBy(rects.to_vec());
            return self.buffers[spare].clone();
        }

        // Safe fallback: neither slot is exclusively owned (`strong_count > 1` on both); clone
        // Frame N-1 (`active_arc`), apply Frame N's dirty rects, and install into `spare`.
        let mut cloned = active_arc.as_ref().clone();
        if !copy_bgra_rects(&mut cloned, slot, width, height, stride, rects) {
            return None;
        }
        let arc = Arc::new(cloned);
        self.buffers[spare] = Some(Arc::clone(&arc));
        self.active = spare;
        self.spare_sync = SpareSync::BehindBy(rects.to_vec());
        Some(arc)
    }
}

/// Strictly single-mode per-tab staging buffer (never retains both RGBA and BGRA copies).
enum StagingBuffer {
    None,
    Rgba(Vec<u8>),
    Bgra(DoubleBgra),
}

struct TabCpuSlots {
    generation: u64,
    width: u32,
    height: u32,
    stride: u32,
    format: CpuPixelFormat,
    slot_bytes: usize,
    slots: Vec<HostShmSlot>,
    applied_seq: u64,
    staging: StagingBuffer,
}

impl TabCpuSlots {
    fn total_shm_bytes(&self) -> usize {
        self.slot_bytes.saturating_mul(self.slots.len())
    }
}

/// Copies checked row spans across `rects` (`[x, y, w, h]`) from `slot` via raw-pointer volatile
/// reads into owned `dst`, then invokes `on_row` on each freshly copied local row slice.
fn for_each_dirty_row_from_shm(
    dst: &mut [u8],
    slot: &HostShmSlot,
    width: u32,
    height: u32,
    src_stride: u32,
    rects: &[[u32; 4]],
    mut on_row: impl FnMut(&mut [u8]),
) -> bool {
    let Some(dst_stride) = (width as usize).checked_mul(4) else { return false };
    let Some(dst_total) = dst_stride.checked_mul(height as usize) else { return false };
    let s_stride = src_stride as usize;
    let Some(src_total) = s_stride.checked_mul(height as usize) else { return false };
    if dst.len() != dst_total || slot.len() < src_total || s_stride < dst_stride {
        return false;
    }
    fence(Ordering::Acquire);
    for &[rx, ry, rw, rh] in rects {
        let Some(x1) = rx.checked_add(rw) else { return false };
        let Some(y1) = ry.checked_add(rh) else { return false };
        if rw == 0 || rh == 0 || x1 > width || y1 > height {
            return false;
        }
        let Some(x_bytes) = (rx as usize).checked_mul(4) else { return false };
        let Some(row_bytes) = (rw as usize).checked_mul(4) else { return false };
        for row in 0..(rh as usize) {
            let y = ry as usize + row;
            let Some(s_off) = y.checked_mul(s_stride).and_then(|o| o.checked_add(x_bytes)) else { return false };
            let Some(d_off) = y.checked_mul(dst_stride).and_then(|o| o.checked_add(x_bytes)) else { return false };
            let Some(s_end) = s_off.checked_add(row_bytes) else { return false };
            let Some(d_end) = d_off.checked_add(row_bytes) else { return false };
            if s_end > src_total || d_end > dst_total {
                return false;
            }
            let d_row = &mut dst[d_off..d_end];
            if !slot.read_span(s_off, d_row) {
                return false;
            }
            on_row(d_row);
        }
    }
    true
}

/// Copies only `rects` from premultiplied BGRA8 in `slot` into owned `dst` and converts each
/// local owned row in-place to straight sRGB RGBA8 (zero SHM slice references, zero TOCTOU reads).
fn bgra_premul_to_straight_rgba_rects(
    dst: &mut [u8],
    slot: &HostShmSlot,
    width: u32,
    height: u32,
    src_stride: u32,
    rects: &[[u32; 4]],
) -> bool {
    for_each_dirty_row_from_shm(dst, slot, width, height, src_stride, rects, |d_row| {
        frame::bgra_premul_to_straight_rgba_in_place(d_row);
    })
}

/// Copies only `rects` from `slot` into tightly packed BGRA `dst` via raw-pointer volatile loads.
fn copy_bgra_rects(
    dst: &mut [u8],
    slot: &HostShmSlot,
    width: u32,
    height: u32,
    src_stride: u32,
    rects: &[[u32; 4]],
) -> bool {
    for_each_dirty_row_from_shm(dst, slot, width, height, src_stride, rects, |_| {})
}

/// Syncs checked `[x, y, w, h]` sub-rectangles between two tightly packed `width × height × 4`
/// local BGRA staging buffers so alternating buffers never copy untouched background pixels.
fn copy_bgra_subrects(
    dst: &mut [u8],
    src: &[u8],
    width: u32,
    height: u32,
    rects: &[[u32; 4]],
) -> bool {
    let Some(stride) = (width as usize).checked_mul(4) else { return false };
    let Some(total) = stride.checked_mul(height as usize) else { return false };
    if dst.len() != total || src.len() != total {
        return false;
    }
    for &[rx, ry, rw, rh] in rects {
        let Some(x1) = rx.checked_add(rw) else { return false };
        let Some(y1) = ry.checked_add(rh) else { return false };
        if rw == 0 || rh == 0 || x1 > width || y1 > height {
            return false;
        }
        let Some(x_bytes) = (rx as usize).checked_mul(4) else { return false };
        let Some(row_bytes) = (rw as usize).checked_mul(4) else { return false };
        for row in 0..(rh as usize) {
            let y = ry as usize + row;
            let Some(off) = y.checked_mul(stride).and_then(|o| o.checked_add(x_bytes)) else {
                return false;
            };
            let Some(end) = off.checked_add(row_bytes) else { return false };
            if end > total {
                return false;
            }
            dst[off..end].copy_from_slice(&src[off..end]);
        }
    }
    true
}

struct CpuSlotsState {
    enabled: bool,
    #[cfg(windows)]
    peer_process: Option<WinOwnedHandle>,
    total_bytes: usize,
    tabs: HashMap<u64, TabCpuSlots>,
    tx: Sender<HostMsg>,
    #[cfg(unix)]
    pending_grant_fds: PendingGrantFds,
}

impl CpuSlotsState {
    fn remove_tab(&mut self, tab_id: u64) -> Option<TabCpuSlots> {
        let removed = self.tabs.remove(&tab_id)?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.total_shm_bytes());
        #[cfg(unix)]
        {
            self.pending_grant_fds
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&(tab_id, removed.generation));
        }
        Some(removed)
    }

    fn deny(&self, tab_id: u64, request_id: u64, reason: &str) {
        self.tx
            .send(HostMsg::CpuShmDeny { tab_id, request_id, reason: reason.to_owned() })
            .ok();
    }
}

fn send_ack(
    tx: &Sender<HostMsg>,
    tab_id: u64,
    generation: u64,
    slot: u32,
    seq: u64,
    accepted: bool,
    need_keyframe: bool,
) {
    tx.send(HostMsg::CpuShmAck { tab_id, generation, slot, seq, accepted, need_keyframe }).ok();
}

fn send_reset(tx: &Sender<HostMsg>, tab_id: u64, generation: u64) {
    tx.send(HostMsg::CpuShmReset { tab_id, generation }).ok();
}

/// Per-connection host shared-memory ring manager shared between `rune-browser-rx` and UI cleanup.
pub(crate) struct SharedCpuSlots {
    state: Mutex<CpuSlotsState>,
}

impl SharedCpuSlots {
    pub(super) fn new(
        tx: Sender<HostMsg>,
        #[cfg(unix)] pending_grant_fds: PendingGrantFds,
        #[cfg(windows)] peer_process: Option<WinOwnedHandle>,
    ) -> Self {
        Self {
            state: Mutex::new(CpuSlotsState {
                enabled: false,
                #[cfg(windows)]
                peer_process,
                total_bytes: 0,
                tabs: HashMap::new(),
                tx,
                #[cfg(unix)]
                pending_grant_fds,
            }),
        }
    }

    pub(super) fn on_ready(&self, cpu_shm_version: u32) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(windows)]
        {
            s.enabled = cpu_shm_version >= CPU_SHM_PROTOCOL_VERSION && s.peer_process.is_some();
        }
        #[cfg(not(windows))]
        {
            s.enabled = cpu_shm_version >= CPU_SHM_PROTOCOL_VERSION;
        }
    }

    /// Handles `EngineMsg::CpuShmRequest`: verifies the tab is live, validates geometry and byte
    /// quotas, allocates `2..=3` anonymous/process-bound slots, and replies with `CpuShmGrant`
    /// or `CpuShmDeny`.
    pub(super) fn on_request(
        &self,
        surfaces: &Surfaces,
        tab_id: u64,
        request_id: u64,
        width: u32,
        height: u32,
        format: CpuPixelFormat,
    ) {
        let tab_live = surfaces.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&tab_id);
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let old = s.remove_tab(tab_id);
        drop(old);
        if !s.enabled {
            return s.deny(tab_id, request_id, "disabled");
        }
        if !tab_live {
            return s.deny(tab_id, request_id, "unknown_tab");
        }
        #[cfg(windows)]
        if s.peer_process.is_none() {
            return s.deny(tab_id, request_id, "unverified_peer");
        }
        if width == 0 || height == 0 || width > CPU_SHM_MAX_SIDE || height > CPU_SHM_MAX_SIDE {
            return s.deny(tab_id, request_id, "invalid_dimensions");
        }
        let Some(stride) = width.checked_mul(4) else {
            return s.deny(tab_id, request_id, "stride_overflow");
        };
        let Some(slot_bytes) = (stride as usize).checked_mul(height as usize) else {
            return s.deny(tab_id, request_id, "size_overflow");
        };
        if slot_bytes == 0 || slot_bytes > CPU_SHM_MAX_SLOT_BYTES {
            return s.deny(tab_id, request_id, "slot_quota_exceeded");
        }
        let slot_count: u32 = if slot_bytes
            .checked_mul(3)
            .is_some_and(|b| b <= CPU_SHM_MAX_TAB_BYTES && s.total_bytes.checked_add(b) <= Some(CPU_SHM_MAX_TOTAL_BYTES))
        {
            3
        } else if slot_bytes
            .checked_mul(2)
            .is_some_and(|b| b <= CPU_SHM_MAX_TAB_BYTES && s.total_bytes.checked_add(b) <= Some(CPU_SHM_MAX_TOTAL_BYTES))
        {
            2
        } else {
            return s.deny(tab_id, request_id, "quota_exceeded");
        };
        let mut slots = Vec::with_capacity(slot_count as usize);
        for _ in 0..slot_count {
            let Some(slot) = HostShmSlot::alloc(slot_bytes) else {
                return s.deny(tab_id, request_id, "alloc_failed");
            };
            slots.push(slot);
        }
        let generation = next_shm_generation();
        #[cfg(unix)]
        let handles: Vec<u64> = {
            let mut dup_fds = Vec::with_capacity(slots.len());
            for slot in &slots {
                let Ok(fd) = slot.try_clone_fd() else {
                    return s.deny(tab_id, request_id, "dup_fd_failed");
                };
                dup_fds.push(fd);
            }
            s.pending_grant_fds
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert((tab_id, generation), dup_fds);
            Vec::new()
        };
        #[cfg(windows)]
        let handles = match s.peer_process.as_ref().and_then(|p| os::duplicate_handles_for_engine(p, &slots)) {
            Some(h) => h,
            None => return s.deny(tab_id, request_id, "dup_handle_failed"),
        };
        let added_bytes = slot_bytes.saturating_mul(slots.len());
        s.total_bytes = s.total_bytes.saturating_add(added_bytes);
        s.tabs.insert(
            tab_id,
            TabCpuSlots {
                generation,
                width,
                height,
                stride,
                format,
                slot_bytes,
                slots,
                applied_seq: 0,
                staging: StagingBuffer::None,
            },
        );
        s.tx.send(HostMsg::CpuShmGrant {
            tab_id,
            request_id,
            generation,
            width,
            height,
            stride,
            slots: slot_count,
            format,
            handles,
        })
        .ok();
    }

    /// Processes `EngineMsg::CpuShmFrame`: validates generation/slot/predecessor/rects, reads
    /// only dirty sub-rectangles via raw-pointer volatile I/O into the tab's single staging
    /// buffer, pushes to `TabSurface`, and immediately emits `HostMsg::CpuShmAck`. Emits
    /// `HostMsg::CpuShmReset` if a live surface sends a frame for a missing/mismatched generation.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_frame(
        &self,
        surfaces: &Surfaces,
        tab_id: u64,
        generation: u64,
        slot_idx: u32,
        seq: u64,
        predecessor: u64,
        width: u32,
        height: u32,
        stride: u32,
        format: CpuPixelFormat,
        full: bool,
        dirty_rects: &[[u32; 4]],
    ) -> bool {
        let surface = surfaces.lock().unwrap_or_else(PoisonError::into_inner).get(&tab_id).cloned();
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let tx = s.tx.clone();
        let enabled = s.enabled;
        let Some(tab) = s.tabs.get_mut(&tab_id) else {
            if enabled && surface.is_some() {
                send_reset(&tx, tab_id, generation);
            }
            return false;
        };
        if tab.generation != generation {
            if enabled && surface.is_some() {
                send_reset(&tx, tab_id, generation);
            }
            return false;
        }
        let Some(surface) = surface else {
            send_ack(&tx, tab_id, generation, slot_idx, seq, false, false);
            return false;
        };
        if (slot_idx as usize) >= tab.slots.len()
            || tab.width != width
            || tab.height != height
            || tab.stride != stride
            || tab.format != format
            || seq == 0
            || seq <= tab.applied_seq
        {
            send_ack(&tx, tab_id, generation, slot_idx, seq, false, false);
            return false;
        }
        if !full {
            let valid_delta = tab.applied_seq > 0
                && predecessor > 0
                && predecessor <= tab.applied_seq
                && !dirty_rects.is_empty()
                && dirty_rects.len() <= CPU_SHM_MAX_DIRTY_RECTS
                && dirty_rects.iter().all(|&[rx, ry, rw, rh]| {
                    rw > 0
                        && rh > 0
                        && rx.checked_add(rw).is_some_and(|e| e <= width)
                        && ry.checked_add(rh).is_some_and(|e| e <= height)
                });
            if !valid_delta {
                send_ack(&tx, tab_id, generation, slot_idx, seq, false, true);
                return false;
            }
        }
        let full_rect = [[0, 0, width, height]];
        let rects: &[[u32; 4]] = if full { &full_rect } else { dirty_rects };
        let Some(frame_bytes) = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)) else {
            send_ack(&tx, tab_id, generation, slot_idx, seq, false, false);
            return false;
        };
        let prev_applied_seq = tab.applied_seq;
        let pixels_mode = surface.is_cpu_pixels_mode();
        let downscale_pixels = pixels_mode && frame::needs_pixels_downscale(width, height);
        let accepted = if pixels_mode && !downscale_pixels {
            let has_rgba = matches!(&tab.staging, StagingBuffer::Rgba(buf) if buf.len() == frame_bytes);
            if !has_rgba {
                if !full {
                    send_ack(&tx, tab_id, generation, slot_idx, seq, false, true);
                    return false;
                }
                tab.staging = StagingBuffer::Rgba(vec![0u8; frame_bytes]);
            }
            let StagingBuffer::Rgba(rgba) = &mut tab.staging else {
                send_ack(&tx, tab_id, generation, slot_idx, seq, false, true);
                return false;
            };
            let slot = &tab.slots[slot_idx as usize];
            if !bgra_premul_to_straight_rgba_rects(rgba, slot, width, height, stride, rects) {
                send_ack(&tx, tab_id, generation, slot_idx, seq, false, true);
                return false;
            }
            frame::push_shm_rgba(&surface, width, height, rgba, rects, seq, full)
        } else {
            if !matches!(&tab.staging, StagingBuffer::Bgra(_)) {
                tab.staging = StagingBuffer::Bgra(DoubleBgra::default());
            }
            let StagingBuffer::Bgra(double_bgra) = &mut tab.staging else {
                send_ack(&tx, tab_id, generation, slot_idx, seq, false, true);
                return false;
            };
            let slot = &tab.slots[slot_idx as usize];
            let Some(bgra_arc) = double_bgra.stage_frame(
                slot, width, height, stride, frame_bytes, full, rects,
            ) else {
                send_ack(&tx, tab_id, generation, slot_idx, seq, false, true);
                return false;
            };
            if downscale_pixels {
                frame::push_shm_premul_bgra_downscaled(&surface, width, height, bgra_arc.as_slice(), seq)
            } else {
                frame::push_shm_bgra(&surface, width, height, bgra_arc, rects, generation, seq, prev_applied_seq, full)
            }
        };
        if accepted {
            tab.applied_seq = seq;
            send_ack(&tx, tab_id, generation, slot_idx, seq, true, false);
            true
        } else {
            send_ack(&tx, tab_id, generation, slot_idx, seq, false, true);
            false
        }
    }

    pub(super) fn on_release(&self, tab_id: u64, generation: u64) {
        let removed = {
            let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if s.tabs.get(&tab_id).is_some_and(|t| t.generation == generation) {
                s.remove_tab(tab_id)
            } else {
                None
            }
        };
        drop(removed);
    }

    /// Releases host-owned slots for a permanently closed tab without sending `CpuShmReset`.
    pub(super) fn on_tab_closed(&self, tab_id: u64) {
        let removed = self.state.lock().unwrap_or_else(PoisonError::into_inner).remove_tab(tab_id);
        drop(removed);
    }

    /// Releases host-owned slots on visibility eviction and emits `HostMsg::CpuShmReset` so a
    /// still-live engine tab drops cleanly to `ShmState::Idle` and re-negotiates when it wakes.
    pub(crate) fn release_tab(&self, tab_id: u64) {
        let removed = {
            let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let removed = s.remove_tab(tab_id);
            if let Some(ref tab) = removed
                && s.enabled
            {
                send_reset(&s.tx, tab_id, tab.generation);
            }
            removed
        };
        drop(removed);
    }

    /// Approximate Rust heap bytes retained by CPU OSR staging buffers (`DoubleBgra` `Arc<Vec<u8>>`
    /// and `Rgba(Vec<u8>)`) and slot-bookkeeping maps. Excludes OS-mapped shared memory (`HostShmSlot`).
    pub(crate) fn estimated_bytes(&self) -> usize {
        let Ok(s) = self.state.try_lock() else { return 0 };
        let mut total = s.tabs.capacity().saturating_mul(size_of::<(u64, TabCpuSlots)>() + 1);
        for tab in s.tabs.values() {
            total = total.saturating_add(tab.slots.capacity().saturating_mul(size_of::<HostShmSlot>()));
            let staging = match &tab.staging {
                StagingBuffer::None => 0,
                StagingBuffer::Rgba(buf) => buf.capacity(),
                StagingBuffer::Bgra(bgra) => {
                    let bufs = match &bgra.buffers {
                        [Some(x), Some(y)] if Arc::ptr_eq(x, y) => size_of::<Vec<u8>>().saturating_add(x.capacity()),
                        [x, y] => [x, y].into_iter().flatten().fold(0usize, |a, b| a.saturating_add(size_of::<Vec<u8>>()).saturating_add(b.capacity())),
                    };
                    let rects = match &bgra.spare_sync {
                        SpareSync::BehindBy(r) => r.capacity().saturating_mul(size_of::<[u32; 4]>()),
                        SpareSync::Unsynced => 0,
                    };
                    bufs.saturating_add(rects)
                }
            };
            total = total.saturating_add(staging);
        }
        #[cfg(unix)]
        if let Ok(pending) = s.pending_grant_fds.try_lock() {
            total = total.saturating_add(pending.capacity().saturating_mul(size_of::<((u64, u64), Vec<std::os::fd::OwnedFd>)>() + 1));
            for fds in pending.values() {
                total = total.saturating_add(fds.capacity().saturating_mul(size_of::<std::os::fd::OwnedFd>()));
            }
        }
        total
    }

    pub(super) fn clear_all(&self) {
        let drained: Vec<TabCpuSlots> = {
            let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            s.enabled = false;
            s.total_bytes = 0;
            #[cfg(windows)]
            {
                s.peer_process = None;
            }
            #[cfg(unix)]
            {
                s.pending_grant_fds
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clear();
            }
            s.tabs.drain().map(|(_, t)| t).collect()
        };
        drop(drained);
    }
}
