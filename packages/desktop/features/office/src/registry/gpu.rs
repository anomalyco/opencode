//! Bitmap pixel backing enum and cross-process GPU frame acceptance, promotion, fallback
//! retry, device-reset invalidation, and CPU heap accounting for the Office registry.

#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::sync::Arc;

use office_protocol::{GpuFrame, GridMeta, HyperlinkRegion, Request, Response};

#[cfg(any(target_os = "windows", target_os = "macos"))]
use super::bitmaps::enforce_budget;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use super::Target;
use super::{Open, REGISTRY, Registry, State};
use crate::engine;

/// Pixel backing for a rendered Office page or spreadsheet viewport.
pub enum BitmapPixels {
    /// Straight-alpha sRGB RGBA8 bytes received over the stdio byte pipe.
    Rgba(Vec<u8>),
    /// Validated shared BGRA8 GPU texture (Windows DX12 or macOS `IOSurface`) awaiting import via
    /// `rune::NativeSurface`. Dropping un-imported immediately emits `GpuSlotRelease::Discarded`.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    GpuPending(Arc<crate::gpu_lane::GpuFrameLease>),
    /// Host-owned `Bgra8Unorm` texture already imported through `rune::NativeSurface` on `device`.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    GpuImported {
        device: rune::compose::DeviceKey,
        surface: rune::native_surface::ImportedSurface,
    },
}

/// One rendered page or sheet bitmap received from opencode-office-engine.
pub struct Bitmap {
    /// Monotonic sequence number so texture cache keys never suffer allocator pointer ABA reuse.
    pub seq: u64,
    pub css_width: f64,
    pub css_height: f64,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub pixels: BitmapPixels,
}

impl Bitmap {
    /// Total pixel footprint (CPU RGBA8 bytes or imported GPU BGRA8 bytes) tracked by the cache cap.
    pub fn retained_bytes(&self) -> usize {
        match &self.pixels {
            BitmapPixels::Rgba(rgba) => rgba.len(),
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            BitmapPixels::GpuPending(_) | BitmapPixels::GpuImported { .. } => {
                (self.pixel_width as usize).saturating_mul(self.pixel_height as usize).saturating_mul(4)
            }
        }
    }

    /// Approximate CPU heap bytes occupied by this bitmap's pixel storage (`0` for GPU-backed frames).
    pub fn heap_bytes(&self) -> usize {
        match &self.pixels {
            BitmapPixels::Rgba(rgba) => rgba.capacity(),
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            BitmapPixels::GpuPending(_) | BitmapPixels::GpuImported { .. } => 0,
        }
    }
}

/// Extracts the target `doc_id` for document-scoped sidecar responses.
pub(super) fn response_doc_id(resp: &Response) -> Option<u64> {
    match resp {
        Response::Opened { doc_id, .. }
        | Response::Failed { doc_id, .. }
        | Response::Page { doc_id, .. }
        | Response::PageGpu { doc_id, .. }
        | Response::PageFailed { doc_id, .. }
        | Response::Layout { doc_id, .. }
        | Response::Frame { doc_id, .. }
        | Response::FrameGpu { doc_id, .. }
        | Response::FrameFailed { doc_id, .. }
        | Response::Cells { doc_id, .. }
        | Response::Copied { doc_id, .. }
        | Response::Position { doc_id, .. } => Some(*doc_id),
        Response::Hello { .. }
        | Response::GpuLane { .. }
        | Response::GpuSlotRegistered { .. }
        | Response::GpuSlotRetired { .. } => None,
    }
}

/// Immediately returns a `Discarded` release credit when a `PageGpu` / `FrameGpu` arrives for a
/// closed, non-open, or unknown document so shared pool slots never leak.
pub(super) fn discard_orphan_gpu(resp: &Response) {
    match resp {
        Response::PageGpu { frame, .. } | Response::FrameGpu { frame, .. } => {
            crate::gpu_lane::discard_unaccepted_frame(frame);
        }
        _ => {}
    }
}

fn resend_page(doc_id: u64, open: &mut Open, page: usize, size: [u32; 2]) {
    open.page_ticket += 1;
    let ticket = open.page_ticket;
    if let Some(slot) = open.bitmaps.get_mut(&page) {
        slot.ticket = ticket;
        slot.asked_size = Some(size);
        slot.failed = false;
    }
    engine::send(
        Request::RenderPage { doc_id, page, pixel_width: size[0], pixel_height: size[1], ticket },
        None,
    );
}

