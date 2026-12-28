//! Isolated Windows DX12 / DXGI / Win32 interop helpers for `opencode-office-engine`.
//!
//! Every `unsafe` block in the Office GPU frame lane lives in this single Windows-only module.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use office_protocol::AdapterLuid;
use vello::wgpu;
use vello::wgpu::hal::api::Dx12;
use windows::Win32::Foundation::{
    CloseHandle, GENERIC_ALL, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_FENCE_FLAG_NONE, D3D12_FENCE_FLAG_SHARED, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
    D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_UNKNOWN, ID3D12Fence, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, RegisterWaitForSingleObject, ResetEvent, UnregisterWaitEx,
    WT_EXECUTEINWAITTHREAD, WT_EXECUTEONLYONCE, WaitForSingleObject,
};
use windows::core::{HSTRING, PCWSTR};

use super::SlotCredits;

/// Maximum wait for the producer's own BGRA8 swizzle copy to finish on its D3D12 queue.
const READY_FENCE_TIMEOUT: Duration = Duration::from_secs(2);

/// RAII wrapper around an owned, validated Win32 kernel handle (`CreateSharedHandle` / `CreateEventW`).
pub(super) struct OwnedHandle(HANDLE);

impl OwnedHandle {
    pub(super) fn new(raw: HANDLE, label: &str) -> Result<Self, String> {
        if raw.is_invalid() {
            return Err(format!("{label} returned an invalid Win32 HANDLE"));
        }
        Ok(Self(raw))
    }

