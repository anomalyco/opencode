//! Bounded reusable `IOSurface` output ring and incremental popup compositing for macOS `PET_POPUP`.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use super::surface::{OwnedIoSurface, copy_all_rows, copy_rect};
use crate::popup_paint::{BlitRect, blend_bgra_premul_row};

/// Maximum output `IOSurface`s retained per tab while a popup is open (matches Linux `dmabuf_frames`).
/// Slots are allocated lazily on demand up to `SLOTS` and dropped immediately on popup hide,
/// resize, sleep, tab close, or disconnect.
const SLOTS: usize = 3;

/// Process-unique non-zero pool identifier so stale `HostMsg::FrameRead` replies from a closed,
/// resized, hidden, or reconnected tab can never release a slot belonging to a newer ring.
static NEXT_POOL: AtomicU64 = AtomicU64::new(1);

fn next_pool_id() -> u64 {
    loop {
        let id = NEXT_POOL.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// Owned `IOSurfaceRef` handle sent to the host outside `TabFrames`'s mutex.
pub(crate) struct PresentedSurface {
    surface: OwnedIoSurface,
    /// Non-zero when retained by a [`PopupRing`] slot; `0` for one-shot unpooled surfaces.
    pub(super) pool: u64,
    pub(super) frame_id: u64,
    /// Non-zero `view_gen` when this presentation cleared `PopupOverlay::view_unpublished`, so
    /// a failed `mach_msg` restores `view_unpublished` if that exact view is still cached.
    pub(super) unpublished_view_gen: u64,
}

impl PresentedSurface {
    pub(super) fn unpooled(surface: OwnedIoSurface, frame_id: u64) -> Self {
        Self { surface, pool: 0, frame_id, unpublished_view_gen: 0 }
    }

    pub(super) fn as_ptr(&self) -> *const c_void {
        self.surface.as_ptr()
    }

    pub(crate) fn width(&self) -> u32 {
        self.surface.width()
    }

    pub(crate) fn height(&self) -> u32 {
        self.surface.height()
    }
}

/// Clean view backing passed into [`PopupRing::render`].
#[derive(Clone, Copy)]
pub(super) struct ViewSource<'a> {
    pub(super) surface: &'a OwnedIoSurface,
    /// Monotonic non-zero generation of `surface`'s pixels and `kIOSurfaceColorSpace`.
    pub(super) generation: u64,
}

/// Clipped popup pixel overlay blended over the clean view inside [`PopupRing::render`].
#[derive(Clone, Copy)]
pub(super) struct PopupSource<'a> {
    pub(super) width: u32,
    pub(super) bgra: &'a [u8],
    pub(super) blit: BlitRect,
}

/// Result of acquiring and populating a [`PopupRing`] slot.
pub(super) enum RenderResult {
    Ready(PresentedSurface),
    /// Every slot is currently held by the host or still marked `IOSurfaceIsInUse`.
    /// `has_acked_in_use` is `true` when at least one slot already received `FrameRead` and only
    /// waits for `IOSurfaceIsInUse` to clear.
    Full { has_acked_in_use: bool },
    /// Surface allocation or `IOSurfaceLock` failed (caller should fail open / invalidate).
    Failed,
}

struct RingSlot {
    surface: OwnedIoSurface,
    /// Exact `frame_id` leased to the host for the active `pool`, or `None` when free.
    /// Exact matching (never `<=`) avoids freeing a GPU-sampled slot when a newer queued frame in
    /// `NativeSurface` is superseded and released out of order.
    in_flight: Option<u64>,
    /// `ViewSource::generation` whose clean pixels and color space match this slot (`0` = stale).
    view_generation: u64,
    /// Clipped popup rect currently blended into this slot (valid only when `view_generation != 0`).
    stamped: Option<BlitRect>,
    /// Monotonic counter used to prefer the most recently used matching free slot.
    last_used: u64,
}

/// Per-tab bounded ring of up to [`SLOTS`] reusable `IOSurface` output buffers.
#[derive(Default)]
pub(super) struct PopupRing {
    pool: u64,
    size: (u32, u32),
    slots: Vec<RingSlot>,
    use_clock: u64,
}

impl PopupRing {
    pub(super) fn clear(&mut self) {
        self.pool = 0;
        self.size = (0, 0);
        self.slots.clear();
    }

    pub(super) fn invalidate_contents(&mut self) {
        for slot in &mut self.slots {
            slot.view_generation = 0;
            slot.stamped = None;
        }
    }

