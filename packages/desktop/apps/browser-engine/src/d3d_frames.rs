//! Windows GPU frames: each CEF shared texture is copied into one of a tab's few named D3D11
//! shared textures, which the app opens on its own D3D12 device by name.
//!
//! CEF's texture is only valid during `OnAcceleratedPaint`, so the copy finishes before the
//! callback returns, and so before the app hears of the frame. The app signals the tab's named
//! shared fence to a frame's id once it has read that frame; a texture is written again only
//! after the fence passes the id of the frame it holds. The app shows only the newest frame, so
//! a fence at `n` frees every texture holding a frame up to `n`. With every texture still unread
//! the frame is dropped, and the engine repaints the tab once one frees up.

mod probe;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE, HMODULE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use cef::AcceleratedPaintInfo;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FENCE_FLAG_NONE, D3D11_FENCE_FLAG_SHARED,
    D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_RESOURCE_MISC_SHARED,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11Device1, ID3D11Device5,
    ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence, ID3D11Query, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIResource1,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::core::{HSTRING, Interface};

use crate::frame_crop::{PaintFrame, RepaintEffect, RepaintEvent, RepaintNeed, classify, step_repaint, trace_enabled};
use crate::popup_paint::d3d::{PopupOverlay, copy_region, ensure_backing, stamp_popup};
use crate::popup_paint::{PopupRect, popup_source_rect};

/// Shared texture ring depth per tab: 5 absorbs high-refresh (165-240 Hz) swap-chain + IPC jitter
/// while staying well inside Rune's 16-entry opened-texture cache.
const SLOTS: usize = 5;
/// Bound on previous-generation slots kept open across rapid resizes until the host signals the
/// release fence past their frame id, so in-flight `SharedFrame` NT handles never vanish mid-draw.
const MAX_RETIRED: usize = 4;

enum CopySync {
    /// Zero-spin GPU fence + Win32 auto-reset event (D3D11.4).
    Fence {
        context4: ID3D11DeviceContext4,
        fence: ID3D11Fence,
        event: Owned,
        value: AtomicU64,
    },
    /// Fallback event query when `ID3D11DeviceContext4` is unavailable.
    Query(ID3D11Query),
}

/// The engine's D3D11 device, on the app's GPU. COM calls on it happen on CEF's UI thread only.
pub struct Gpu {
    device: ID3D11Device5,
    context: ID3D11DeviceContext,
    sync: CopySync,
}

// SAFETY: D3D11 devices are free-threaded; the immediate context and `sync` (`context4`,
// `fence`, `event`, and fallback `query`) are used only on CEF's UI thread (`OnAcceleratedPaint`
// and the engine's message loop), never concurrently.
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

