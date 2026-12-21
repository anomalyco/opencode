//! macOS accelerated (`IOSurface`) OSR popup widget compositing (`PET_POPUP`).
//!
//! When no popup is open, `TabFrames::paint_view` leaves the frame untouched so `TabRenderHandler`
//! forwards CEF's `IOSurfaceRef` zero-copy over Mach ports (`pool == 0`). While a popup (`<select>`,
//! date/color/datalist picker) is open, the engine copies the latest clean `PET_VIEW` `IOSurface`
//! into a private backing `IOSurface`, caches the cropped `PET_POPUP` BGRA pixels, and composites
//! them with premultiplied src-over into a lazily allocated, bounded 3-slot `IOSurface` ring keyed
//! by a process-unique non-zero `pool` ID. A slot is rewritten only after the host confirms release
//! via `HostMsg::FrameRead { tab_id, pool, frame_id, accepted: false }` (matching exact `frame_id`
//! from `PixelBuffer::on_release`) and `IOSurfaceIsInUse` is false. When a slot's cached view
//! generation still matches `view_gen`, only its previous popup rectangle is restored before
//! blending the new popup. On `on_popup_show(false)`, resize, sleep, tab close, or disconnect, the
//! ring is cleared immediately so no surfaces remain pinned when no popup is open.

mod ring;
mod surface;

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cef::{AcceleratedPaintInfo, Browser, ImplBrowser, ImplBrowserHost, PaintElementType, Rect};

use crate::frame_crop::{PaintFrame, RepaintEffect, RepaintEvent, RepaintNeed, classify, step_repaint, trace_enabled};
use crate::mach_tx;
use crate::popup_paint::{PopupRect, clip_popup_blit, popup_source_rect};
pub(crate) use ring::PresentedSurface;
use ring::{PopupRing, PopupSource, RenderResult, ViewSource};
use surface::{OwnedIoSurface, ReadLock, copy_all_rows};

#[inline]
fn same_scale(a: f32, b: f32) -> bool {
    (a.max(1.0) - b.max(1.0)).abs() <= 0.01
}

#[inline]
fn next_frame_id(frame_seq: &AtomicU64) -> u64 {
    frame_seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
}

struct PopupPixels {
    width: u32,
    height: u32,
    scale: f32,
    bgra: Vec<u8>,
}

/// Lazily allocated popup overlay state (`<select>`, date/color/datalist pickers).
/// Holds zero `IOSurface`s or pixel buffers when no popup is open.
#[derive(Default)]
struct PopupOverlay {
    shown: bool,
    rect: Option<PopupRect>,
    popup: Option<PopupPixels>,
    /// Private clean `PET_VIEW` snapshot; never sent to the host until moved out via `take_view()`.
    view: Option<OwnedIoSurface>,
    /// Normalized display scale (`>= 1.0`) at which `view` was captured.
    view_scale: Option<f32>,
    /// Monotonic non-zero generation of `view`'s pixels and `kIOSurfaceColorSpace` (`0` = absent).
    view_gen: u64,
    /// True once a popup-composited frame has been handed to the host without a subsequent clean frame.
    slot_dirty: bool,
    /// True when a composite was skipped because all ring slots were busy and should retry once a
    /// `HostMsg::FrameRead` frees a slot.
    pending_present: bool,
    /// Bounded 3-slot reusable output `IOSurface` ring populated only while a popup is presented.
    ring: PopupRing,
}

impl PopupOverlay {
    fn clear_surfaces(&mut self) {
        self.popup = None;
        self.view = None;
        self.view_scale = None;
        self.view_gen = 0;
        self.slot_dirty = false;
        self.pending_present = false;
        self.ring.clear();
    }

    fn take_view(&mut self) -> Option<OwnedIoSurface> {
        self.view_scale = None;
        self.view_gen = 0;
        self.view.take()
    }

    fn bump_view_gen(&mut self) {
        self.view_gen = match self.view_gen.checked_add(1) {
            Some(next) => next,
            None => {
                self.ring.invalidate_contents();
                1
            }
        };
    }