fn clamped_sheet_dims(open: &Open, viewport: [f64; 4]) -> (u32, u32) {
    let max = f64::from(office_protocol::gpu::MAX_GPU_FRAME_DIM);
    let ratio = if open.sheet.ratio.is_finite() && open.sheet.ratio > 0.0 {
        open.sheet.ratio.clamp(0.5, 4.0)
    } else {
        1.0
    };
    let vw = if viewport[2].is_finite() && viewport[2] > 0.0 { viewport[2] } else { 1.0 };
    let vh = if viewport[3].is_finite() && viewport[3] > 0.0 { viewport[3] } else { 1.0 };
    let pw = (vw * ratio).round().clamp(1.0, max) as u32;
    let ph = (vh * ratio).round().clamp(1.0, max) as u32;
    (pw, ph)
}

fn resend_sheet(doc_id: u64, open: &mut Open, viewport: [f64; 4], pixel_width: u32, pixel_height: u32) {
    let max = office_protocol::gpu::MAX_GPU_FRAME_DIM;
    let ratio = if open.sheet.ratio > 0.0 { open.sheet.ratio } else { 1.0 };
    open.sheet.ticket += 1;
    open.sheet.asked = Some(viewport);
    engine::send(
        Request::RenderFrame {
            doc_id,
            sheet: open.sheet.index,
            viewport,
            ratio,
            pixel_width: pixel_width.clamp(1, max),
            pixel_height: pixel_height.clamp(1, max),
            ticket: open.sheet.ticket,
        },
        None,
    );
}

/// Validates and installs a GPU-backed page frame preserving exact per-page `ticket` matching.
/// Rejected/stale frames immediately return a `Discarded` release credit; accepted tickets whose
/// GPU frame fails validation or belongs to a stale epoch are immediately re-requested.
#[allow(clippy::too_many_arguments)]
pub(super) fn accept_page_gpu(
    doc_id: u64,
    open: &mut Open,
    page: usize,
    ticket: u64,
    css_width: f64,
    css_height: f64,
    frame: GpuFrame,
    payload: &[u8],
) -> bool {
    let matches_ticket = open.bitmaps.get(&page).is_some_and(|slot| slot.ticket == ticket);
    if !matches_ticket {
        crate::gpu_lane::discard_unaccepted_frame(&frame);
        return false;
    }
    let want = open.bitmaps.get(&page).and_then(|s| s.asked_size);
    if !payload.is_empty() {
        crate::gpu_lane::discard_unaccepted_frame(&frame);
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let _ = crate::gpu_lane::report_import_failed(frame.epoch, "unexpected binary payload on PageGpu".to_owned());
        if let Some(size) = want {
            resend_page(doc_id, open, page, size);
        }
        return false;
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (css_width, css_height);
        crate::gpu_lane::discard_unaccepted_frame(&frame);
        if let Some(size) = want {
            resend_page(doc_id, open, page, size);
        }
        false
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        match crate::gpu_lane::acquire_frame_lease(&frame) {
            Ok(lease) => {
                if let Some(slot) = open.bitmaps.get_mut(&page) {
                    slot.bitmap = Some(std::sync::Arc::new(super::Bitmap {
                        seq: super::next_bitmap_seq(),
                        css_width,
                        css_height,
                        pixel_width: lease.width,
                        pixel_height: lease.height,
                        pixels: super::BitmapPixels::GpuPending(std::sync::Arc::new(lease)),
                    }));
                    slot.failed = false;
                }
                enforce_budget(open);
                open.bitmaps.get(&page).is_some_and(|s| s.bitmap.is_some())
            }
            Err(crate::gpu_lane::FrameReject::StaleEpoch | crate::gpu_lane::FrameReject::InvalidatedLane) => {
                if let Some(size) = want {
                    resend_page(doc_id, open, page, size);
                }
                false
            }
        }
    }
}

