//! Damage-aware shared-memory local IPC transport for software CEF OSR frames (Wave C5.2).
//!
//! Host owns bounded per-tab shared-memory slot rings (`2..=3` slots, strict byte quotas) and
//! grants them over the trusted control socket (`SCM_RIGHTS` on Unix, duplicated anonymous
//! section handles on Windows). The engine writes only dirty rectangles into a free slot,
//! accumulates damage against the host's last acknowledged sequence (`predecessor`), emits a
//! full keyframe whenever no baseline is acknowledged, and falls back cleanly to the bounded
//! base64 `CpuFrame` path when SHM is unavailable, denied, or fails to map.

use std::time::{Duration, Instant};

use crate::output::Output;
use crate::wire::{CpuPixelFormat, EngineMsg};

/// Maximum dirty sub-rectangles emitted per frame before collapsing to a full keyframe.
pub(crate) const CPU_SHM_MAX_DIRTY_RECTS: usize = 64;
/// Minimum number of shared-memory slots required per tab (double buffering floor).
pub(crate) const CPU_SHM_MIN_SLOTS: u32 = 2;
/// Maximum number of shared-memory slots accepted per tab.
pub(crate) const CPU_SHM_MAX_SLOTS: u32 = 3;
/// Maximum pixel side accepted for shared-memory frames (matches Rune `MAX_SIDE`).
pub(crate) const CPU_SHM_MAX_SIDE: u32 = 8192;
/// Hard byte cap per single shared-memory frame slot (64 MiB; covers 4K and 5K RGBA/BGRA).
pub(crate) const CPU_SHM_MAX_SLOT_BYTES: usize = 64 * 1024 * 1024;
/// Hard total byte cap across all slots of one tab (128 MiB).
pub(crate) const CPU_SHM_MAX_TAB_BYTES: usize = 128 * 1024 * 1024;
/// Wait bound for a host `CpuShmGrant` reply before falling back to base64 `CpuFrame`.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(500);
/// Damage coverage percentage (`>= 85%`) above which incremental updates collapse to a keyframe.
const FULL_FRAME_COVERAGE_PCT: u64 = 85;

mod slot;

#[cfg(unix)]
pub(crate) use slot::{GrantFds, QueuedGrantFds};
#[cfg(windows)]
use slot::{WinHandle, is_valid_raw_handle};
use slot::EngineShmSlot;

/// Host grant payload routed from `engine-sock-rx` to `EngineManager`.
/// On Unix, `fds` are bounded in `QueuedGrantFds` (`<= 16` FDs across the pending queue);
/// on Windows, `raw_handles` stay un-owned until grant structure and handle validity are checked.
pub struct ShmGrantPayload {
    pub tab_id: u64,
    pub request_id: u64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub slots: u32,
    pub format: CpuPixelFormat,
    #[cfg(windows)]
    pub raw_handles: Vec<u64>,
    #[cfg(unix)]
    pub(crate) fds: GrantFds,
}

impl ShmGrantPayload {
    /// Validates generation, request id, slot count, geometry, stride, and byte-quota bounds.
    fn has_valid_structure(&self) -> Option<usize> {
        if self.generation == 0
            || self.request_id == 0
            || self.slots < CPU_SHM_MIN_SLOTS
            || self.slots > CPU_SHM_MAX_SLOTS
            || self.width == 0
            || self.height == 0
            || self.width > CPU_SHM_MAX_SIDE
            || self.height > CPU_SHM_MAX_SIDE
        {
            return None;
        }
        let min_stride = self.width.checked_mul(4)?;
        if self.stride < min_stride {
            return None;
        }
        let slot_bytes = (self.stride as usize).checked_mul(self.height as usize)?;
        let total_bytes = slot_bytes.checked_mul(self.slots as usize)?;
        if slot_bytes == 0
            || slot_bytes > CPU_SHM_MAX_SLOT_BYTES
            || total_bytes > CPU_SHM_MAX_TAB_BYTES
        {
            return None;
        }
        Some(slot_bytes)
    }

    #[cfg(windows)]
    fn has_valid_raw_handles(&self) -> bool {
        self.raw_handles.len() == self.slots as usize
            && self.raw_handles.iter().all(|&raw| is_valid_raw_handle(raw))
            && !self
                .raw_handles
                .iter()
                .enumerate()
                .any(|(i, h)| self.raw_handles[i + 1..].contains(h))
    }