    /// Drops any cached clean view or popup pixels captured at a different display scale.
    /// Returns `(dropped_view, dropped_popup)`.
    fn drop_stale_scale(&mut self, scale: f32) -> (bool, bool) {
        let dropped_view = self.view.is_some() && self.view_scale.is_none_or(|s| !same_scale(s, scale));
        if dropped_view {
            self.view = None;
            self.view_scale = None;
            self.view_gen = 0;
            self.pending_present = false;
            self.ring.clear();
        }
        let dropped_popup = self.popup.as_ref().is_some_and(|p| !same_scale(p.scale, scale));
        if dropped_popup {
            self.popup = None;
            self.pending_present = false;
        }
        (dropped_view, dropped_popup)
    }

    fn store_clean_view(&mut self, raw: *const c_void, scale: f32) -> Option<()> {
        // SAFETY: caller guarantees `raw` is a live `IOSurfaceRef` for this call.
        let src = unsafe { ReadLock::new(raw) }?;
        let (w, h) = (src.width(), src.height());
        if !matches!(&self.view, Some(v) if v.width() == w && v.height() == h) {
            self.view = None;
            self.view_scale = None;
            self.view_gen = 0;
            self.ring.clear();
            self.view = Some(OwnedIoSurface::create(w, h)?);
        }
        self.view_scale = None;
        self.bump_view_gen();
        let copied = {
            let view = self.view.as_mut()?;
            // SAFETY: `raw` is live for this call.
            unsafe { view.copy_color_space_from(raw) };
            match view.lock_write() {
                Some(mut dst) if dst.width() == w && dst.height() == h => {
                    copy_all_rows(&mut dst, &src);
                    true
                }
                _ => false,
            }
        };
        if !copied {
            self.view = None;
            self.view_gen = 0;
            return None;
        }
        self.view_scale = Some(scale.max(1.0));
        Some(())
    }

    fn composite(&mut self, scale: f32, next_id: impl FnOnce() -> u64) -> MacPopupOutcome {
        let (dropped_view, dropped_popup) = self.drop_stale_scale(scale);
        let Some(rect) = self.rect else {
            self.pending_present = false;
            return MacPopupOutcome::None;
        };
        let Some(popup) = self.popup.as_ref() else {
            self.pending_present = false;
            return if dropped_view || dropped_popup {
                MacPopupOutcome::NeedsInvalidate { view: dropped_view || self.view.is_none(), popup: dropped_popup }
            } else {
                MacPopupOutcome::None
            };
        };
        let Some(view) = self.view.as_ref() else {
            self.pending_present = false;
            return MacPopupOutcome::NeedsInvalidate { view: true, popup: dropped_popup };
        };
        let (pos_x, pos_y) = rect.to_device_origin(scale);
        let view_src = ViewSource { surface: view, generation: self.view_gen };
        let Some(blit) = clip_popup_blit(pos_x, pos_y, popup.width, popup.height, view.width(), view.height()) else {
            if std::mem::replace(&mut self.slot_dirty, false) {
                return match self.ring.render(view_src, None, next_id) {
                    RenderResult::Ready(presented) => {
                        self.pending_present = false;
                        MacPopupOutcome::Present { presented, invalidate_view_on_fail: true }
                    }
                    RenderResult::Full { has_acked_in_use } => {
                        self.slot_dirty = true;
                        self.pending_present = true;
                        MacPopupOutcome::RingFull { has_acked_in_use }
                    }
                    RenderResult::Failed => MacPopupOutcome::NeedsInvalidate { view: true, popup: false },
                };
            }
            self.pending_present = false;
            return MacPopupOutcome::None;
        };
        let popup_src = PopupSource { width: popup.width, bgra: &popup.bgra, blit };
        match self.ring.render(view_src, Some(popup_src), next_id) {
            RenderResult::Ready(presented) => {
                self.slot_dirty = true;
                self.pending_present = false;
                MacPopupOutcome::Present { presented, invalidate_view_on_fail: false }
            }
            RenderResult::Full { has_acked_in_use } => {
                self.pending_present = true;
                MacPopupOutcome::RingFull { has_acked_in_use }
            }
            RenderResult::Failed => MacPopupOutcome::None,
        }
    }
}

enum MacPopupOutcome {
    /// Tab is in software mode; caller should fall through to `cpu_popup`.
    Unhandled,
    None,
    Present { presented: PresentedSurface, invalidate_view_on_fail: bool },
    RingFull { has_acked_in_use: bool },
    NeedsInvalidate { view: bool, popup: bool },
}