    /// Releases the slot holding exact `(pool, frame_id)`. Returns `true` when a slot transitioned
    /// from in-flight to free.
    pub(super) fn release(&mut self, pool: u64, frame_id: u64) -> bool {
        if pool == 0 || self.pool != pool {
            return false;
        }
        for slot in &mut self.slots {
            if slot.in_flight == Some(frame_id) {
                slot.in_flight = None;
                return true;
            }
        }
        false
    }

    pub(super) fn has_free_slot(&self) -> bool {
        self.slots.len() < SLOTS
            || self.slots.iter().any(|s| s.in_flight.is_none() && !s.surface.is_in_use())
    }

    /// Populates a free (or lazily allocated, up to `SLOTS`) `IOSurface` with `view` plus optional
    /// `popup` overlay and returns a retained handle leased until `release(pool, frame_id)`.
    ///
    /// When the selected slot already matches `view.generation`, only its previously stamped popup
    /// rectangle is restored from `view` before blending `popup` (and `kIOSurfaceColorSpace` is
    /// already identical), skipping the full-frame copy.
    pub(super) fn render(
        &mut self,
        view: ViewSource<'_>,
        popup: Option<PopupSource<'_>>,
        next_frame_id: impl FnOnce() -> u64,
    ) -> RenderResult {
        let width = view.surface.width();
        let height = view.surface.height();
        if self.size != (width, height) || self.pool == 0 {
            self.clear();
            self.pool = next_pool_id();
            self.size = (width, height);
        }
        let idx = if let Some((idx, _)) = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.in_flight.is_none() && !s.surface.is_in_use())
            .max_by_key(|(_, s)| (view.generation != 0 && s.view_generation == view.generation, s.last_used))
        {
            idx
        } else if self.slots.len() < SLOTS {
            let Some(surface) = OwnedIoSurface::create(width, height) else {
                return RenderResult::Failed;
            };
            self.slots.push(RingSlot {
                surface,
                in_flight: None,
                view_generation: 0,
                stamped: None,
                last_used: 0,
            });
            self.slots.len() - 1
        } else {
            let has_acked_in_use = self.slots.iter().any(|s| s.in_flight.is_none());
            return RenderResult::Full { has_acked_in_use };
        };

        let slot = &mut self.slots[idx];
        let incremental = view.generation != 0 && slot.view_generation == view.generation;
        let prev_stamped = slot.stamped.take();
        // Reset before locking so a failed copy forces a full upload on the slot's next use.
        slot.view_generation = 0;
        if !incremental {
            slot.surface.copy_color_space_from_owned(view.surface);
        }
        let need_write = !incremental || prev_stamped.is_some() || popup.is_some();
        if need_write && !write_slot_pixels(&mut slot.surface, view.surface, incremental, prev_stamped, popup) {
            return RenderResult::Failed;
        }
        let frame_id = next_frame_id();
        self.use_clock = self.use_clock.wrapping_add(1);
        slot.view_generation = view.generation;
        slot.stamped = popup.map(|p| p.blit);
        slot.in_flight = Some(frame_id);
        slot.last_used = self.use_clock;
        RenderResult::Ready(PresentedSurface {
            surface: slot.surface.retain(),
            pool: self.pool,
            frame_id,
            unpublished_view_gen: 0,
        })
    }
}

fn write_slot_pixels(
    dst_surface: &mut OwnedIoSurface,
    view_surface: &OwnedIoSurface,
    incremental: bool,
    prev_stamped: Option<BlitRect>,
    popup: Option<PopupSource<'_>>,
) -> bool {
    let expected_w = view_surface.width();
    let expected_h = view_surface.height();
    let Some(src) = view_surface.lock_read() else {
        return false;
    };
    let Some(mut dst) = dst_surface.lock_write() else {
        return false;
    };
    if src.width() != expected_w
        || src.height() != expected_h
        || dst.width() != expected_w
        || dst.height() != expected_h
    {
        return false;
    }
    if incremental {
        if let Some(old) = prev_stamped
            && !copy_rect(&mut dst, &src, old)
        {
            return false;
        }
    } else {
        copy_all_rows(&mut dst, &src);
    }
    if let Some(p) = popup {
        let popup_stride = (p.width as usize) * 4;
        let row_bytes = (p.blit.width as usize) * 4;
        let src_x_bytes = (p.blit.src_x as usize) * 4;
        let dst_x_bytes = (p.blit.dst_x as usize) * 4;
        for row in 0..p.blit.height {
            let s_off = ((p.blit.src_y + row) as usize) * popup_stride + src_x_bytes;
            let s_row = &p.bgra[s_off..s_off + row_bytes];
            let d_row = &mut dst.row_mut(p.blit.dst_y + row)[dst_x_bytes..dst_x_bytes + row_bytes];
            blend_bgra_premul_row(d_row, s_row);
        }
    }
    true
}