    /// Closes Windows section handles duplicated into this sidecar when rejecting a structurally
    /// valid host grant (stale resize, closed tab, or geometry mismatch), without closing
    /// arbitrary or malformed wire integers.
    #[cfg(windows)]
    pub(crate) fn close_validated_handles(&mut self) {
        if self.has_valid_structure().is_none() || !self.has_valid_raw_handles() {
            return;
        }
        for raw in std::mem::take(&mut self.raw_handles) {
            drop(WinHandle::from_raw(raw));
        }
    }

    #[cfg(not(windows))]
    pub(crate) fn close_validated_handles(&mut self) {}
}

/// Bounded set of clipped `[x, y, width, height]` damage rectangles in device pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum DirtySet {
    #[default]
    Empty,
    Rects(Vec<[u32; 4]>),
    Full,
}

fn rect_contains(outer: [u32; 4], inner: [u32; 4]) -> bool {
    let Some(ox1) = outer[0].checked_add(outer[2]) else { return false };
    let Some(oy1) = outer[1].checked_add(outer[3]) else { return false };
    let Some(ix1) = inner[0].checked_add(inner[2]) else { return false };
    let Some(iy1) = inner[1].checked_add(inner[3]) else { return false };
    inner[0] >= outer[0] && inner[1] >= outer[1] && ix1 <= ox1 && iy1 <= oy1
}

impl DirtySet {
    pub(crate) fn full() -> Self {
        Self::Full
    }

    pub(crate) fn single(rect: [u32; 4], frame_w: u32, frame_h: u32) -> Self {
        let mut set = Self::Empty;
        set.push_rect(rect, frame_w, frame_h);
        set
    }

    pub(crate) fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::Empty;
    }

    pub(crate) fn push_rect(&mut self, rect: [u32; 4], frame_w: u32, frame_h: u32) {
        if frame_w == 0 || frame_h == 0 || matches!(self, Self::Full) {
            return;
        }
        let [x, y, rw, rh] = rect;
        if x >= frame_w || y >= frame_h || rw == 0 || rh == 0 {
            return;
        }
        let clipped = [x, y, rw.min(frame_w - x), rh.min(frame_h - y)];
        if clipped == [0, 0, frame_w, frame_h] {
            *self = Self::Full;
            return;
        }
        if matches!(self, Self::Empty) {
            *self = Self::Rects(vec![clipped]);
            return;
        }
        let Self::Rects(rects) = self else { return };
        if rects.iter().any(|&o| rect_contains(o, clipped)) {
            return;
        }
        rects.retain(|&o| !rect_contains(clipped, o));
        if rects.len() >= CPU_SHM_MAX_DIRTY_RECTS {
            *self = Self::Full;
            return;
        }
        rects.push(clipped);
        let full_area = u64::from(frame_w) * u64::from(frame_h);
        let dirty_area: u64 = rects.iter().map(|r| u64::from(r[2]) * u64::from(r[3])).sum();
        if dirty_area.saturating_mul(100) >= full_area.saturating_mul(FULL_FRAME_COVERAGE_PCT) {
            *self = Self::Full;
        }
    }

    pub(crate) fn merge(&mut self, other: &Self, frame_w: u32, frame_h: u32) {
        match other {
            Self::Empty => {}
            Self::Full => *self = Self::Full,
            Self::Rects(list) => {
                for &r in list {
                    self.push_rect(r, frame_w, frame_h);
                    if matches!(self, Self::Full) {
                        break;
                    }
                }
            }
        }
    }
}

/// Clips CEF's `OnPaint` dirty rects against `(width, height)` with non-wrapping `i64` math.
/// Returns `Some(DirtySet::Full)` when `dirty` is absent/empty, and `None` when a non-empty
/// dirty list lies entirely outside `(width, height)`.
pub(crate) fn clip_cef_dirty_rects(
    width: u32,
    height: u32,
    dirty: Option<&[cef::Rect]>,
) -> Option<DirtySet> {
    if width == 0 || height == 0 {
        return None;
    }
    let Some(list) = dirty.filter(|d| !d.is_empty()) else {
        return Some(DirtySet::Full);
    };
    let mut set = DirtySet::Empty;
    let (fw, fh) = (i64::from(width), i64::from(height));
    for r in list {
        if r.width <= 0 || r.height <= 0 {
            continue;
        }
        let x0 = i64::from(r.x).max(0);
        let y0 = i64::from(r.y).max(0);
        let x1 = (i64::from(r.x) + i64::from(r.width)).min(fw);
        let y1 = (i64::from(r.y) + i64::from(r.height)).min(fh);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        set.push_rect(
            [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32],
            width,
            height,
        );
    }
    (!set.is_empty()).then_some(set)
}