pub(crate) enum ViewPaintOutcome {
    Skip,
    ForwardRaw { width: u32, height: u32, invalidate_popup: bool },
    PresentOwned(PresentedSurface),
}

/// Shared tab output handles forwarded from `TabRenderHandler` popup callbacks.
pub(crate) struct FrameSink<'a> {
    pub(crate) frames: &'a Mutex<TabFrames>,
    pub(crate) mach_port: &'a AtomicU32,
    pub(crate) frame_seq: &'a Arc<AtomicU64>,
}

/// Per-tab macOS accelerated frame state: transient-resize repaint recovery plus optional
/// `IOSurface` popup compositing (disabled when the tab runs in software mode).
pub struct TabFrames {
    repaint: RepaintNeed,
    popup: Option<PopupOverlay>,
    frame_seq: Option<Arc<AtomicU64>>,
}

impl TabFrames {
    pub fn new(shared_texture: bool) -> Self {
        Self {
            repaint: RepaintNeed::Idle,
            popup: shared_texture.then(PopupOverlay::default),
            frame_seq: None,
        }
    }

    pub(crate) fn bind_frame_seq(&mut self, frame_seq: &Arc<AtomicU64>) {
        if self.frame_seq.is_none() {
            self.frame_seq = Some(Arc::clone(frame_seq));
        }
    }

    fn clear_waiting_for_slot(&mut self) {
        if self.repaint == RepaintNeed::WaitingForSlot {
            self.repaint = RepaintNeed::Idle;
        }
    }

    fn note_ring_full(&mut self, has_acked_in_use: bool) {
        if has_acked_in_use && !matches!(self.repaint, RepaintNeed::WaitingForUnscaled { .. }) {
            step_repaint(&mut self.repaint, RepaintEvent::RingFull);
        }
    }

    fn update_repaint_for_outcome(&mut self, outcome: &MacPopupOutcome) {
        match outcome {
            MacPopupOutcome::Present { .. } => self.clear_waiting_for_slot(),
            MacPopupOutcome::RingFull { has_acked_in_use } => self.note_ring_full(*has_acked_in_use),
            _ => {}
        }
    }

    /// Resets transient-resize recovery and drops cached popup backing surfaces whose size or
    /// scale is now stale. Returns `true` when an open popup needs fresh `VIEW`/`POPUP` paints
    /// after a display-scale change.
    pub fn on_resize(&mut self, scale_changed: bool) -> bool {
        step_repaint(&mut self.repaint, RepaintEvent::Resized);
        self.clear_waiting_for_slot();
        let Some(p) = &mut self.popup else {
            return false;
        };
        p.view = None;
        p.view_scale = None;
        p.view_gen = 0;
        p.pending_present = false;
        p.ring.clear();
        if scale_changed {
            p.popup = None;
            return p.shown;
        }
        false
    }

    pub fn clear(&mut self) {
        step_repaint(&mut self.repaint, RepaintEvent::Cleared);
        if let Some(p) = &mut self.popup {
            p.clear_surfaces();
        }
    }

    pub fn wake_at(&self, now: Instant, slot_retry: Duration) -> Option<Instant> {
        self.repaint.wake_at(now, slot_retry)
    }

    pub fn poll_repaint(&mut self, now: Instant) -> bool {
        let has_free_slot = self.popup.as_ref().is_none_or(|p| p.ring.has_free_slot());
        step_repaint(&mut self.repaint, RepaintEvent::Poll { now, has_free_slot }) == RepaintEffect::Invalidate
    }

    fn handle_frame_read(&mut self, pool: u64, frame_id: u64, awake_scale: Option<f32>) -> Option<MacPopupOutcome> {
        let freed = self.popup.as_mut().is_some_and(|p| p.ring.release(pool, frame_id));
        if !freed {
            return None;
        }
        let outcome = {
            let p = self.popup.as_mut()?;
            if !p.pending_present {
                return None;
            }
            if !p.shown {
                p.pending_present = false;
                return None;
            }
            let scale = awake_scale?;
            match self.frame_seq.as_ref() {
                Some(seq) => p.composite(scale, || next_frame_id(seq)),
                None => MacPopupOutcome::NeedsInvalidate { view: false, popup: true },
            }
        };
        self.update_repaint_for_outcome(&outcome);
        Some(outcome)
    }