impl Gpu {
    /// A hardware D3D11 device on `luid` (rejecting missing/incompatible LUIDs, WARP/software
    /// adapters, and drivers lacking shared NT texture/fence import support).
    pub fn new(luid: Option<(i32, u32)>) -> Option<Arc<Self>> {
        let adapter = probe::select_hardware_adapter(luid)?;
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                Some(&adapter),
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .ok()?;
        let device: ID3D11Device5 = device?.cast().ok()?;
        probe::probe_shared_import(&device)?;
        let context = context?;
        let sync = Self::make_fence_sync(&device, &context).or_else(|| {
            let mut query = None;
            unsafe { device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut query)) }
                .ok()?;
            Some(CopySync::Query(query?))
        })?;
        Some(Arc::new(Self { device, context, sync }))
    }

    fn make_fence_sync(device: &ID3D11Device5, context: &ID3D11DeviceContext) -> Option<CopySync> {
        let context4: ID3D11DeviceContext4 = context.cast().ok()?;
        let mut fence: Option<ID3D11Fence> = None;
        // SAFETY: `device` is live; `fence` receives a newly created COM interface.
        unsafe { device.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence) }.ok()?;
        // SAFETY: creates a private auto-reset Win32 event closed by `Owned`.
        let event = unsafe { CreateEventW(None, false, false, windows::core::PCWSTR::null()) }.ok()?;
        Some(CopySync::Fence {
            context4,
            fence: fence?,
            event: Owned(event),
            value: AtomicU64::new(0),
        })
    }

    /// Waits until the GPU has run everything submitted so far (a copy takes ~0.1 ms). False if
    /// the device was lost or it took over a second.
    fn finish(&self) -> bool {
        match &self.sync {
            CopySync::Fence { context4, fence, event, value } => {
                let next = value.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                // SAFETY: `context4`, `fence`, and `event` are owned by `self` and live on CEF's UI thread.
                unsafe {
                    if context4.Signal(fence, next).is_err() {
                        return false;
                    }
                    self.context.Flush();
                    let completed = fence.GetCompletedValue();
                    // `u64::MAX` signals device removal / TDR (ID3D11Fence::GetCompletedValue).
                    if completed == u64::MAX {
                        return false;
                    }
                    if completed >= next {
                        return true;
                    }
                    // Clear any stale signal left by a previously timed-out wait before re-arming.
                    let _ = ResetEvent(event.0);
                    if fence.SetEventOnCompletion(next, event.0).is_err() {
                        return false;
                    }
                    let deadline = Instant::now() + Duration::from_secs(1);
                    loop {
                        let completed = fence.GetCompletedValue();
                        if completed == u64::MAX {
                            return false;
                        }
                        if completed >= next {
                            return true;
                        }
                        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                            return false;
                        };
                        if WaitForSingleObject(event.0, rem.as_millis().clamp(1, 1000) as u32) != WAIT_OBJECT_0 {
                            return false;
                        }
                    }
                }
            }
            CopySync::Query(query) => {
                unsafe {
                    self.context.End(query);
                    self.context.Flush();
                }
                let start = Instant::now();
                loop {
                    let mut done = windows::core::BOOL(0);
                    let polled = unsafe {
                        self.context.GetData(
                            query,
                            Some((&raw mut done).cast()),
                            std::mem::size_of::<windows::core::BOOL>() as u32,
                            0,
                        )
                    };
                    if polled.is_err() || start.elapsed() > Duration::from_secs(1) {
                        return false;
                    }
                    if done.as_bool() {
                        return true;
                    }
                    std::thread::yield_now();
                }
            }
        }
    }
}

/// Result of a popup visibility, geometry, or `PET_POPUP` accelerated paint update.
pub enum PopupOutcome {
    /// Nothing to emit right now.
    None,
    /// A newly composited (or cleanly restored) shared texture frame is ready to send.
    Frame { frame_id: u64, copied: Copied },
    /// No clean view backing could be presented immediately; caller should invalidate `PET_VIEW`.
    NeedsViewInvalidate,
}

/// A frame copied into a shared texture, as the app opens it.
pub struct Copied {
    pub width: u32,
    pub height: u32,
    pub texture: String,
    pub release_fence: String,
}

/// Explicit GPU texture ring phase for one tab.
enum RingSlots {
    /// No textures allocated (before first frame, after freeze/eviction, or after disconnect).
    Empty,
    /// Live streaming ring (`SLOTS` textures at `size`).
    Active { size: (u32, u32), slots: Vec<Slot> },
    /// Single last-frame texture kept alive while hidden so switching back draws on Frame 0
    /// with zero IPC roundtrip; retired behind the first post-wake frame's release fence.
    Retained { slot: Slot },
}

/// One tab's shared textures and release fence.
pub struct TabFrames {
    gpu: Arc<Gpu>,
    tab_id: u64,
    tag: String,
    generation: u64,
    ring: RingSlots,
    /// Unread or post-wake retained slots from prior generations kept open until the host's
    /// release fence passes their frame id.
    retired: Vec<Slot>,
    release: Option<Release>,
    /// Last completed host release-fence value observed at host reset / slot release; host
    /// acceptance is confirmed once `completed_read()` advances strictly past this baseline.
    read_baseline: u64,
    /// Explicit repaint recovery state (`Idle`, `WaitingForSlot`, `WaitingForUnscaled`, `AllowFallback`).
    repaint: RepaintNeed,
    /// Active OSR popup widget backing textures (`PET_POPUP`), empty when closed.
    popup: PopupOverlay,
}

