//! Windows GPU frames: each CEF shared texture is copied into one of a tab's few named D3D11
//! shared textures, which the app opens on its own D3D12 device by name.
//!
//! CEF's texture is only valid during `OnAcceleratedPaint`, so the copy finishes before the
//! callback returns, and so before the app hears of the frame. The app signals the tab's named
//! shared fence to a frame's id once it has read that frame; a texture is written again only
//! after the fence passes the id of the frame it holds. The app shows only the newest frame, so
//! a fence at `n` frees every texture holding a frame up to `n`. With every texture still unread
//! the frame is dropped, and the engine repaints the tab once one frees up.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE, HMODULE, LUID, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use cef::AcceleratedPaintInfo;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FENCE_FLAG_NONE, D3D11_FENCE_FLAG_SHARED,
    D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_RESOURCE_MISC_SHARED,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11Device1, ID3D11Device5,
    ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence, ID3D11Query, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter, IDXGIFactory4,
    IDXGIResource1,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::core::{HSTRING, Interface};

use crate::frame_crop::{PaintFrame, RepaintEffect, RepaintEvent, RepaintNeed, classify, step_repaint, trace_enabled};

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
    /// A device on the adapter with `luid` (`HighPart`, `LowPart`), else the default adapter.
    pub fn new(luid: Option<(i32, u32)>) -> Option<Arc<Self>> {
        let adapter: Option<IDXGIAdapter> = luid.and_then(|(high, low)| unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().ok()?;
            factory.EnumAdapterByLuid(LUID { LowPart: low, HighPart: high }).ok()
        });
        let driver = if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE };
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                adapter.as_ref(),
                driver,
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
    /// Explicit repaint recovery state (`Idle`, `WaitingForSlot`, `WaitingForUnscaled`, `AllowFallback`).
    repaint: RepaintNeed,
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
            repaint: RepaintNeed::Idle,
        }
    }

    fn completed_read(&self) -> u64 {
        // SAFETY: `r.fence` is an owned live `ID3D11Fence` created on `self.gpu.device`.
        self.release
            .as_ref()
            .map_or(0, |r| unsafe { r.fence.GetCompletedValue() })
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
    /// frames (failing open after bounded retries). None when skipped, failed, or every texture
    /// is still unread.
    pub fn copy(&mut self, cef_handle: HANDLE, info: &AcceleratedPaintInfo, frame_id: u64) -> Option<Copied> {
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
        if let Some(rect) = crop {
            let src_box = D3D11_BOX {
                left: rect.x,
                top: rect.y,
                front: 0,
                right: rect.x + rect.width,
                bottom: rect.y + rect.height,
                back: 1,
            };
            // SAFETY: `classify()` verified `rect.x + rect.width <= desc.Width`,
            // `rect.y + rect.height <= desc.Height`, and `slot.texture` was sized to
            // `(rect.width, rect.height)`.
            unsafe {
                self.gpu.context.CopySubresourceRegion(&slot.texture, 0, 0, 0, 0, &source, 0, Some(&src_box));
            }
        } else {
            unsafe { self.gpu.context.CopyResource(&slot.texture, &source) };
        }
        if !self.gpu.finish() {
            return None;
        }
        slot.frame = frame_id;
        if !was_fallback {
            step_repaint(&mut self.repaint, RepaintEvent::Delivered);
        }
        Some(Copied {
            width: out_w,
            height: out_h,
            texture: slot.name.clone(),
            release_fence: self.release.as_ref()?.name.clone(),
        })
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

    /// A new app connected: the old one reads nothing more, so every texture is free.
    pub fn forget_reads(&mut self) {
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
        self.ring = RingSlots::Empty;
        self.retired.clear();
        step_repaint(&mut self.repaint, RepaintEvent::Cleared);
    }

    fn resize(&mut self, width: u32, height: u32, wake_frame_id: u64) -> Option<()> {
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
