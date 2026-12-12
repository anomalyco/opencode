//! Windows GPU frames: each CEF shared texture is copied into one of a tab's few named D3D11
//! shared textures, which the app opens on its own D3D12 device by name.
//!
//! CEF's texture is only valid during `OnAcceleratedPaint`, so the copy finishes before the
//! callback returns, and so before the app hears of the frame. The app signals the tab's named
//! shared fence to a frame's id once it has read that frame; a texture is written again only
//! after the fence passes the id of the frame it holds. The app shows only the newest frame, so
//! a fence at `n` frees every texture holding a frame up to `n`. With every texture still unread
//! the frame is dropped, and the engine repaints the tab once one frees up.

mod popup;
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
use windows::Win32::Graphics::Dxgi::IDXGIResource1;
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::core::{HSTRING, Interface};

use crate::frame_crop::{PaintFrame, RepaintEffect, RepaintEvent, RepaintNeed, classify, step_repaint, trace_enabled};
use crate::popup_paint::d3d::{PopupOverlay, copy_region, ensure_backing, stamp_popup};

/// Shared texture ring depth per tab: 4 absorbs high-refresh (165-240 Hz) swap-chain + IPC jitter
/// while trimming per-tab WDDM commit and staying well inside Rune's 16-entry opened-texture cache.
const SLOTS: usize = 4;
/// OOM safety ceiling on unread previous-generation resize slots kept open while waiting on the
/// host's release fence (normal resizes sweep to 0 within `RETIRED_SWEEP_INTERVAL`).
const MAX_RETIRED_SAFETY_CAP: usize = 8;
/// Poll cadence and bounded fast-sweep window for dropping retired resize textures promptly.
const RETIRED_SWEEP_INTERVAL: Duration = Duration::from_millis(16);
const RETIRED_SWEEP_WINDOW: Duration = Duration::from_millis(250);
/// Consecutive or sustained D3D11 open/handle/copy failure bounds triggering software OSR recovery.
const MAX_COPY_FAILURES: u32 = 3;
const COPY_FAIL_TIMEOUT: Duration = Duration::from_millis(1500);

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

/// Previous-generation unread slots awaiting host release-fence completion.
#[derive(Default)]
enum RetiredSlots {
    #[default]
    Empty,
    Pending { slots: Vec<Slot>, fast_until: Instant },
}

/// Per-tab GPU frame delivery and copy-health status reported to `software_mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabDelivery {
    AwaitingPaint,
    PendingHostAccept,
    Accepted,
    CopyFailed,
}

/// Explicit host frame-delivery and D3D11 copy-health state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostDelivery {
    AwaitingFirstCopy { read_baseline: u64 },
    CopyFailing { read_baseline: u64, count: u32, first_at: Instant },
    Emitted { read_baseline: u64 },
    Accepted,
}

/// One tab's shared textures and release fence.
pub struct TabFrames {
    gpu: Arc<Gpu>,
    tab_id: u64,
    tag: String,
    generation: u64,
    ring: RingSlots,
    retired: RetiredSlots,
    release: Option<Release>,
    delivery: HostDelivery,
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
            tag: format!("Local\\opencode-browser-{}-{tab_id}", std::process::id()),
            generation: 0,
            ring: RingSlots::Empty,
            retired: RetiredSlots::Empty,
            release: None,
            delivery: HostDelivery::AwaitingFirstCopy { read_baseline: 0 },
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

    fn note_copy_failure(&mut self) {
        let now = Instant::now();
        self.delivery = match self.delivery {
            HostDelivery::CopyFailing { read_baseline, count, first_at } => {
                HostDelivery::CopyFailing { read_baseline, count: count.saturating_add(1), first_at }
            }
            HostDelivery::AwaitingFirstCopy { read_baseline }
            | HostDelivery::Emitted { read_baseline } => {
                HostDelivery::CopyFailing { read_baseline, count: 1, first_at: now }
            }
            HostDelivery::Accepted => HostDelivery::CopyFailing {
                read_baseline: self.current_read_baseline(),
                count: 1,
                first_at: now,
            },
        };
    }