struct Slot {
    texture: ID3D11Texture2D,
    _handle: Owned,
    name: String,
    /// The frame it holds, 0 for none.
    frame: u64,
}

struct Release {
    fence: ID3D11Fence,
    _handle: Owned,
    name: String,
}

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// SAFETY: as for `Gpu`: only CEF's UI thread touches these, behind the tab's mutex.
unsafe impl Send for TabFrames {}

impl TabFrames {
    pub fn new(gpu: Arc<Gpu>, tab_id: u64) -> Self {
        Self {
            gpu,
            tab_id,
            tag: format!("opencode-browser-{}-{tab_id}", std::process::id()),
            generation: 0,
            ring: RingSlots::Empty,
            retired: Vec::new(),
            release: None,
            read_baseline: 0,
            repaint: RepaintNeed::Idle,
            popup: PopupOverlay::default(),
        }
    }

    fn completed_read(&self) -> u64 {
        // SAFETY: `r.fence` is an owned live `ID3D11Fence` created on `self.gpu.device`.
        self.release
            .as_ref()
            .map_or(0, |r| unsafe { r.fence.GetCompletedValue() })
    }

    /// True once the host has signaled this tab's shared release fence beyond `read_baseline`
    /// (confirming host acceptance/presentation on the current connection, excluding `u64::MAX` TDR).
    pub fn has_accepted_frame(&self) -> bool {
        let read = self.completed_read();
        read != u64::MAX && read > self.read_baseline
    }

    /// Releases any previous-generation slots whose frames the host has finished reading.
    pub fn prune_retired(&mut self) {
        if self.retired.is_empty() {
            return;
        }
        let read = self.completed_read();
        self.retired.retain(|s| s.frame > read);
    }

    /// Copies CEF's shared texture `cef_handle` (valid during this paint only) into a free
    /// texture as frame `frame_id`. Crops unscaled `content_rect` sub-rectangles to strip
    /// `FrameSinkVideoCapturer` resize pillarboxes/letterboxes and skips scaled intermediate
    /// frames (failing open after bounded retries). When an OSR popup widget is visible, retains
    /// the clean view in a private texture and stamps the cached popup on top.
    pub fn copy(&mut self, cef_handle: HANDLE, info: &AcceleratedPaintInfo, frame_id: u64, scale: f32) -> Option<Copied> {
        let source: ID3D11Texture2D = unsafe { self.gpu.device.cast::<ID3D11Device1>().ok()?.OpenSharedResource1(cef_handle) }.ok()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.Width == 0 || desc.Height == 0 {
            return None;
        }
        let kind = classify(info, desc.Width, desc.Height);
        if trace_enabled() && kind != PaintFrame::Full {
            eprintln!(
                "browser-frame tab={} id={} kind={kind:?} tex={}x{} content=({},{},{}x{}) has_src={} src={}x{}",
                self.tab_id,
                frame_id,
                desc.Width,
                desc.Height,
                info.extra.content_rect.x,
                info.extra.content_rect.y,
                info.extra.content_rect.width,
                info.extra.content_rect.height,
                info.extra.has_source_size,
                info.extra.source_size.width,
                info.extra.source_size.height,
            );
        }
        let (out_w, out_h, crop, was_fallback) = match kind {
            PaintFrame::Full => (desc.Width, desc.Height, None, false),
            PaintFrame::Cropped(rect) => (rect.width, rect.height, Some(rect), false),
            PaintFrame::ScaledDrop => {
                self.prune_retired();
                if step_repaint(&mut self.repaint, RepaintEvent::SkippedTransient { now: Instant::now() })
                    != RepaintEffect::PresentFallback
                {
                    return None;
                }
                (desc.Width, desc.Height, None, true)
            }
        };
        // Ensure the shared release fence exists before `resize()` inspects completed reads.
        let _ = self.release()?;
        let needs_resize = !matches!(&self.ring, RingSlots::Active { size, .. } if *size == (out_w, out_h));
        if needs_resize {
            self.resize(out_w, out_h, frame_id)?;
        }
        let read = self.completed_read();
        self.retired.retain(|s| s.frame > read);
        let RingSlots::Active { slots, .. } = &mut self.ring else {
            return None;
        };
        let Some(slot) = slots.iter_mut().filter(|s| s.frame <= read).min_by_key(|s| s.frame) else {
            step_repaint(&mut self.repaint, RepaintEvent::RingFull);
            return None;
        };
        let mut wrote_view_backing = false;
        let mut stamped = false;
        if self.popup.shown {
            if let Some(view_tex) = ensure_backing(&mut self.popup.view, &self.gpu.device, out_w, out_h) {
                copy_region(&self.gpu.context, view_tex, &source, crop);
                // SAFETY: `slot.texture` and `view_tex` are both `out_w × out_h` `B8G8R8A8_UNORM`.
                unsafe { self.gpu.context.CopyResource(&slot.texture, view_tex) };
                wrote_view_backing = true;
            } else {
                copy_region(&self.gpu.context, &slot.texture, &source, crop);
            }
            if let (Some(popup), Some(rect)) = (self.popup.popup.as_ref(), self.popup.rect) {
                stamped = stamp_popup(&self.gpu.context, &slot.texture, (out_w, out_h), popup, rect, scale);
            }
        } else {
            self.popup.view = None;
            copy_region(&self.gpu.context, &slot.texture, &source, crop);
        }
        if !self.gpu.finish() {
            if wrote_view_backing {
                self.popup.view = None;
            }
            return None;
        }
        slot.frame = frame_id;
        self.popup.slot_dirty = stamped;
        if !was_fallback {
            step_repaint(&mut self.repaint, RepaintEvent::Delivered);
        }
        let release_fence = self.release.as_ref()?.name.clone();
        Some(Copied {
            width: out_w,
            height: out_h,
            texture: slot.name.clone(),
            release_fence,
        })
    }