/// Validates and installs a GPU-backed spreadsheet viewport preserving monotonic sheet ticket rules.
#[allow(clippy::too_many_arguments)]
pub(super) fn accept_sheet_gpu(
    doc_id: u64,
    open: &mut Open,
    sheet: usize,
    ticket: u64,
    css_width: f64,
    css_height: f64,
    grid: GridMeta,
    links: Vec<HyperlinkRegion>,
    viewport: [f64; 4],
    frame: GpuFrame,
    payload: &[u8],
) -> bool {
    let matches_ticket = sheet == open.sheet.index && ticket > open.sheet.shown_ticket && ticket <= open.sheet.ticket;
    if !matches_ticket {
        crate::gpu_lane::discard_unaccepted_frame(&frame);
        return false;
    }
    if !payload.is_empty() {
        crate::gpu_lane::discard_unaccepted_frame(&frame);
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let _ = crate::gpu_lane::report_import_failed(frame.epoch, "unexpected binary payload on FrameGpu".to_owned());
        if ticket == open.sheet.ticket {
            let vp = open.sheet.asked.unwrap_or(viewport);
            let (pw, ph) = clamped_sheet_dims(open, vp);
            resend_sheet(doc_id, open, vp, pw, ph);
        }
        return false;
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (css_width, css_height, grid, links);
        crate::gpu_lane::discard_unaccepted_frame(&frame);
        if ticket == open.sheet.ticket {
            let vp = open.sheet.asked.unwrap_or(viewport);
            let (pw, ph) = clamped_sheet_dims(open, vp);
            resend_sheet(doc_id, open, vp, pw, ph);
        }
        false
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        match crate::gpu_lane::acquire_frame_lease(&frame) {
            Ok(lease) => {
                open.sheet.shown_ticket = ticket;
                open.sheet.frame = Some(std::sync::Arc::new(super::SheetFrame {
                    bitmap: super::Bitmap {
                        seq: super::next_bitmap_seq(),
                        css_width,
                        css_height,
                        pixel_width: lease.width,
                        pixel_height: lease.height,
                        pixels: super::BitmapPixels::GpuPending(std::sync::Arc::new(lease)),
                    },
                    grid,
                    links,
                    viewport,
                }));
                true
            }
            Err(crate::gpu_lane::FrameReject::StaleEpoch | crate::gpu_lane::FrameReject::InvalidatedLane) => {
                if ticket == open.sheet.ticket {
                    let vp = open.sheet.asked.unwrap_or(viewport);
                    let (pw, ph) = clamped_sheet_dims(open, vp);
                    resend_sheet(doc_id, open, vp, pw, ph);
                }
                false
            }
        }
    }
}

/// Drops any un-imported `GpuPending` frames whose epoch is no longer active; optionally re-requests
/// their pages/sheets when the engine is still running.
pub(super) fn invalidate_pending_in(r: &mut Registry, rerequest: bool) -> bool {
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (r, rerequest);
        false
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        let mut changed = false;
        let can_send = rerequest && engine::status() == crate::engine::EngineStatus::Ready;
        for (&doc_id, doc) in r.docs.iter_mut() {
            let State::Open(open) = &mut doc.state else { continue };
            let stale_pages: Vec<(usize, Option<[u32; 2]>)> = open
                .bitmaps
                .iter()
                .filter_map(|(&page, slot)| match slot.bitmap.as_deref().map(|b| &b.pixels) {
                    Some(super::BitmapPixels::GpuPending(lease))
                        if !crate::gpu_lane::is_epoch_active(lease.epoch) =>
                    {
                        Some((page, slot.asked_size))
                    }
                    _ => None,
                })
                .collect();
            for (page, asked) in stale_pages {
                if let Some(slot) = open.bitmaps.get_mut(&page) {
                    if let Some(bmp) = slot.bitmap.take()
                        && let super::BitmapPixels::GpuPending(lease) = &bmp.pixels
                    {
                        lease.mark_abandoned();
                    }
                    slot.asked_size = None;
                }
                if can_send && let Some(size) = asked {
                    resend_page(doc_id, open, page, size);
                }
                doc.version += 1;
                changed = true;
            }
            let stale_sheet = open.sheet.frame.as_deref().and_then(|f| match &f.bitmap.pixels {
                super::BitmapPixels::GpuPending(lease)
                    if !crate::gpu_lane::is_epoch_active(lease.epoch) =>
                {
                    lease.mark_abandoned();
                    Some((f.viewport, f.bitmap.pixel_width, f.bitmap.pixel_height))
                }
                _ => None,
            });
            if let Some((viewport, pw, ph)) = stale_sheet {
                open.sheet.frame = None;
                open.sheet.asked = None;
                if can_send {
                    resend_sheet(doc_id, open, viewport, pw, ph);
                }
                doc.version += 1;
                changed = true;
            }
        }
        changed
    }
}