    pub(super) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.0` was verified non-invalid in `OwnedHandle::new` and is uniquely owned here.
        unsafe { CloseHandle(self.0) }.ok();
    }
}

struct FenceWakeState {
    credits: Arc<SlotCredits>,
    fired: AtomicBool,
}

// SAFETY: `ctx` is a non-null pointer returned by `Arc::as_ptr(&FenceWait::state)`. `FenceWait`
// keeps that `Arc` alive until `UnregisterWaitEx(handle, Some(INVALID_HANDLE_VALUE))` returns
// `Ok(())` (synchronously waiting for any in-flight callback to finish), or intentionally leaks
// that `Arc` for the lifetime of the process if `UnregisterWaitEx` returns `Err(_)`.
// `FenceWakeState` is `Sync` and is accessed only through shared references; `notify_fence_ready`
// takes `SlotCredits`'s leaf mutex briefly and never calls `UnregisterWaitEx`.
#[allow(unsafe_code)]
unsafe extern "system" fn on_release_fence_signaled(ctx: *mut c_void, _timed_out: bool) {
    // SAFETY: validity, alignment, aliasing, and lifetime of `ctx` are guaranteed above.
    let state = unsafe { &*ctx.cast::<FenceWakeState>() };
    state.fired.store(true, Ordering::Release);
    state.credits.notify_fence_ready();
}

/// One-shot Win32 threadpool wait (`RegisterWaitForSingleObject`) that forwards a D3D12 release
/// fence completion event into [`SlotCredits::notify_fence_ready`].
///
/// The registered handle is always unregistered synchronously via
/// `UnregisterWaitEx(handle, Some(INVALID_HANDLE_VALUE))` before `state` or the waited `event`
/// handle can be dropped. If `UnregisterWaitEx` fails to confirm cancellation, `poisoned` becomes
/// `true` and `state` is intentionally leaked so no callback can ever dereference freed memory.
#[derive(Default)]
pub(super) struct FenceWait {
    handle: Option<HANDLE>,
    armed_seq: Option<u64>,
    last_event_seq: u64,
    poisoned: bool,
    state: Option<Arc<FenceWakeState>>,
}

impl FenceWait {
    /// Highest fence value passed to a successful `SetEventOnCompletion` call on this slot.
    pub(super) fn last_event_seq(&self) -> u64 {
        self.last_event_seq
    }

    /// Returns `true` when a prior `UnregisterWaitEx` returned `Err(_)` and cancellation was not
    /// confirmed. Callers must never rearm, close, or drop the associated event handle or fence.
    pub(super) fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    fn is_armed_for(&self, seq: u64) -> bool {
        !self.poisoned
            && self.handle.is_some()
            && self.armed_seq == Some(seq)
            && self.state.as_ref().is_some_and(|s| !s.fired.load(Ordering::Acquire))
    }

    /// Synchronously unregisters any active wait so no callback can run after return.
    ///
    /// Callers must not hold `SlotCredits`'s internal mutex, must not invoke this from inside the
    /// threadpool wait callback, and must check [`Self::is_poisoned`] before rearming or closing
    /// the waited event handle.
    #[allow(unsafe_code)]
    pub(super) fn disarm(&mut self) {
        self.armed_seq = None;
        let Some(handle) = self.handle.take() else {
            return;
        };
        // SAFETY: `handle` came from a successful `RegisterWaitForSingleObject` call and has not
        // been unregistered yet. `INVALID_HANDLE_VALUE` blocks until any in-flight callback
        // returns; `office-raster` is never the callback thread and holds no `SlotCredits` lock.
        if unsafe { UnregisterWaitEx(handle, Some(INVALID_HANDLE_VALUE)) }.is_err() {
            self.poisoned = true;
            if let Some(state) = self.state.take() {
                // SAFETY: only reached on catastrophic Win32 cancellation failure where
                // `UnregisterWaitEx` could not confirm quiescence; intentionally leaks the `Arc`
                // (~32 B) for the rest of the process lifetime instead of risking a use-after-free
                // of the callback's raw context pointer.
                std::mem::forget(state);
            }
        }
    }

    /// Arms `event` for `fence >= seq` and registers a one-shot threadpool wait on `event`.
    ///
    /// Returns `true` when the wait is armed for `seq`, or `false` if this wait is poisoned or any
    /// Win32 / D3D12 call fails so the caller can fall back to the bounded 2 ms poll slice.
    #[allow(unsafe_code)]
    pub(super) fn arm(
        &mut self,
        fence: &ID3D12Fence,
        event: &OwnedHandle,
        seq: u64,
        credits: &Arc<SlotCredits>,
    ) -> bool {
        if self.poisoned {
            return false;
        }
        if self.is_armed_for(seq) {
            return true;
        }
        self.disarm();
        if self.poisoned {
            return false;
        }
        let state = self.state.get_or_insert_with(|| {
            Arc::new(FenceWakeState { credits: Arc::clone(credits), fired: AtomicBool::new(false) })
        });
        state.fired.store(false, Ordering::Release);
        let ctx = Arc::as_ptr(state).cast::<c_void>();
        // SAFETY: `event` is a valid manual-reset event owned by the slot and has no registered
        // threadpool wait after `self.disarm()` succeeded without poisoning.
        if unsafe { ResetEvent(event.raw()) }.is_err() {
            return false;
        }
        // SAFETY: `fence` is a live `ID3D12Fence` and `event` stays open until `fence` reaches
        // `seq` (retained in `RETIRED_RELEASE_FENCES` on drop if incomplete, or intentionally
        // leaked if `UnregisterWaitEx` fails). D3D12 signals `event` immediately if already `>= seq`.
        if unsafe { fence.SetEventOnCompletion(seq, event.raw()) }.is_err() {
            return false;
        }
        self.last_event_seq = self.last_event_seq.max(seq);
        let mut handle = INVALID_HANDLE_VALUE;
        // SAFETY: `event.raw()` remains open and `ctx` remains valid (stable `Arc` allocation held
        // in `self.state`) until after `self.disarm()` synchronously unregisters `handle` (or both
        // are intentionally leaked on cancellation failure). `WT_EXECUTEONLYONCE` fires the
        // callback at most once (so a manual-reset event does not retrigger), and
        // `WT_EXECUTEINWAITTHREAD` runs the brief lock-and-notify directly on the wait thread
        // without queuing a worker thread.
        let registered = unsafe {
            RegisterWaitForSingleObject(
                &raw mut handle,
                event.raw(),
                Some(on_release_fence_signaled),
                Some(ctx),
                INFINITE,
                WT_EXECUTEONLYONCE | WT_EXECUTEINWAITTHREAD,
            )
        };
        if registered.is_err() || handle.is_invalid() {
            return false;
        }
        self.handle = Some(handle);
        self.armed_seq = Some(seq);
        true
    }
}

impl Drop for FenceWait {
    fn drop(&mut self) {
        self.disarm();
    }
}

/// Keeps an incomplete host-signaled release `ID3D12Fence` and its Win32 event `HANDLE` alive
/// until the independent host GPU queue signals `target_seq` (or `u64::MAX` on device removal).
struct PendingRelease {
    // Declared before `_event` so the COM fence releases before `CloseHandle(event)`.
    fence: ID3D12Fence,
    _event: OwnedHandle,
    target_seq: u64,
}

// SAFETY: `ID3D12Fence` is a free-threaded COM object (`GetCompletedValue` and `IUnknown::Release`
// are thread-safe per the D3D12 spec), and `OwnedHandle` wraps a process-wide Win32 event `HANDLE`
// that is safe to close via `CloseHandle` from any thread once `FenceWait` has been cleanly
// unregistered and the fence has reached `target_seq` (or `u64::MAX` on device removal).
// `Mutex<Vec<PendingRelease>>` only requires `PendingRelease: Send` to be `Send + Sync`.
#[allow(unsafe_code)]
unsafe impl Send for PendingRelease {}

static RETIRED_RELEASE_FENCES: OnceLock<Mutex<Vec<PendingRelease>>> = OnceLock::new();

fn take_completed_releases(entries: &mut Vec<PendingRelease>) -> Vec<PendingRelease> {
    let mut completed = Vec::new();
    let mut idx = 0;
    while idx < entries.len() {
        // `u64::MAX` (device removal) is `>=` every `target_seq`, so lost devices drain too.
        if fence_completed_value(&entries[idx].fence) >= entries[idx].target_seq {
            completed.push(entries.swap_remove(idx));
        } else {
            idx += 1;
        }
    }
    completed
}

/// Drops any retired cross-queue release `(fence, event)` pairs whose host-signaled fence has
/// reached its target sequence (or `u64::MAX` on device removal).
pub(super) fn drain_retired_release_fences() {
    let Some(lock) = RETIRED_RELEASE_FENCES.get() else {
        return;
    };
    let completed = {
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        take_completed_releases(&mut guard)
    };
    drop(completed);
}

/// Retains a host-signaled release `(fence, event)` pair until `GetCompletedValue() >= target_seq`
/// (or `u64::MAX` on device removal), draining already-completed entries outside the mutex.
///
/// The host signals each release fence on an independent D3D12 queue, so submitting an empty batch
/// on the engine's producer queue cannot order `CloseHandle(event)` after the host's `Signal`.
/// Callers must confirm [`FenceWait::is_poisoned`] is `false` after disarming before calling this.
pub(super) fn retire_release_fence(fence: ID3D12Fence, event: OwnedHandle, target_seq: u64) {
    if fence_completed_value(&fence) >= target_seq {
        drop(fence);
        drop(event);
        return;
    }
    let lock = RETIRED_RELEASE_FENCES.get_or_init(|| Mutex::new(Vec::new()));
    let completed = {
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let completed = take_completed_releases(&mut guard);
        guard.push(PendingRelease { fence, _event: event, target_seq });
        completed
    };
    drop(completed);
}

/// Keeps a signaled producer-ready `ID3D12Fence` and its Win32 event `HANDLE` alive inside a
/// `wgpu::Queue::on_submitted_work_done` callback after a timeout so neither is closed while the
/// GPU queue may still execute `Signal` / `SetEventOnCompletion`.
struct RetainedReady {
    _fence: ID3D12Fence,
    _event: OwnedHandle,
}

// SAFETY: D3D12 `ID3D12Fence` is a free-threaded COM object (`IUnknown::Release` is thread-safe
// per the D3D12 spec), and a Win32 event `HANDLE` is process-wide and safe to close via
// `CloseHandle` from wgpu's completion thread once retired behind a trailing GPU submission.
#[allow(unsafe_code)]
unsafe impl Send for RetainedReady {}

/// Defers dropping `(fence, event)` behind an empty `wgpu` submission placed strictly after the
/// raw `ID3D12CommandQueue::Signal` call (matching `rune-media`'s `retire_fences_on` pattern).
pub(super) fn retire_ready_fence(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    fence: ID3D12Fence,
    event: OwnedHandle,
) {
    let retained = RetainedReady { _fence: fence, _event: event };
    let encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("office-retire-ready-fence"),
    });
    queue.submit([encoder.finish()]);
    queue.on_submitted_work_done(move || drop(retained));
}

/// Failure details from [`signal_and_wait_ready`].
pub(super) struct ReadyWaitError {
    pub reason: String,
    /// True once `ID3D12CommandQueue::Signal` succeeded on the GPU queue, meaning the fence and
    /// event must be retired asynchronously rather than dropped immediately on a live device.
    pub signaled: bool,
}

/// Allocated shared `DXGI_FORMAT_B8G8R8A8_UNORM` texture wrapped for `wgpu` rendering.
pub(super) struct SharedAllocation {
    pub width: u32,
    pub height: u32,
    pub byte_size: u64,
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    _resource: ID3D12Resource,
    _handle: OwnedHandle,
}

/// Finds the exact DX12 adapter whose `DXGI_ADAPTER_DESC1.AdapterLuid` equals `target`.
/// Never matches by vendor name and never falls back silently to another adapter.
#[allow(unsafe_code)]
pub fn find_dx12_adapter_by_luid(instance: &wgpu::Instance, target: AdapterLuid) -> Option<wgpu::Adapter> {
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::DX12));
    for adapter in adapters {
        let matched = {
            // SAFETY: borrows the raw DX12 adapter briefly to read its immutable LUID.
            let Some(hal) = (unsafe { adapter.as_hal::<Dx12>() }) else {
                continue;
            };
            // SAFETY: `IDXGIAdapter3::GetDesc1` is a read-only metadata query on a live adapter.
            let Ok(desc) = (unsafe { hal.as_raw().GetDesc1() }) else {
                continue;
            };
            desc.AdapterLuid.HighPart == target.high && desc.AdapterLuid.LowPart == target.low
        };
        if matched {
            return Some(adapter);
        }
    }
    None
}

/// Reads the DXGI adapter LUID of a live DX12 `wgpu::Device`.
#[allow(unsafe_code)]
pub fn device_adapter_luid(device: &wgpu::Device) -> Option<AdapterLuid> {
    // SAFETY: borrows the raw DX12 device briefly to read its immutable LUID.
    let hal = unsafe { device.as_hal::<Dx12>() }?;
    // SAFETY: `ID3D12Device::GetAdapterLuid` is a plain query on a live device.
    let luid = unsafe { hal.raw_device().GetAdapterLuid() };
    Some(AdapterLuid { high: luid.HighPart, low: luid.LowPart })
}

#[allow(unsafe_code)]
pub(super) fn check_device_alive(device: &wgpu::Device) -> Result<(), String> {
    // SAFETY: borrows the raw DX12 device to inspect device removal state.
    let hal = unsafe { device.as_hal::<Dx12>() }
        .ok_or_else(|| "wgpu device is no longer backed by D3D12".to_owned())?;
    // SAFETY: `GetDeviceRemovedReason` is a read-only status query on a live device.
    unsafe { hal.raw_device().GetDeviceRemovedReason() }
        .map_err(|e| format!("D3D12 device removed: {e}"))
}

#[allow(unsafe_code)]
pub(super) fn create_ready_fence(device: &wgpu::Device) -> Result<(ID3D12Fence, OwnedHandle), String> {
    let fence: ID3D12Fence = {
        // SAFETY: borrows the raw DX12 device briefly to create a private fence.
        let hal = unsafe { device.as_hal::<Dx12>() }
            .ok_or_else(|| "GPU lane requires wgpu's DX12 backend".to_owned())?;
        // SAFETY: `CreateFence` on a live device with initial value 0.
        unsafe { hal.raw_device().CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(|e| format!("CreateFence(ready) failed: {e}"))?
    };
    // SAFETY: creates a private auto-reset Win32 event validated and closed by `OwnedHandle`.
    let raw_event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
        .map_err(|e| format!("CreateEventW(ready) failed: {e}"))?;
    let event = OwnedHandle::new(raw_event, "CreateEventW(ready)")?;
    Ok((fence, event))
}

/// Creates an initially unsignaled private manual-reset Win32 event for slot release-fence waits.
#[allow(unsafe_code)]
pub(super) fn create_release_event() -> Option<OwnedHandle> {
    // SAFETY: creates a private manual-reset Win32 event validated and closed by `OwnedHandle`.
    let raw_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?;
    OwnedHandle::new(raw_event, "CreateEventW(release)").ok()
}

#[allow(unsafe_code)]
pub(super) fn create_shared_fence(
    device: &wgpu::Device,
    name: &str,
    slot_id: u32,
) -> Result<(ID3D12Fence, OwnedHandle), String> {
    // SAFETY: borrows the raw DX12 device briefly to create a shared release fence.
    let hal = unsafe { device.as_hal::<Dx12>() }
        .ok_or_else(|| "wgpu device is not backed by D3D12".to_owned())?;
    let raw = hal.raw_device();
    // SAFETY: creates a shared fence starting at 0 on the live device.
    let fence: ID3D12Fence = unsafe { raw.CreateFence(0, D3D12_FENCE_FLAG_SHARED) }
        .map_err(|e| format!("CreateFence(shared slot {slot_id}) failed: {e}"))?;
    // SAFETY: D3D12 mandates `GENERIC_ALL` for `CreateSharedHandle`; the `Local\` name is scoped
    // to the current interactive logon session with the host-issued 128-bit nonce.
    let raw_handle = unsafe { raw.CreateSharedHandle(&fence, None, GENERIC_ALL.0, &HSTRING::from(name)) }
        .map_err(|e| format!("CreateSharedHandle(fence slot {slot_id}) failed: {e}"))?;
    let handle = OwnedHandle::new(raw_handle, "CreateSharedHandle(fence)")?;
    Ok((fence, handle))
}

#[allow(unsafe_code)]
pub(super) fn fence_completed_value(fence: &ID3D12Fence) -> u64 {
    // SAFETY: plain read of a live `ID3D12Fence` (`u64::MAX` signals device removal / TDR).
    unsafe { fence.GetCompletedValue() }
}

#[allow(unsafe_code)]
pub(super) fn create_shared_texture(
    device: &wgpu::Device,
    texture_name: &str,
    width: u32,
    height: u32,
    byte_size: u64,
) -> Result<SharedAllocation, String> {
    let (resource, handle) = {
        // SAFETY: borrows the raw DX12 device briefly to allocate a shared BGRA8 texture.
        let hal = unsafe { device.as_hal::<Dx12>() }
            .ok_or_else(|| "wgpu device is not backed by D3D12".to_owned())?;
        let raw = hal.raw_device();
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let d3d_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
        };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptors and output pointer on a live D3D12 device.
        unsafe {
            raw.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_SHARED,
                &d3d_desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )
        }
        .map_err(|e| format!("CreateCommittedResource(shared {width}x{height}) failed: {e}"))?;
        let resource = resource.ok_or_else(|| "CreateCommittedResource returned no texture".to_owned())?;
        // SAFETY: creates a session-scoped named shared NT handle for the live resource.
        let raw_handle = unsafe { raw.CreateSharedHandle(&resource, None, GENERIC_ALL.0, &HSTRING::from(texture_name)) }
            .map_err(|e| format!("CreateSharedHandle(texture {width}x{height}) failed: {e}"))?;
        let handle = OwnedHandle::new(raw_handle, "CreateSharedHandle(texture)")?;
        (resource, handle)
    };

    let desc = wgpu::TextureDescriptor {
        label: Some("office-shared-bgra"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    };
    // SAFETY: `resource` is a 2D single-mip single-sample `DXGI_FORMAT_B8G8R8A8_UNORM` texture of
    // `desc.size` created on `device` in `D3D12_RESOURCE_STATE_COMMON`.
    let hal_tex = unsafe {
        wgpu::hal::dx12::Device::texture_from_raw(
            resource.clone(),
            desc.format,
            desc.dimension,
            desc.size,
            desc.mip_level_count,
            desc.sample_count,
        )
    };
    // SAFETY: `D3D12_RESOURCE_STATE_COMMON` maps to `wgpu::TextureUses::PRESENT`.
    let texture = unsafe { device.create_texture_from_hal::<Dx12>(hal_tex, &desc, wgpu::TextureUses::PRESENT) };
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    Ok(SharedAllocation { width, height, byte_size, texture, view, _resource: resource, _handle: handle })
}

#[allow(unsafe_code)]
pub(super) fn signal_and_wait_ready(
    queue: &wgpu::Queue,
    fence: &ID3D12Fence,
    event: &OwnedHandle,
    value: u64,
) -> Result<(), ReadyWaitError> {
    {
        // SAFETY: borrows the raw DX12 command queue briefly to append a fence Signal strictly
        // after the submitted BGRA8 swizzle command buffer.
        let hal = unsafe { queue.as_hal::<Dx12>() }.ok_or_else(|| ReadyWaitError {
            reason: "wgpu queue is not backed by D3D12".to_owned(),
            signaled: false,
        })?;
        // SAFETY: `fence` belongs to the same live D3D12 device as `queue`.
        unsafe { hal.as_raw().Signal(fence, value) }.map_err(|e| ReadyWaitError {
            reason: format!("ID3D12CommandQueue::Signal(ready) failed: {e}"),
            signaled: false,
        })?;
    }
    // SAFETY: `fence` and `event` are owned exclusively by `D3dLane` on `office-raster` and stay
    // retained behind a trailing `wgpu` submission if this function returns `signaled: true`.
    unsafe {
        let completed = fence.GetCompletedValue();
        if completed == u64::MAX {
            return Err(ReadyWaitError {
                reason: "D3D12 device removed on ready fence".to_owned(),
                signaled: false,
            });
        }
        if completed >= value {
            return Ok(());
        }
        ResetEvent(event.raw()).ok();
        fence.SetEventOnCompletion(value, event.raw()).map_err(|e| ReadyWaitError {
            reason: format!("SetEventOnCompletion(ready) failed: {e}"),
            signaled: true,
        })?;
        let deadline = Instant::now() + READY_FENCE_TIMEOUT;
        loop {
            let completed = fence.GetCompletedValue();
            if completed == u64::MAX {
                return Err(ReadyWaitError {
                    reason: "D3D12 device removed while waiting on ready fence".to_owned(),
                    signaled: false,
                });
            }
            if completed >= value {
                return Ok(());
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Err(ReadyWaitError {
                    reason: "timed out waiting on producer ready fence".to_owned(),
                    signaled: true,
                });
            };
            let wait_ms = rem.as_millis().clamp(1, 2000) as u32;
            if WaitForSingleObject(event.raw(), wait_ms) != WAIT_OBJECT_0 {
                return Err(ReadyWaitError {
                    reason: "WaitForSingleObject(ready) did not complete cleanly".to_owned(),
                    signaled: true,
                });
            }
        }
    }
}