enum SlotStatus {
    Free,
    InFlight { seq: u64, own_delta: DirtySet },
}

struct SlotEntry {
    mapping: EngineShmSlot,
    status: SlotStatus,
}

enum ShmState {
    Idle,
    PendingGrant {
        request_id: u64,
        width: u32,
        height: u32,
        format: CpuPixelFormat,
        requested_at: Instant,
    },
    Active {
        generation: u64,
        width: u32,
        height: u32,
        stride: u32,
        format: CpuPixelFormat,
        slots: Vec<SlotEntry>,
        next_seq: u64,
        acked_seq: u64,
        dropped_dirty: DirtySet,
        dropped_max_seq: u64,
        repaint_needed: bool,
    },
    Fallback {
        width: u32,
        height: u32,
    },
}

/// Outcome of attempting to deliver a software paint through a tab's SHM ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaintAction {
    /// Delivered via SHM, queued a slot request, or coalesced while all slots were in flight.
    Consumed,
    /// Caller should deliver this frame via the bounded base64 `CpuFrame` fallback path.
    FallbackBase64,
}

/// Per-tab software OSR shared-memory ring state machine.
pub(crate) struct TabCpuShm {
    tab_id: u64,
    negotiated: bool,
    next_request_id: u64,
    state: ShmState,
}

impl TabCpuShm {
    pub(crate) fn new(tab_id: u64, negotiated: bool) -> Self {
        Self { tab_id, negotiated, next_request_id: 0, state: ShmState::Idle }
    }

    pub(crate) fn reset_for_hello(&mut self, negotiated: bool) {
        self.negotiated = negotiated;
        self.state = ShmState::Idle;
    }

    pub(crate) fn reset_for_disconnect(&mut self) {
        self.negotiated = false;
        self.state = ShmState::Idle;
    }

    /// Unmaps any active generation immediately and notifies the host so it frees quota bytes.
    pub(crate) fn release(&mut self, out_tx: &Output) {
        if let ShmState::Active { generation, .. } = std::mem::replace(&mut self.state, ShmState::Idle) {
            let _ = out_tx.send(EngineMsg::CpuShmRelease { tab_id: self.tab_id, generation });
        }
    }

    pub(crate) fn wake_at(&self) -> Option<Instant> {
        match self.state {
            ShmState::PendingGrant { requested_at, .. } => Some(requested_at + REQUEST_TIMEOUT),
            _ => None,
        }
    }

    /// Falls back to base64 if a host fails to answer `CpuShmRequest` within `REQUEST_TIMEOUT`.
    pub(crate) fn poll_timeout(&mut self, now: Instant) -> bool {
        if let ShmState::PendingGrant { width, height, requested_at, .. } = self.state
            && now >= requested_at + REQUEST_TIMEOUT
        {
            self.state = ShmState::Fallback { width, height };
            return true;
        }
        false
    }