    fn on_popup_show(&mut self, show: bool, awake: bool, frame_seq: &Arc<AtomicU64>) -> MacPopupOutcome {
        self.bind_frame_seq(frame_seq);
        let Some(p) = &mut self.popup else {
            return MacPopupOutcome::Unhandled;
        };
        if show {
            p.shown = true;
            p.popup = None;
            p.pending_present = false;
            return if awake && p.view.is_none() {
                MacPopupOutcome::NeedsInvalidate { view: true, popup: false }
            } else {
                MacPopupOutcome::None
            };
        }
        p.shown = false;
        p.rect = None;
        p.popup = None;
        p.pending_present = false;
        p.ring.clear();
        let was_dirty = std::mem::replace(&mut p.slot_dirty, false);
        let clean = p.take_view();
        self.clear_waiting_for_slot();
        if !was_dirty || !awake {
            return MacPopupOutcome::None;
        }
        match clean {
            Some(surface) => MacPopupOutcome::Present {
                presented: PresentedSurface::unpooled(surface, next_frame_id(frame_seq)),
                invalidate_view_on_fail: true,
            },
            None => MacPopupOutcome::NeedsInvalidate { view: true, popup: false },
        }
    }

    fn on_popup_size(
        &mut self,
        rect: Option<PopupRect>,
        scale: f32,
        awake: bool,
        frame_seq: &Arc<AtomicU64>,
    ) -> MacPopupOutcome {
        self.bind_frame_seq(frame_seq);
        let Some(p) = &mut self.popup else {
            return MacPopupOutcome::Unhandled;
        };
        let (dropped_view, dropped_popup) = p.drop_stale_scale(scale);
        let Some(next) = rect else {
            p.rect = None;
            p.popup = None;
            p.pending_present = false;
            p.ring.clear();
            let was_dirty = awake && std::mem::replace(&mut p.slot_dirty, false);
            let clean = if was_dirty { p.take_view() } else { None };
            self.clear_waiting_for_slot();
            if was_dirty {
                return match clean {
                    Some(surface) => MacPopupOutcome::Present {
                        presented: PresentedSurface::unpooled(surface, next_frame_id(frame_seq)),
                        invalidate_view_on_fail: true,
                    },
                    None => MacPopupOutcome::NeedsInvalidate { view: true, popup: false },
                };
            }
            return MacPopupOutcome::None;
        };
        if p.rect.is_some_and(|prev| prev.width != next.width || prev.height != next.height) {
            p.popup = None;
            p.pending_present = false;
        }
        let moved = p.rect != Some(next);
        p.rect = Some(next);
        if (dropped_view || dropped_popup) && awake && p.shown {
            return MacPopupOutcome::NeedsInvalidate {
                view: dropped_view || p.view.is_none(),
                popup: dropped_popup || p.popup.is_none(),
            };
        }
        let outcome = if moved && awake && p.shown && p.popup.is_some() {
            p.composite(scale, || next_frame_id(frame_seq))
        } else {
            MacPopupOutcome::None
        };
        self.update_repaint_for_outcome(&outcome);
        outcome
    }