/// Invalidates any pending GPU frames from inactive epochs (called from `compositor.rs` after an
/// adapter change).
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn invalidate_pending_gpu() {
    let changed = REGISTRY.with_borrow_mut(|r| invalidate_pending_in(r, true));
    if changed {
        super::redraw();
    }
}

/// Awaiting one-shot Windows `NativeSurface` import inside `OfficeCompositor::prepare`.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub struct PendingGpuFrame {
    pub doc_id: u64,
    pub(crate) target: Target,
    pub seq: u64,
    pub lease: std::sync::Arc<crate::gpu_lane::GpuFrameLease>,
}

/// Collects all un-imported Windows `GpuPending` frames across open documents so shared pool slots
/// are copied and released in one compositor frame (preventing off-screen prefetches from starving
/// the bounded ring pool).
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn collect_pending_gpu() -> Vec<PendingGpuFrame> {
    REGISTRY.with_borrow(|r| {
        let mut out = Vec::new();
        for (&doc_id, doc) in &r.docs {
            let State::Open(open) = &doc.state else { continue };
            for (&page, slot) in &open.bitmaps {
                if let Some(bmp) = &slot.bitmap
                    && let super::BitmapPixels::GpuPending(lease) = &bmp.pixels
                {
                    out.push(PendingGpuFrame {
                        doc_id,
                        target: Target::Page(page),
                        seq: bmp.seq,
                        lease: std::sync::Arc::clone(lease),
                    });
                }
            }
            if let Some(frame) = &open.sheet.frame
                && let super::BitmapPixels::GpuPending(lease) = &frame.bitmap.pixels
            {
                out.push(PendingGpuFrame {
                    doc_id,
                    target: Target::Sheet,
                    seq: frame.bitmap.seq,
                    lease: std::sync::Arc::clone(lease),
                });
            }
        }
        out
    })
}