    /// Installs a host-granted SHM generation after validating matching active request,
    /// generation, dimensions, stride, quota, and `2..=3` slots BEFORE taking ownership of
    /// wire-supplied Windows handle numbers. Closes validated Windows section handles when
    /// rejecting stale resize or mismatched grants for previously issued requests instead of
    /// leaking them. Returns `true` when CEF `PET_VIEW` must invalidate.
    pub(crate) fn on_grant(&mut self, mut grant: ShmGrantPayload, out_tx: &Output) -> bool {
        if !self.negotiated || grant.tab_id != self.tab_id {
            return false;
        }
        let grant_gen = grant.generation;
        let known_request = grant.request_id != 0 && grant.request_id <= self.next_request_id;
        let ShmState::PendingGrant { request_id, width, height, format, .. } = self.state else {
            if known_request {
                grant.close_validated_handles();
            }
            if grant_gen != 0 {
                let _ = out_tx.send(EngineMsg::CpuShmRelease {
                    tab_id: self.tab_id,
                    generation: grant_gen,
                });
            }
            return false;
        };
        // Ignore stale resize grants without disturbing the currently pending request,
        // closing any validated host-duplicated Windows section handles instead of leaking them.
        if grant.request_id != request_id {
            if known_request {
                grant.close_validated_handles();
            }
            if grant_gen != 0 {
                let _ = out_tx.send(EngineMsg::CpuShmRelease {
                    tab_id: self.tab_id,
                    generation: grant_gen,
                });
            }
            return false;
        }
        let reject = |this: &mut Self, grant: &mut ShmGrantPayload| {
            if known_request {
                grant.close_validated_handles();
            }
            if grant_gen != 0 {
                let _ = out_tx.send(EngineMsg::CpuShmRelease {
                    tab_id: this.tab_id,
                    generation: grant_gen,
                });
            }
            this.state = ShmState::Fallback { width, height };
            true
        };
        let Some(slot_bytes) = grant.has_valid_structure() else {
            return reject(self, &mut grant);
        };
        if grant.width != width || grant.height != height || grant.format != format {
            return reject(self, &mut grant);
        }
        #[cfg(unix)]
        let mapped = {
            let fds = grant.fds.take();
            if fds.len() != grant.slots as usize {
                return reject(self, &mut grant);
            }
            let mut out = Vec::with_capacity(fds.len());
            for fd in fds {
                let Ok(slot) = EngineShmSlot::map_fd(fd, slot_bytes) else {
                    return reject(self, &mut grant);
                };
                out.push(SlotEntry { mapping: slot, status: SlotStatus::Free });
            }
            out
        };
        #[cfg(windows)]
        let mapped = {
            if !grant.has_valid_raw_handles() {
                return reject(self, &mut grant);
            }
            let raw_handles = std::mem::take(&mut grant.raw_handles);
            let mut owned = Vec::with_capacity(raw_handles.len());
            for raw in raw_handles {
                let Some(h) = WinHandle::from_raw(raw) else { return reject(self, &mut grant) };
                owned.push(h);
            }
            let mut out = Vec::with_capacity(owned.len());
            for handle in owned {
                let Ok(slot) = EngineShmSlot::map_handle(handle, slot_bytes) else {
                    return reject(self, &mut grant);
                };
                out.push(SlotEntry { mapping: slot, status: SlotStatus::Free });
            }
            out
        };
        self.state = ShmState::Active {
            generation: grant_gen,
            width,
            height,
            stride: grant.stride,
            format,
            slots: mapped,
            next_seq: 0,
            acked_seq: 0,
            dropped_dirty: DirtySet::Empty,
            dropped_max_seq: 0,
            repaint_needed: false,
        };
        true
    }

    pub(crate) fn on_deny(&mut self, request_id: u64) -> bool {
        if let ShmState::PendingGrant { request_id: pending, width, height, .. } = self.state
            && pending == request_id
        {
            self.state = ShmState::Fallback { width, height };
            return true;
        }
        false
    }

    /// Processes a host `CpuShmAck`, releasing the slot, updating the acknowledged baseline,
    /// preserving any rejected frame's delta, and returning `true` when CEF must repaint.
    pub(crate) fn on_ack(
        &mut self,
        generation: u64,
        slot_idx: u32,
        seq: u64,
        accepted: bool,
        need_keyframe: bool,
    ) -> bool {
        let ShmState::Active {
            generation: active_gen,
            width,
            height,
            slots,
            acked_seq,
            dropped_dirty,
            dropped_max_seq,
            repaint_needed,
            ..
        } = &mut self.state
        else {
            return false;
        };
        if *active_gen != generation {
            return false;
        }
        let (w, h) = (*width, *height);
        let Some(entry) = slots.get_mut(slot_idx as usize) else {
            return false;
        };
        if !matches!(entry.status, SlotStatus::InFlight { seq: s, .. } if s == seq) {
            return false;
        }
        let prev = std::mem::replace(&mut entry.status, SlotStatus::Free);
        if !accepted && let SlotStatus::InFlight { own_delta, .. } = prev {
            dropped_dirty.merge(&own_delta, w, h);
            *dropped_max_seq = (*dropped_max_seq).max(seq);
        }
        if need_keyframe {
            *acked_seq = 0;
            dropped_dirty.clear();
            *dropped_max_seq = 0;
            *repaint_needed = false;
            return true;
        }
        if accepted && seq > *acked_seq {
            *acked_seq = seq;
            if *acked_seq >= *dropped_max_seq {
                dropped_dirty.clear();
                *dropped_max_seq = 0;
            }
        }
        if *repaint_needed && slots.iter().any(|s| matches!(s.status, SlotStatus::Free)) {
            *repaint_needed = false;
            return true;
        }
        false
    }

    /// Handles host `CpuShmReset`: drops a matching active generation cleanly to `Idle` so the
    /// next paint re-negotiates fresh slots instead of exhausting in-flight slots and freezing.
    pub(crate) fn on_reset(&mut self, generation: u64) -> bool {
        if matches!(self.state, ShmState::Active { generation: g, .. } if g == generation) {
            self.state = ShmState::Idle;
            return true;
        }
        false
    }