    /// Sweeps completed retired slots and evaluates host acceptance vs. D3D11 copy failures.
    pub fn poll_delivery(&mut self, now: Instant) -> TabDelivery {
        let read = self.prune_retired_at();
        if read == u64::MAX {
            return TabDelivery::CopyFailed;
        }
        match self.delivery {
            HostDelivery::Accepted => TabDelivery::Accepted,
            HostDelivery::Emitted { read_baseline }
            | HostDelivery::AwaitingFirstCopy { read_baseline }
            | HostDelivery::CopyFailing { read_baseline, .. }
                if read > read_baseline =>
            {
                self.delivery = HostDelivery::Accepted;
                TabDelivery::Accepted
            }
            HostDelivery::CopyFailing { count, first_at, .. }
                if count >= MAX_COPY_FAILURES || now.saturating_duration_since(first_at) >= COPY_FAIL_TIMEOUT =>
            {
                TabDelivery::CopyFailed
            }
            HostDelivery::Emitted { .. } | HostDelivery::CopyFailing { .. } => TabDelivery::PendingHostAccept,
            HostDelivery::AwaitingFirstCopy { .. } => TabDelivery::AwaitingPaint,
        }
    }

    /// Releases any previous-generation slots whose frames the host has finished reading.
    pub fn prune_retired(&mut self) {
        let _ = self.prune_retired_at();
    }

    fn prune_retired_at(&mut self) -> u64 {
        let read = self.completed_read();
        if let RetiredSlots::Pending { slots, .. } = &mut self.retired {
            slots.retain(|s| s.frame > read);
            if slots.is_empty() {
                self.retired = RetiredSlots::Empty;
            }
        }
        read
    }