    fn paint_popup(
        &mut self,
        info: &AcceleratedPaintInfo,
        scale: f32,
        frame_seq: &Arc<AtomicU64>,
    ) -> MacPopupOutcome {
        self.bind_frame_seq(frame_seq);
        let Some(p) = &mut self.popup else {
            return MacPopupOutcome::Unhandled;
        };
        let raw = info.shared_texture_io_surface;
        if !p.shown || raw.is_null() {
            return MacPopupOutcome::None;
        }
        let _stale = p.drop_stale_scale(scale);
        // SAFETY: `info.shared_texture_io_surface` is a valid `IOSurfaceRef` during `on_accelerated_paint`.
        let Some(src) = (unsafe { ReadLock::new(raw) }) else {
            return MacPopupOutcome::None;
        };
        let src_rect = popup_source_rect(info, src.width(), src.height());
        if src_rect.width == 0 || src_rect.height == 0 {
            return MacPopupOutcome::None;
        }
        let Some(total) = (src_rect.width as usize).checked_mul(src_rect.height as usize).and_then(|n| n.checked_mul(4)) else {
            return MacPopupOutcome::None;
        };
        let mut bgra = match p.popup.take() {
            Some(prev) if prev.bgra.len() == total => prev.bgra,
            _ => vec![0u8; total],
        };
        let row_bytes = (src_rect.width as usize) * 4;
        let x_bytes = (src_rect.x as usize) * 4;
        for row in 0..src_rect.height {
            let s_row = &src.row(src_rect.y + row)[x_bytes..x_bytes + row_bytes];
            let d_off = (row as usize) * row_bytes;
            bgra[d_off..d_off + row_bytes].copy_from_slice(s_row);
        }
        drop(src);
        p.popup = Some(PopupPixels { width: src_rect.width, height: src_rect.height, scale: scale.max(1.0), bgra });
        let outcome = p.composite(scale, || next_frame_id(frame_seq));
        self.update_repaint_for_outcome(&outcome);
        outcome
    }

    pub(crate) fn paint_view(
        &mut self,
        tab_id: u64,
        info: &AcceleratedPaintInfo,
        scale: f32,
        frame_id: u64,
    ) -> ViewPaintOutcome {
        let tex_w = info.extra.coded_size.width.max(0) as u32;
        let tex_h = info.extra.coded_size.height.max(0) as u32;
        let kind = classify(info, tex_w, tex_h);
        if trace_enabled() && kind != PaintFrame::Full {
            eprintln!(
                "browser-frame tab={tab_id} kind={kind:?} coded={tex_w}x{tex_h} content=({},{},{}x{})",
                info.extra.content_rect.x,
                info.extra.content_rect.y,
                info.extra.content_rect.width,
                info.extra.content_rect.height,
            );
        }
        let present = if kind == PaintFrame::Full {
            step_repaint(&mut self.repaint, RepaintEvent::Delivered);
            true
        } else {
            // macOS forwards IOSurfaces zero-copy without a crop pass: skip transient
            // padded/scaled frames until Chromium reallocates, failing open after retries.
            step_repaint(&mut self.repaint, RepaintEvent::SkippedTransient { now: Instant::now() })
                == RepaintEffect::PresentFallback
        };
        if !present {
            return ViewPaintOutcome::Skip;
        }
        let Some(p) = &mut self.popup else {
            return ViewPaintOutcome::ForwardRaw { width: tex_w, height: tex_h, invalidate_popup: false };
        };
        if !p.shown {
            p.clear_surfaces();
            return ViewPaintOutcome::ForwardRaw { width: tex_w, height: tex_h, invalidate_popup: false };
        }
        let (_, dropped_popup) = p.drop_stale_scale(scale);
        let raw = info.shared_texture_io_surface;
        if raw.is_null() || tex_w == 0 || tex_h == 0 || p.store_clean_view(raw, scale).is_none() {
            p.view = None;
            p.view_scale = None;
            p.view_gen = 0;
            p.slot_dirty = false;
            p.pending_present = false;
            p.ring.clear();
            return ViewPaintOutcome::ForwardRaw { width: tex_w, height: tex_h, invalidate_popup: dropped_popup };
        }
        if let (Some(popup), Some(rect), Some(view)) = (p.popup.as_ref(), p.rect, p.view.as_ref()) {
            let (pos_x, pos_y) = rect.to_device_origin(scale);
            if clip_popup_blit(pos_x, pos_y, popup.width, popup.height, view.width(), view.height()).is_some() {
                match p.composite(scale, || frame_id) {
                    MacPopupOutcome::Present { presented, .. } => {
                        return ViewPaintOutcome::PresentOwned(presented);
                    }
                    MacPopupOutcome::RingFull { has_acked_in_use } => {
                        self.note_ring_full(has_acked_in_use);
                        return ViewPaintOutcome::Skip;
                    }
                    _ => {}
                }
            }
        }
        p.slot_dirty = false;
        p.pending_present = false;
        ViewPaintOutcome::ForwardRaw { width: tex_w, height: tex_h, invalidate_popup: dropped_popup }
    }
}