    /// Attempts to deliver a BGRA `OnPaint` frame with `dirty` damage over shared memory.
    pub(crate) fn paint(
        &mut self,
        width: u32,
        height: u32,
        bgra: &[u8],
        dirty: DirtySet,
        out_tx: &Output,
    ) -> PaintAction {
        if !self.negotiated {
            return PaintAction::FallbackBase64;
        }
        let Some(expected) = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)) else {
            self.release(out_tx);
            return PaintAction::FallbackBase64;
        };
        if width == 0 || height == 0 || bgra.len() != expected {
            return PaintAction::Consumed;
        }
        if width > CPU_SHM_MAX_SIDE || height > CPU_SHM_MAX_SIDE || expected > CPU_SHM_MAX_SLOT_BYTES {
            self.release(out_tx);
            return PaintAction::FallbackBase64;
        }
        let mut write_failed_gen: Option<u64> = None;
        match &mut self.state {
            ShmState::Fallback { width: fw, height: fh } if *fw == width && *fh == height => {
                return PaintAction::FallbackBase64;
            }
            ShmState::PendingGrant { width: pw, height: ph, .. } if *pw == width && *ph == height => {
                return PaintAction::Consumed;
            }
            ShmState::Active {
                generation,
                width: aw,
                height: ah,
                stride,
                format,
                slots,
                next_seq,
                acked_seq,
                dropped_dirty,
                dropped_max_seq,
                repaint_needed,
            } if *aw == width && *ah == height => {
                if dirty.is_empty() && *acked_seq > 0 {
                    return PaintAction::Consumed;
                }
                let Some(slot_idx) = slots.iter().position(|s| matches!(s.status, SlotStatus::Free)) else {
                    dropped_dirty.merge(&dirty, width, height);
                    *dropped_max_seq = (*next_seq).saturating_add(1);
                    *repaint_needed = true;
                    return PaintAction::Consumed;
                };
                let (send_full, predecessor, send_rects) = if *acked_seq == 0 {
                    (true, 0u64, vec![[0, 0, width, height]])
                } else {
                    let mut combined = DirtySet::Empty;
                    for s in slots.iter() {
                        if let SlotStatus::InFlight { seq, own_delta } = &s.status
                            && *seq > *acked_seq
                        {
                            combined.merge(own_delta, width, height);
                        }
                    }
                    combined.merge(dropped_dirty, width, height);
                    combined.merge(&dirty, width, height);
                    match combined {
                        DirtySet::Empty => return PaintAction::Consumed,
                        DirtySet::Full => (true, 0u64, vec![[0, 0, width, height]]),
                        DirtySet::Rects(rects) => (false, *acked_seq, rects),
                    }
                };
                if !slots[slot_idx].mapping.write_dirty(bgra, width, height, *stride, send_full, &send_rects) {
                    write_failed_gen = Some(*generation);
                } else {
                *next_seq = next_seq.saturating_add(1);
                let seq = *next_seq;
                slots[slot_idx].status = SlotStatus::InFlight { seq, own_delta: dirty };
                *repaint_needed = false;
                let _ = out_tx.send(EngineMsg::CpuShmFrame {
                    tab_id: self.tab_id,
                    generation: *generation,
                    slot: slot_idx as u32,
                    seq,
                    predecessor,
                    width,
                    height,
                    stride: *stride,
                    format: *format,
                    full: send_full,
                    dirty_rects: send_rects,
                });
                return PaintAction::Consumed;
                }
            }
            _ => {}
        }
        if let Some(released_gen) = write_failed_gen {
            self.state = ShmState::Fallback { width, height };
            let _ = out_tx.send(EngineMsg::CpuShmRelease { tab_id: self.tab_id, generation: released_gen });
            return PaintAction::FallbackBase64;
        }
        // First frame, resize, or generation change: release any prior generation and request new slots.
        self.release(out_tx);
        self.next_request_id = self.next_request_id.saturating_add(1);
        let request_id = self.next_request_id;
        let format = CpuPixelFormat::Bgra8Premul;
        self.state = ShmState::PendingGrant {
            request_id,
            width,
            height,
            format,
            requested_at: Instant::now(),
        };
        let _ = out_tx.send(EngineMsg::CpuShmRequest {
            tab_id: self.tab_id,
            request_id,
            width,
            height,
            format,
        });
        PaintAction::Consumed
    }
}