    /// Shows or hides the tab's OSR popup overlay. On hide, re-presents the clean view backing
    /// immediately (or asks the caller to invalidate `PET_VIEW` if no slot is free) and frees
    /// both private backing textures.
    pub fn on_popup_show(
        &mut self,
        show: bool,
        awake: bool,
        next_frame_id: impl FnOnce() -> u64,
    ) -> PopupOutcome {
        if show {
            self.popup.shown = true;
            self.popup.popup = None;
            return PopupOutcome::None;
        }
        self.popup.shown = false;
        self.popup.rect = None;
        self.popup.popup = None;
        let was_dirty = std::mem::replace(&mut self.popup.slot_dirty, false);
        let clean_view = self.popup.view.take();
        if !was_dirty || !awake {
            return PopupOutcome::None;
        }
        let Some(clean) = clean_view else {
            return PopupOutcome::NeedsViewInvalidate;
        };
        let Some(release_name) = self.release.as_ref().map(|r| r.name.clone()) else {
            return PopupOutcome::NeedsViewInvalidate;
        };
        let read = self.completed_read();
        self.retired.retain(|s| s.frame > read);
        let RingSlots::Active { size, slots } = &mut self.ring else {
            return PopupOutcome::NeedsViewInvalidate;
        };
        if *size != (clean.width, clean.height) {
            return PopupOutcome::NeedsViewInvalidate;
        }
        let Some(slot) = slots.iter_mut().filter(|s| s.frame <= read).min_by_key(|s| s.frame) else {
            step_repaint(&mut self.repaint, RepaintEvent::RingFull);
            return PopupOutcome::NeedsViewInvalidate;
        };
        // SAFETY: `slot.texture` and `clean.texture` have matching `(clean.width, clean.height)` BGRA format.
        unsafe { self.gpu.context.CopyResource(&slot.texture, &clean.texture) };
        if !self.gpu.finish() {
            return PopupOutcome::NeedsViewInvalidate;
        }
        let frame_id = next_frame_id();
        slot.frame = frame_id;
        PopupOutcome::Frame {
            frame_id,
            copied: Copied {
                width: clean.width,
                height: clean.height,
                texture: slot.name.clone(),
                release_fence: release_name,
            },
        }
    }

