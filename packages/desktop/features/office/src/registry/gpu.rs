//! Bitmap pixel backing enum and cross-process GPU frame acceptance, promotion, fallback
//! retry, device-reset invalidation, and CPU heap accounting for the Office registry.

use std::sync::Arc;

use office_protocol::{GpuFrame, GridMeta, HyperlinkRegion, Request, Response};

#[cfg(any(target_os = "windows", target_os = "macos"))]
use super::bitmaps::enforce_budget;
use super::{Open, REGISTRY, Registry, State, Target};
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
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn gpu_pending(css_width: f64, css_height: f64, lease: crate::gpu_lane::GpuFrameLease) -> Self {
        Self {
            seq: super::next_bitmap_seq(),
            css_width,
            css_height,
            pixel_width: lease.width,
            pixel_height: lease.height,
            pixels: BitmapPixels::GpuPending(Arc::new(lease)),
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn with_pixels(&self, pixels: BitmapPixels) -> Self {
        Self {
            seq: self.seq,
            css_width: self.css_width,
            css_height: self.css_height,
            pixel_width: self.pixel_width,
            pixel_height: self.pixel_height,
            pixels,
        }
    }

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

/// One viewport of a sheet: its rendered bitmap, the grid its headers follow, and its links.
pub struct SheetFrame {
    pub bitmap: Bitmap,
    pub grid: GridMeta,
    pub links: Vec<HyperlinkRegion>,
    pub viewport: [f64; 4],
}

/// What the compositor draws for a mark: a page's bitmap or a sheet's frame.
pub enum PageDraw {
    Page(Arc<Bitmap>),
    Sheet(Arc<SheetFrame>),
}

impl PageDraw {
    pub fn bitmap(&self) -> &Bitmap {
        match self {
            PageDraw::Page(bmp) => bmp,
            PageDraw::Sheet(frame) => &frame.bitmap,
        }
    }

    pub fn version(&self) -> u64 {
        self.bitmap().seq
    }
}

impl Open {
    pub(super) fn request_page(&mut self, doc_id: u64, page: usize, size: [u32; 2]) {
        self.page_ticket += 1;
        let ticket = self.page_ticket;
        if let Some(slot) = self.bitmaps.get_mut(&page) {
            slot.ticket = ticket;
            slot.asked_size = Some(size);
            slot.failed = false;
        }
        engine::send(Request::RenderPage { doc_id, page, pixel_width: size[0], pixel_height: size[1], ticket }, None);
    }

    pub(super) fn for_each_bitmap(&self, mut f: impl FnMut(Target, &Bitmap)) {
        for (&page, slot) in &self.bitmaps {
            if let Some(bmp) = &slot.bitmap {
                f(Target::Page(page), bmp);
            }
        }
        if let Some(frame) = &self.sheet.frame {
            f(Target::Sheet, &frame.bitmap);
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
    if let Response::PageGpu { frame, .. } | Response::FrameGpu { frame, .. } = resp {
        crate::gpu_lane::discard_unaccepted_frame(frame);
    }
}

fn clamped_sheet_dims(open: &Open, viewport: [f64; 4]) -> (u32, u32) {
    let max = f64::from(office_protocol::gpu::MAX_GPU_FRAME_DIM);
    let ratio = if open.sheet.ratio.is_finite() && open.sheet.ratio > 0.0 { open.sheet.ratio.clamp(0.5, 4.0) } else { 1.0 };
    let vw = if viewport[2].is_finite() && viewport[2] > 0.0 { viewport[2] } else { 1.0 };
    let vh = if viewport[3].is_finite() && viewport[3] > 0.0 { viewport[3] } else { 1.0 };
    ((vw * ratio).round().clamp(1.0, max) as u32, (vh * ratio).round().clamp(1.0, max) as u32)
}

fn resend_sheet(doc_id: u64, open: &mut Open, viewport: [f64; 4], pixel_width: u32, pixel_height: u32) {
    let max = office_protocol::gpu::MAX_GPU_FRAME_DIM;
    let ratio = if open.sheet.ratio.is_finite() && open.sheet.ratio > 0.0 { open.sheet.ratio.clamp(0.5, 4.0) } else { 1.0 };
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

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn acquire_valid_gpu_lease(frame: &GpuFrame, payload: &[u8], tag: &str) -> Option<crate::gpu_lane::GpuFrameLease> {
    if !payload.is_empty() {
        crate::gpu_lane::discard_unaccepted_frame(frame);
        let _ = crate::gpu_lane::report_import_failed(frame.epoch, format!("unexpected binary payload on {tag}"));
        return None;
    }
    crate::gpu_lane::acquire_frame_lease(frame).ok()
}

/// Validates and installs a GPU-backed page frame preserving exact per-page `ticket` matching.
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
    if !open.bitmaps.get(&page).is_some_and(|slot| slot.ticket == ticket) {
        crate::gpu_lane::discard_unaccepted_frame(&frame);
        return false;
    }
    let want = open.bitmaps.get(&page).and_then(|s| s.asked_size);
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    if let Some(lease) = acquire_valid_gpu_lease(&frame, payload, "PageGpu") {
        if let Some(slot) = open.bitmaps.get_mut(&page) {
            slot.bitmap = Some(Arc::new(Bitmap::gpu_pending(css_width, css_height, lease)));
            slot.failed = false;
        }
        enforce_budget(open);
        return open.bitmaps.get(&page).is_some_and(|s| s.bitmap.is_some());
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (css_width, css_height, payload);
        crate::gpu_lane::discard_unaccepted_frame(&frame);
    }
    if let Some(size) = want {
        open.request_page(doc_id, page, size);
    }
    false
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
    if !(sheet == open.sheet.index && ticket > open.sheet.shown_ticket && ticket <= open.sheet.ticket) {
        crate::gpu_lane::discard_unaccepted_frame(&frame);
        return false;
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    if let Some(lease) = acquire_valid_gpu_lease(&frame, payload, "FrameGpu") {
        open.sheet.shown_ticket = ticket;
        open.sheet.frame = Some(Arc::new(SheetFrame {
            bitmap: Bitmap::gpu_pending(css_width, css_height, lease),
            grid,
            links,
            viewport,
        }));
        return true;
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (css_width, css_height, grid, links, payload);
        crate::gpu_lane::discard_unaccepted_frame(&frame);
    }
    if ticket == open.sheet.ticket {
        let vp = open.sheet.asked.unwrap_or(viewport);
        let (pw, ph) = clamped_sheet_dims(open, vp);
        resend_sheet(doc_id, open, vp, pw, ph);
    }
    false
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
                    Some(BitmapPixels::GpuPending(lease)) if !crate::gpu_lane::is_epoch_active(lease.epoch) => {
                        Some((page, slot.asked_size))
                    }
                    _ => None,
                })
                .collect();
            for (page, asked) in stale_pages {
                if let Some(slot) = open.bitmaps.get_mut(&page) {
                    if let Some(bmp) = slot.bitmap.take()
                        && let BitmapPixels::GpuPending(lease) = &bmp.pixels
                    {
                        lease.mark_abandoned();
                    }
                    slot.asked_size = None;
                }
                if can_send && let Some(size) = asked {
                    open.request_page(doc_id, page, size);
                }
                doc.version += 1;
                changed = true;
            }
            let stale_sheet = open.sheet.frame.as_deref().and_then(|f| match &f.bitmap.pixels {
                BitmapPixels::GpuPending(lease) if !crate::gpu_lane::is_epoch_active(lease.epoch) => {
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

/// Invalidates any pending GPU frames from inactive epochs (called after an adapter change).
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn invalidate_pending_gpu() {
    if REGISTRY.with_borrow_mut(|r| invalidate_pending_in(r, true)) {
        super::redraw();
    }
}

/// Awaiting one-shot `NativeSurface` import inside `OfficeCompositor::prepare`.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub struct PendingGpuFrame {
    pub doc_id: u64,
    pub(crate) target: Target,
    pub seq: u64,
    pub lease: Arc<crate::gpu_lane::GpuFrameLease>,
}

/// Collects all un-imported `GpuPending` frames across open documents so shared pool slots are
/// copied and released in one compositor frame.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn collect_pending_gpu() -> Vec<PendingGpuFrame> {
    REGISTRY.with_borrow(|r| {
        let mut out = Vec::new();
        for (&doc_id, doc) in &r.docs {
            let State::Open(open) = &doc.state else { continue };
            open.for_each_bitmap(|target, bmp| {
                if let BitmapPixels::GpuPending(lease) = &bmp.pixels {
                    out.push(PendingGpuFrame { doc_id, target, seq: bmp.seq, lease: Arc::clone(lease) });
                }
            });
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
        let imported = BitmapPixels::GpuImported { device, surface };
        match target {
            Target::Page(page) => {
                if let Some(slot) = open.bitmaps.get_mut(&page)
                    && let Some(prev) = slot.bitmap.as_deref()
                    && prev.seq == seq
                {
                    slot.bitmap = Some(Arc::new(prev.with_pixels(imported)));
                }
            }
            Target::Sheet => {
                if let Some(prev) = open.sheet.frame.as_deref()
                    && prev.bitmap.seq == seq
                {
                    open.sheet.frame = Some(Arc::new(SheetFrame {
                        bitmap: prev.bitmap.with_pixels(imported),
                        grid: prev.grid.clone(),
                        links: prev.links.clone(),
                        viewport: prev.viewport,
                    }));
                }
            }
        }
    });
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn invalidate_target_if(doc_id: u64, target: Target, matches: impl Fn(&Bitmap) -> bool) {
    let mut woke = false;
    REGISTRY.with_borrow_mut(|r| {
        let Some(doc) = r.docs.get_mut(&doc_id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        match target {
            Target::Page(page) => {
                if let Some(slot) = open.bitmaps.get_mut(&page)
                    && slot.bitmap.as_deref().is_some_and(&matches)
                {
                    let want = slot.asked_size;
                    slot.bitmap = None;
                    slot.asked_size = None;
                    if let Some(size) = want {
                        open.request_page(doc_id, page, size);
                    }
                    doc.version += 1;
                    woke = true;
                }
            }
            Target::Sheet => {
                if let Some(prev) = open.sheet.frame.as_deref()
                    && matches(&prev.bitmap)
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

/// Ensures a visible mark whose cached bitmap is GPU-backed (`GpuPending` or `GpuImported`) is
/// re-requested once over the active RGBA8 byte lane so CPU consumers do not stay stuck blank when
/// `asked_size` already matches `want`.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn request_rgba_for_mark(mark: u32, want: [u32; 2]) {
    REGISTRY.with_borrow_mut(|r| {
        let Some((doc_id, target)) = r.marks.get(&mark).copied() else { return };
        let Some(doc) = r.docs.get_mut(&doc_id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        let can_send = engine::status() == crate::engine::EngineStatus::Ready;
        match target {
            Target::Page(page) => {
                let Some(slot) = open.bitmaps.get_mut(&page) else { return };
                let Some(bmp) = slot.bitmap.as_deref() else { return };
                if matches!(bmp.pixels, BitmapPixels::Rgba(_)) {
                    return;
                }
                let seq = bmp.seq;
                if let BitmapPixels::GpuPending(lease) = &bmp.pixels
                    && !crate::gpu_lane::is_epoch_active(lease.epoch)
                {
                    lease.mark_abandoned();
                    slot.bitmap = None;
                    slot.asked_size = None;
                    slot.cpu_retry_seq = 0;
                    if can_send {
                        open.request_page(doc_id, page, want);
                    }
                    return;
                }
                if !can_send || slot.cpu_retry_seq == seq {
                    return;
                }
                slot.cpu_retry_seq = seq;
                open.request_page(doc_id, page, want);
            }
            Target::Sheet => {
                let Some(prev) = open.sheet.frame.as_deref() else { return };
                if matches!(prev.bitmap.pixels, BitmapPixels::Rgba(_)) {
                    return;
                }
                let vp = open.sheet.asked.unwrap_or(prev.viewport);
                let (pw, ph) = if open.sheet.asked.is_some() {
                    clamped_sheet_dims(open, vp)
                } else {
                    (prev.bitmap.pixel_width.max(1), prev.bitmap.pixel_height.max(1))
                };
                if let BitmapPixels::GpuPending(lease) = &prev.bitmap.pixels
                    && !crate::gpu_lane::is_epoch_active(lease.epoch)
                {
                    lease.mark_abandoned();
                    open.sheet.frame = None;
                    open.sheet.asked = None;
                    if can_send {
                        resend_sheet(doc_id, open, vp, pw, ph);
                    }
                    return;
                }
                if !can_send || open.sheet.ticket > open.sheet.shown_ticket {
                    return;
                }
                resend_sheet(doc_id, open, vp, pw, ph);
            }
        }
    });
}

/// Clears a `GpuPending` frame after import failure and immediately re-requests it over the active
/// (fallback RGBA8 byte) lane.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) fn retry_after_gpu_fallback(doc_id: u64, target: Target, seq: u64) {
    invalidate_target_if(doc_id, target, |b| b.seq == seq);
}

/// Drops a `GpuImported` texture bound to a stale `DeviceKey` (after GPU device reset) and
/// re-requests the page or sheet on the current device.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn invalidate_mark_device(mark: u32, stale_device: rune::compose::DeviceKey) {
    let Some((doc_id, target)) = REGISTRY.with_borrow(|r| r.marks.get(&mark).copied()) else { return };
    invalidate_target_if(doc_id, target, |b| {
        matches!(b.pixels, BitmapPixels::GpuImported { device, .. } if device == stale_device)
    });
}

/// Returns approximate CPU heap bytes retained by open Office documents: `(doc_bytes, rgba_bitmap_bytes)`.
/// Shared/imported GPU frames contribute `0` CPU pixel bytes.
pub fn memory_bytes() -> (usize, usize) {
    REGISTRY.with_borrow(|r| {
        let (mut docs, mut bitmaps) = (0usize, 0usize);
        for doc in r.docs.values() {
            docs = docs.saturating_add(doc.bytes.len());
            if let State::Open(open) = &doc.state {
                open.for_each_bitmap(|_, bmp| bitmaps = bitmaps.saturating_add(bmp.heap_bytes()));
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
            if let State::Open(open) = &doc.state {
                open.for_each_bitmap(|_, bmp| {
                    if matches!(bmp.pixels, BitmapPixels::GpuPending(_) | BitmapPixels::GpuImported { .. }) {
                        count = count.saturating_add(1);
                    }
                });
            }
        }
        count
    })
}