fn lock_frames(frames: &Mutex<TabFrames>) -> MutexGuard<'_, TabFrames> {
    frames.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn invalidate(browser: Option<&Browser>, view: bool, popup: bool) {
    if let Some(host) = browser.and_then(|b| b.host()) {
        if view {
            host.invalidate(PaintElementType::VIEW);
        }
        if popup {
            host.invalidate(PaintElementType::POPUP);
        }
    }
}

fn send_presented_inner(
    tab_id: u64,
    presented: PresentedSurface,
    frames: &Mutex<TabFrames>,
    mach_port: &AtomicU32,
) -> bool {
    let port = mach_port.load(Ordering::Relaxed);
    let pool = presented.pool;
    let frame_id = presented.frame_id;
    // SAFETY: `presented` owns a live, retained, unlocked `IOSurfaceRef` for `send_pooled_surface`.
    let sent = unsafe {
        mach_tx::send_pooled_surface(
            port,
            tab_id,
            pool,
            frame_id,
            (presented.width(), presented.height()),
            presented.as_ptr(),
        )
    };
    drop(presented);
    if !sent && pool != 0 {
        let mut guard = lock_frames(frames);
        if let Some(p) = &mut guard.popup {
            p.ring.release(pool, frame_id);
        }
    }
    sent
}

pub(crate) fn send_presented(
    tab_id: u64,
    presented: PresentedSurface,
    frames: &Mutex<TabFrames>,
    mach_port: &AtomicU32,
) {
    send_presented_inner(tab_id, presented, frames, mach_port);
}

fn emit_outcome(
    tab_id: u64,
    browser: Option<&Browser>,
    outcome: MacPopupOutcome,
    frames: &Mutex<TabFrames>,
    mach_port: &AtomicU32,
) -> bool {
    match outcome {
        MacPopupOutcome::Unhandled => false,
        MacPopupOutcome::None | MacPopupOutcome::RingFull { .. } => true,
        MacPopupOutcome::Present { presented, invalidate_view_on_fail } => {
            if !send_presented_inner(tab_id, presented, frames, mach_port) && invalidate_view_on_fail {
                {
                    let mut guard = lock_frames(frames);
                    if let Some(p) = &mut guard.popup {
                        p.slot_dirty = true;
                    }
                }
                invalidate(browser, true, false);
            }
            true
        }
        MacPopupOutcome::NeedsInvalidate { view, popup } => {
            invalidate(browser, view, popup);
            true
        }
    }
}

pub(crate) fn on_frame_read(
    tab_id: u64,
    browser: &Browser,
    frames: &Mutex<TabFrames>,
    mach_port: &AtomicU32,
    pool: u64,
    frame_id: u64,
    awake_scale: Option<f32>,
) {
    let outcome = lock_frames(frames).handle_frame_read(pool, frame_id, awake_scale);
    if let Some(outcome) = outcome {
        emit_outcome(tab_id, Some(browser), outcome, frames, mach_port);
    }
}

pub(crate) fn on_show(
    tab_id: u64,
    browser: Option<&Browser>,
    show: bool,
    awake: bool,
    sink: FrameSink<'_>,
) -> bool {
    let outcome = lock_frames(sink.frames).on_popup_show(show, awake, sink.frame_seq);
    emit_outcome(tab_id, browser, outcome, sink.frames, sink.mach_port)
}

pub(crate) fn on_size(
    tab_id: u64,
    browser: Option<&Browser>,
    rect: Option<&Rect>,
    scale: f32,
    awake: bool,
    sink: FrameSink<'_>,
) -> bool {
    let parsed = rect.and_then(PopupRect::from_cef);
    let outcome = lock_frames(sink.frames).on_popup_size(parsed, scale, awake, sink.frame_seq);
    emit_outcome(tab_id, browser, outcome, sink.frames, sink.mach_port)
}

pub(crate) fn on_popup_paint(
    tab_id: u64,
    browser: Option<&Browser>,
    info: &AcceleratedPaintInfo,
    scale: f32,
    sink: FrameSink<'_>,
) {
    let outcome = lock_frames(sink.frames).paint_popup(info, scale, sink.frame_seq);
    emit_outcome(tab_id, browser, outcome, sink.frames, sink.mach_port);
}