    /// Updates the OSR popup's logical view rect. Drops the cached popup texture on resize and
    /// re-composites immediately if an already-painted popup moved at the same size.
    pub fn on_popup_size(
        &mut self,
        rect: Option<PopupRect>,
        scale: f32,
        awake: bool,
        next_frame_id: impl FnOnce() -> u64,
    ) -> PopupOutcome {
        let Some(next) = rect else {
            self.popup.rect = None;
            self.popup.popup = None;
            return PopupOutcome::None;
        };
        if self.popup.rect.is_some_and(|prev| prev.width != next.width || prev.height != next.height) {
            self.popup.popup = None;
        }
        let moved = self.popup.rect != Some(next);
        self.popup.rect = Some(next);
        if moved && awake && self.popup.shown && self.popup.popup.is_some() {
            self.present_cached_popup(scale, false, next_frame_id)
        } else {
            PopupOutcome::None
        }
    }

    /// Copies CEF's `PET_POPUP` shared texture (valid only during `OnAcceleratedPaint`) into the
    /// private popup backing texture and composites it over the tab's clean view frame.
    pub fn copy_popup(
        &mut self,
        cef_handle: HANDLE,
        info: &AcceleratedPaintInfo,
        scale: f32,
        next_frame_id: impl FnOnce() -> u64,
    ) -> PopupOutcome {
        if !self.popup.shown || cef_handle.0.is_null() {
            return PopupOutcome::None;
        }
        let Ok(dev1) = self.gpu.device.cast::<ID3D11Device1>() else {
            return PopupOutcome::None;
        };
        let Ok(source) = (unsafe { dev1.OpenSharedResource1::<ID3D11Texture2D>(cef_handle) }) else {
            return PopupOutcome::None;
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.Width == 0 || desc.Height == 0 {
            return PopupOutcome::None;
        }
        let src_rect = popup_source_rect(info, desc.Width, desc.Height);
        let Some(popup_tex) = ensure_backing(&mut self.popup.popup, &self.gpu.device, src_rect.width, src_rect.height) else {
            return PopupOutcome::None;
        };
        let crop = (src_rect.x != 0 || src_rect.y != 0 || src_rect.width != desc.Width || src_rect.height != desc.Height)
            .then_some(src_rect);
        copy_region(&self.gpu.context, popup_tex, &source, crop);
        self.present_cached_popup(scale, true, next_frame_id)
    }

    /// Composites `self.popup.popup` over the clean view backing into a free ring slot.
    /// When `flush_popup_copy` is true, always calls `gpu.finish()` before returning so an
    /// in-flight copy from CEF's transient shared texture completes before the callback exits.
    fn present_cached_popup(
        &mut self,
        scale: f32,
        flush_popup_copy: bool,
        next_frame_id: impl FnOnce() -> u64,
    ) -> PopupOutcome {
        let read = self.completed_read();
        self.retired.retain(|s| s.frame > read);
        let release_name = self.release.as_ref().map(|r| r.name.clone());
        let mut snapshotted_view = false;
        let active_size = match &self.ring {
            RingSlots::Active { size, slots } => {
                let (w, h) = *size;
                let has_view = matches!(&self.popup.view, Some(v) if v.width == w && v.height == h);
                if !has_view && !self.popup.slot_dirty
                    && let Some(newest) = slots.iter().filter(|s| s.frame > 0).max_by_key(|s| s.frame)
                    && let Some(view_tex) = ensure_backing(&mut self.popup.view, &self.gpu.device, w, h)
                {
                    // SAFETY: `newest.texture` is a clean, finished `w × h` BGRA frame; reading it
                    // does not race with concurrent host reads.
                    unsafe { self.gpu.context.CopyResource(view_tex, &newest.texture) };
                    snapshotted_view = true;
                }
                Some((w, h))
            }
            RingSlots::Empty | RingSlots::Retained { .. } => None,
        };
        let view_ready = active_size.is_some_and(|(w, h)| {
            matches!(&self.popup.view, Some(v) if v.width == w && v.height == h)
        });
        if let (Some((out_w, out_h)), Some(release_name), Some(rect), Some(popup), Some(view)) = (
            active_size.filter(|_| view_ready),
            release_name,
            self.popup.rect,
            self.popup.popup.as_ref(),
            self.popup.view.as_ref(),
        ) && let RingSlots::Active { slots, .. } = &mut self.ring
        {
            if let Some(slot) = slots.iter_mut().filter(|s| s.frame <= read).min_by_key(|s| s.frame) {
                // SAFETY: `slot.texture` and `view.texture` match `(out_w, out_h)` BGRA.
                unsafe { self.gpu.context.CopyResource(&slot.texture, &view.texture) };
                let stamped = stamp_popup(&self.gpu.context, &slot.texture, (out_w, out_h), popup, rect, scale);
                if !self.gpu.finish() {
                    if flush_popup_copy {
                        self.popup.popup = None;
                    }
                    if snapshotted_view {
                        self.popup.view = None;
                    }
                    return PopupOutcome::None;
                }
                let frame_id = next_frame_id();
                slot.frame = frame_id;
                self.popup.slot_dirty = stamped;
                return PopupOutcome::Frame {
                    frame_id,
                    copied: Copied {
                        width: out_w,
                        height: out_h,
                        texture: slot.name.clone(),
                        release_fence: release_name,
                    },
                };
            }
            if flush_popup_copy && !self.gpu.finish() {
                self.popup.popup = None;
                if snapshotted_view {
                    self.popup.view = None;
                }
                return PopupOutcome::None;
            }
            step_repaint(&mut self.repaint, RepaintEvent::RingFull);
            return PopupOutcome::None;
        }
        if flush_popup_copy && !self.gpu.finish() {
            self.popup.popup = None;
            if snapshotted_view {
                self.popup.view = None;
            }
            return PopupOutcome::None;
        }
        if !view_ready && self.popup.rect.is_some() {
            PopupOutcome::NeedsViewInvalidate
        } else {
            PopupOutcome::None
        }
    }

    /// Re-arms transient resize filtering if a prior mismatch failed open.
    pub fn on_resize(&mut self) {
        step_repaint(&mut self.repaint, RepaintEvent::Resized);
    }

    /// Earliest instant at which the engine loop should wake to poll this tab's repaint state.
    pub fn wake_at(&self, now: Instant, slot_retry: Duration) -> Option<Instant> {
        self.repaint.wake_at(now, slot_retry)
    }

    /// Prunes retired slots and steps the repaint state machine; returns `true` when the caller
    /// should invalidate the tab.
    pub fn poll_repaint(&mut self, now: Instant) -> bool {
        self.prune_retired();
        let has_free_slot = self.has_free();
        step_repaint(&mut self.repaint, RepaintEvent::Poll { now, has_free_slot })
            == RepaintEffect::Invalidate
    }

    /// Whether a texture is free for the next frame.
    pub fn has_free(&self) -> bool {
        let Some(release) = &self.release else { return true };
        let read = unsafe { release.fence.GetCompletedValue() };
        match &self.ring {
            RingSlots::Empty | RingSlots::Retained { .. } => true,
            RingSlots::Active { slots, .. } => slots.iter().any(|s| s.frame <= read),
        }
    }

    /// A new app connected: the old one reads nothing more, so every texture is free and host
    /// acceptance re-arms from the current release-fence value.
    pub fn forget_reads(&mut self) {
        let read = self.completed_read();
        if read != u64::MAX {
            self.read_baseline = read;
        }
        self.popup.clear_textures();
        self.retired.clear();
        match &mut self.ring {
            RingSlots::Active { slots, .. } => {
                for slot in slots {
                    slot.frame = 0;
                }
            }
            RingSlots::Empty | RingSlots::Retained { .. } => {
                self.ring = RingSlots::Empty;
            }
        }
        step_repaint(&mut self.repaint, RepaintEvent::Cleared);
    }

    /// Drops 4 of 5 streaming ring textures while a tab hides, retaining only the single newest
    /// painted slot (across active and retired generations) so switching back renders immediately
    /// on Frame 0 with zero blank flash.
    pub fn retain_latest_slot(&mut self) {
        self.popup.clear_textures();
        step_repaint(&mut self.repaint, RepaintEvent::Cleared);
        let retired = std::mem::take(&mut self.retired);
        let active: Vec<Slot> = match std::mem::replace(&mut self.ring, RingSlots::Empty) {
            RingSlots::Empty => Vec::new(),
            RingSlots::Retained { slot } => vec![slot],
            RingSlots::Active { slots, .. } => slots,
        };
        self.ring = match active
            .into_iter()
            .chain(retired)
            .filter(|s| s.frame > 0)
            .max_by_key(|s| s.frame)
        {
            Some(slot) => RingSlots::Retained { slot },
            None => RingSlots::Empty,
        };
    }

    /// Drops every shared D3D11 texture (freeze, LRU eviction, or disconnect) to release all
    /// GPU/shared memory. The next `copy()` allocates a fresh generation so handles never collide.
    pub fn release_slots(&mut self) {
        let read = self.completed_read();
        if read != u64::MAX {
            self.read_baseline = read;
        }
        self.popup.clear_textures();
        self.ring = RingSlots::Empty;
        self.retired.clear();
        step_repaint(&mut self.repaint, RepaintEvent::Cleared);
    }

    fn resize(&mut self, width: u32, height: u32, wake_frame_id: u64) -> Option<()> {
        self.popup.view = None;
        self.popup.slot_dirty = false;
        let read = self.completed_read();
        self.retired.retain(|s| s.frame > read);
        // The host's `NativeSurface` keeps only the newest pushed frame, so retaining the single
        // highest unread slot (or the single hidden snapshot across its first post-wake frame)
        // keeps any in-flight handle open while bounding retired VRAM.
        match std::mem::replace(&mut self.ring, RingSlots::Empty) {
            RingSlots::Empty => {}
            RingSlots::Retained { mut slot } => {
                // The host may reopen this retained snapshot on Frame 0 of a tab switch even
                // though `read` already passed its original frame id before hide; keep its handle
                // open until the host signals the fence for the replacement `wake_frame_id`.
                slot.frame = wake_frame_id;
                self.retired.push(slot);
                self.retired.sort_by_key(|s| s.frame);
            }
            RingSlots::Active { slots, .. } => {
                if let Some(newest_unread) = slots.into_iter().filter(|s| s.frame > read).max_by_key(|s| s.frame) {
                    self.retired.push(newest_unread);
                    self.retired.sort_by_key(|s| s.frame);
                }
            }
        }
        if self.retired.len() > MAX_RETIRED {
            let excess = self.retired.len() - MAX_RETIRED;
            self.retired.drain(..excess);
        }
        self.generation += 1;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
        };
        let mut new_slots = Vec::with_capacity(SLOTS);
        for i in 0..SLOTS {
            let mut texture = None;
            unsafe { self.gpu.device.CreateTexture2D(&desc, None, Some(&mut texture)) }.ok()?;
            let texture: ID3D11Texture2D = texture?;
            let name = format!("{}-{}-{i}", self.tag, self.generation);
            let handle = unsafe {
                texture.cast::<IDXGIResource1>().ok()?.CreateSharedHandle(
                    None,
                    DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0,
                    &HSTRING::from(name.as_str()),
                )
            }
            .ok()?;
            new_slots.push(Slot { texture, _handle: Owned(handle), name, frame: 0 });
        }
        self.ring = RingSlots::Active { size: (width, height), slots: new_slots };
        Some(())
    }

    fn release(&mut self) -> Option<&Release> {
        if self.release.is_none() {
            let mut fence: Option<ID3D11Fence> = None;
            unsafe { self.gpu.device.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence) }.ok()?;
            let fence = fence?;
            let name = format!("{}-read", self.tag);
            let handle = unsafe { fence.CreateSharedHandle(None, GENERIC_ALL.0, &HSTRING::from(name.as_str())) }.ok()?;
            self.release = Some(Release { fence, _handle: Owned(handle), name });
        }
        self.release.as_ref()
    }
}