    /// Copies CEF's shared texture `cef_handle` (valid during this paint only) into a free
    /// texture as frame `frame_id`. Crops unscaled `content_rect` sub-rectangles to strip
    /// `FrameSinkVideoCapturer` resize pillarboxes/letterboxes and skips scaled intermediate
    /// frames (failing open after bounded retries). When an OSR popup widget is visible, retains
    /// the clean view in a private texture and stamps the cached popup on top.
    pub fn copy(&mut self, cef_handle: HANDLE, info: &AcceleratedPaintInfo, frame_id: u64, scale: f32) -> Option<Copied> {
        let coded_real = info.extra.coded_size.width > 4 && info.extra.coded_size.height > 4;
        if cef_handle.is_invalid() || cef_handle.0.is_null() {
            if coded_real {
                self.note_copy_failure();
            }
            return None;
        }
        let Some(source) = self
            .gpu
            .device
            .cast::<ID3D11Device1>()
            .ok()
            .and_then(|d| unsafe { d.OpenSharedResource1::<ID3D11Texture2D>(cef_handle) }.ok())
        else {
            self.note_copy_failure();
            return None;
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut desc) };
        if desc.Width == 0 || desc.Height == 0 {
            return None;
        }
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            if desc.Width > 4 && desc.Height > 4 {
                self.note_copy_failure();
            }
            return None;
        }
        let kind = classify(info, desc.Width, desc.Height);
        if trace_enabled() && kind != PaintFrame::Full {
            let (cr, sr) = (&info.extra.content_rect, &info.extra.source_size);
            eprintln!(
                "browser-frame tab={} id={frame_id} kind={kind:?} tex={}x{} content=({},{},{}x{}) has_src={} src={}x{}",
                self.tab_id, desc.Width, desc.Height, cr.x, cr.y, cr.width, cr.height,
                info.extra.has_source_size, sr.width, sr.height,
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
        let is_real_frame = out_w > 4 && out_h > 4;
        // Ensure the shared release fence exists before `resize()` inspects completed reads.
        if self.release().is_none() {
            if is_real_frame {
                self.note_copy_failure();
            }
            return None;
        }
        let needs_resize = !matches!(&self.ring, RingSlots::Active { size, .. } if *size == (out_w, out_h));
        if needs_resize && self.resize(out_w, out_h, frame_id).is_none() {
            if is_real_frame {
                self.note_copy_failure();
            }
            return None;
        }
        let read = self.prune_retired_at();
        let RingSlots::Active { slots, .. } = &mut self.ring else {
            return None;
        };
        let Some(slot) = slots.iter_mut().filter(|s| s.frame <= read).min_by_key(|s| s.frame) else {
            step_repaint(&mut self.repaint, RepaintEvent::RingFull);
            return None;
        };
        let (mut wrote_view_backing, mut stamped) = (false, false);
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
            if is_real_frame {
                self.note_copy_failure();
            }
            return None;
        }
        slot.frame = frame_id;
        let slot_name = slot.name.clone();
        self.popup.slot_dirty = stamped;
        if is_real_frame
            && let HostDelivery::AwaitingFirstCopy { read_baseline }
            | HostDelivery::CopyFailing { read_baseline, .. } = self.delivery
        {
            self.delivery = HostDelivery::Emitted { read_baseline };
        }
        if !was_fallback {
            step_repaint(&mut self.repaint, RepaintEvent::Delivered);
        }
        let release_fence = self.release.as_ref()?.name.clone();
        Some(Copied { width: out_w, height: out_h, texture: slot_name, release_fence })
    }



    /// Re-arms transient resize filtering if a prior mismatch failed open.
    pub fn on_resize(&mut self) {
        step_repaint(&mut self.repaint, RepaintEvent::Resized);
    }

    /// Earliest instant at which the engine loop should wake to poll repaint, retired fences, or copy failures.
    pub fn wake_at(&self, now: Instant, slot_retry: Duration) -> Option<Instant> {
        let repaint_wake = self.repaint.wake_at(now, slot_retry);
        let retired_wake = match &self.retired {
            RetiredSlots::Pending { fast_until, .. } if now < *fast_until => {
                Some((now + RETIRED_SWEEP_INTERVAL).min(*fast_until))
            }
            RetiredSlots::Empty | RetiredSlots::Pending { .. } => None,
        };
        let fail_wake = match self.delivery {
            HostDelivery::CopyFailing { first_at, .. } => Some(first_at + COPY_FAIL_TIMEOUT),
            _ => None,
        };
        [repaint_wake, retired_wake, fail_wake].into_iter().flatten().min()
    }

    /// Prunes retired slots and steps the repaint state machine; returns `true` when the caller
    /// should invalidate the tab.
    pub fn poll_repaint(&mut self, now: Instant) -> bool {
        let read = self.prune_retired_at();
        let has_free_slot = match &self.ring {
            RingSlots::Empty | RingSlots::Retained { .. } => true,
            RingSlots::Active { slots, .. } => self.release.is_none() || slots.iter().any(|s| s.frame <= read),
        };
        step_repaint(&mut self.repaint, RepaintEvent::Poll { now, has_free_slot })
            == RepaintEffect::Invalidate
    }

    fn current_read_baseline(&self) -> u64 {
        match (self.completed_read(), self.delivery) {
            (read, _) if read != u64::MAX => read,
            (_, HostDelivery::AwaitingFirstCopy { read_baseline }
            | HostDelivery::CopyFailing { read_baseline, .. }
            | HostDelivery::Emitted { read_baseline }) => read_baseline,
            (_, HostDelivery::Accepted) => 0,
        }
    }

    /// A new app connected: the old one reads nothing more, so every texture is free and host
    /// acceptance re-arms from the current release-fence value.
    pub fn forget_reads(&mut self) {
        self.delivery = HostDelivery::AwaitingFirstCopy { read_baseline: self.current_read_baseline() };
        self.popup.clear_textures();
        self.retired = RetiredSlots::Empty;
        match &mut self.ring {
            RingSlots::Active { slots, .. } => {
                for slot in slots {
                    slot.frame = 0;
                }
            }
            RingSlots::Empty | RingSlots::Retained { .. } => self.ring = RingSlots::Empty,
        }
        step_repaint(&mut self.repaint, RepaintEvent::Cleared);
    }

    /// Drops 3 of 4 streaming ring textures while a tab hides, retaining only the single newest
    /// painted slot (across active and retired generations) so switching back renders immediately
    /// on Frame 0 with zero blank flash.
    pub fn retain_latest_slot(&mut self) {
        self.popup.clear_textures();
        step_repaint(&mut self.repaint, RepaintEvent::Cleared);
        let retired = match std::mem::take(&mut self.retired) {
            RetiredSlots::Empty => Vec::new(),
            RetiredSlots::Pending { slots, .. } => slots,
        };
        let active: Vec<Slot> = match std::mem::replace(&mut self.ring, RingSlots::Empty) {
            RingSlots::Empty => Vec::new(),
            RingSlots::Retained { slot } => vec![slot],
            RingSlots::Active { slots, .. } => slots,
        };
        self.ring = match active.into_iter().chain(retired).filter(|s| s.frame > 0).max_by_key(|s| s.frame) {
            Some(slot) => RingSlots::Retained { slot },
            None => {
                if let HostDelivery::Emitted { read_baseline } | HostDelivery::CopyFailing { read_baseline, .. } = self.delivery {
                    self.delivery = HostDelivery::AwaitingFirstCopy { read_baseline };
                }
                RingSlots::Empty
            }
        };
    }

    /// Drops every shared D3D11 texture (freeze, LRU eviction, or disconnect) to release all
    /// GPU/shared memory. The next `copy()` allocates a fresh generation so handles never collide.
    pub fn release_slots(&mut self) {
        if !matches!(self.delivery, HostDelivery::Accepted) {
            self.delivery = HostDelivery::AwaitingFirstCopy { read_baseline: self.current_read_baseline() };
        }
        self.popup.clear_textures();
        self.ring = RingSlots::Empty;
        self.retired = RetiredSlots::Empty;
        step_repaint(&mut self.repaint, RepaintEvent::Cleared);
    }

    fn resize(&mut self, width: u32, height: u32, wake_frame_id: u64) -> Option<()> {
        self.popup.view = None;
        self.popup.slot_dirty = false;
        let read = self.prune_retired_at();
        let carry = match std::mem::replace(&mut self.ring, RingSlots::Empty) {
            RingSlots::Empty => None,
            RingSlots::Retained { mut slot } => {
                // Keep retained snapshot handle alive until host signals `wake_frame_id`.
                slot.frame = wake_frame_id;
                Some(slot)
            }
            RingSlots::Active { slots, .. } => {
                slots.into_iter().filter(|s| s.frame > read).max_by_key(|s| s.frame)
            }
        };
        if let Some(slot) = carry {
            let now = Instant::now();
            let mut slots = match std::mem::take(&mut self.retired) {
                RetiredSlots::Empty => Vec::with_capacity(2),
                RetiredSlots::Pending { mut slots, .. } => {
                    slots.retain(|s| s.frame > read);
                    slots
                }
            };
            slots.push(slot);
            slots.sort_by_key(|s| s.frame);
            // Keep all unread in-flight resize handles alive until the host release fence signals
            // past their frame id; enforce only `MAX_RETIRED_SAFETY_CAP` against unbounded stalls.
            if slots.len() > MAX_RETIRED_SAFETY_CAP {
                slots.drain(..slots.len() - MAX_RETIRED_SAFETY_CAP);
            }
            self.retired = RetiredSlots::Pending { slots, fast_until: now + RETIRED_SWEEP_WINDOW };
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
                texture
                    .cast::<IDXGIResource1>()
                    .ok()?
                    .CreateSharedHandle(None, GENERIC_ALL.0, &HSTRING::from(name.as_str()))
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