/// Promotes an imported `GpuPending` frame (matched by `seq`) to a host-owned `GpuImported`
/// `Bgra8Unorm` texture bound to `device`.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn promote_gpu_frame(
    doc_id: u64,
    target: Target,
    seq: u64,
    device: rune::compose::DeviceKey,
    surface: rune::native_surface::ImportedSurface,
) {
    REGISTRY.with_borrow_mut(|r| {
        let Some(doc) = r.docs.get_mut(&doc_id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        match target {
            Target::Page(page) => {
                if let Some(slot) = open.bitmaps.get_mut(&page)
                    && let Some(prev) = slot.bitmap.as_deref()
                    && prev.seq == seq
                {
                    slot.bitmap = Some(std::sync::Arc::new(super::Bitmap {
                        seq: prev.seq,
                        css_width: prev.css_width,
                        css_height: prev.css_height,
                        pixel_width: prev.pixel_width,
                        pixel_height: prev.pixel_height,
                        pixels: super::BitmapPixels::GpuImported { device, surface },
                    }));
                }
            }
            Target::Sheet => {
                if let Some(prev) = open.sheet.frame.as_deref()
                    && prev.bitmap.seq == seq
                {
                    open.sheet.frame = Some(std::sync::Arc::new(super::SheetFrame {
                        bitmap: super::Bitmap {
                            seq: prev.bitmap.seq,
                            css_width: prev.bitmap.css_width,
                            css_height: prev.bitmap.css_height,
                            pixel_width: prev.bitmap.pixel_width,
                            pixel_height: prev.bitmap.pixel_height,
                            pixels: super::BitmapPixels::GpuImported { device, surface },
                        },
                        grid: prev.grid.clone(),
                        links: prev.links.clone(),
                        viewport: prev.viewport,
                    }));
                }
            }
        }
    });
}

/// Clears a `GpuPending` frame after import failure and immediately re-requests it over the active
/// (fallback RGBA8 byte) lane so the page or sheet renders seamlessly without showing an error.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn retry_after_gpu_fallback(doc_id: u64, target: Target, seq: u64) {
    let mut woke = false;
    REGISTRY.with_borrow_mut(|r| {
        let Some(doc) = r.docs.get_mut(&doc_id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        match target {
            Target::Page(page) => {
                if let Some(slot) = open.bitmaps.get_mut(&page)
                    && slot.bitmap.as_deref().is_some_and(|b| b.seq == seq)
                {
                    let want = slot.asked_size;
                    slot.bitmap = None;
                    slot.asked_size = None;
                    if let Some(size) = want {
                        resend_page(doc_id, open, page, size);
                    }
                    doc.version += 1;
                    woke = true;
                }
            }
            Target::Sheet => {
                if let Some(prev) = open.sheet.frame.as_deref()
                    && prev.bitmap.seq == seq
                {
                    let (vp, pw, ph) = (prev.viewport, prev.bitmap.pixel_width, prev.bitmap.pixel_height);
                    open.sheet.frame = None;
                    open.sheet.asked = None;
                    resend_sheet(doc_id, open, vp, pw, ph);
                    doc.version += 1;
                    woke = true;
                }
            }
        }
    });
    if woke {
        super::redraw();
    }
}

/// Drops a `GpuImported` texture bound to a stale `DeviceKey` (after GPU device reset) and
/// re-requests the page or sheet on the current device.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn invalidate_mark_device(mark: u32, stale_device: rune::compose::DeviceKey) {
    let mut woke = false;
    REGISTRY.with_borrow_mut(|r| {
        let Some(&(doc_id, target)) = r.marks.get(&mark) else { return };
        let Some(doc) = r.docs.get_mut(&doc_id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        match target {
            Target::Page(page) => {
                if let Some(slot) = open.bitmaps.get_mut(&page)
                    && slot.bitmap.as_deref().is_some_and(|b| {
                        matches!(b.pixels, super::BitmapPixels::GpuImported { device, .. } if device == stale_device)
                    })
                {
                    let want = slot.asked_size;
                    slot.bitmap = None;
                    slot.asked_size = None;
                    if let Some(size) = want {
                        resend_page(doc_id, open, page, size);
                    }
                    doc.version += 1;
                    woke = true;
                }
            }
            Target::Sheet => {
                if let Some(prev) = open.sheet.frame.as_deref()
                    && matches!(prev.bitmap.pixels, super::BitmapPixels::GpuImported { device, .. } if device == stale_device)
                {
                    let (vp, pw, ph) = (prev.viewport, prev.bitmap.pixel_width, prev.bitmap.pixel_height);
                    open.sheet.frame = None;
                    open.sheet.asked = None;
                    resend_sheet(doc_id, open, vp, pw, ph);
                    doc.version += 1;
                    woke = true;
                }
            }
        }
    });
    if woke {
        super::redraw();
    }
}

/// Returns approximate CPU heap bytes retained by open Office documents: `(doc_bytes, rgba_bitmap_bytes)`.
/// Shared/imported GPU frames contribute `0` CPU pixel bytes.
pub fn memory_bytes() -> (usize, usize) {
    REGISTRY.with_borrow(|r| {
        let mut docs = 0usize;
        let mut bitmaps = 0usize;
        for doc in r.docs.values() {
            docs = docs.saturating_add(doc.bytes.capacity());
            if let State::Open(open) = &doc.state {
                for slot in open.bitmaps.values() {
                    if let Some(bmp) = &slot.bitmap {
                        bitmaps = bitmaps.saturating_add(bmp.heap_bytes());
                    }
                }
                if let Some(frame) = &open.sheet.frame {
                    bitmaps = bitmaps.saturating_add(frame.bitmap.heap_bytes());
                }
            }
        }
        (docs, bitmaps)
    })
}

/// Number of currently resident GPU-backed frames (`GpuPending` + `GpuImported`) across all open
/// Office documents on macOS.
#[cfg(target_os = "macos")]
pub(crate) fn resident_gpu_frame_count() -> u32 {
    REGISTRY.with_borrow(|r| {
        let mut count = 0u32;
        for doc in r.docs.values() {
            let State::Open(open) = &doc.state else { continue };
            for slot in open.bitmaps.values() {
                if slot.bitmap.as_ref().is_some_and(|b| {
                    matches!(b.pixels, BitmapPixels::GpuPending(_) | BitmapPixels::GpuImported { .. })
                }) {
                    count = count.saturating_add(1);
                }
            }
            if open.sheet.frame.as_ref().is_some_and(|f| {
                matches!(
                    f.bitmap.pixels,
                    BitmapPixels::GpuPending(_) | BitmapPixels::GpuImported { .. }
                )
            }) {
                count = count.saturating_add(1);
            }
        }
        count
    })
}
