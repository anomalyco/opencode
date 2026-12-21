//! Safe pool orchestration and RGBA8 -> BGRA8 swizzle pass for the Windows shared GPU frame lane.
//! All raw DX12 / Win32 `unsafe` calls live in `super::dx12`.

use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use office_protocol::gpu::{fence_handle_name, texture_handle_name};
use office_protocol::{
    GpuLaneOffer, GpuSlotRelease, MAX_GPU_POOL_BYTES, MAX_GPU_POOL_SLOTS, Response,
};
use vello::wgpu;
use windows::Win32::Graphics::Direct3D12::ID3D12Fence;

use super::dx12::{
    self, FenceWait, OwnedHandle, SharedAllocation, check_device_alive, create_ready_fence,
    create_release_event, create_shared_fence, create_shared_texture, device_adapter_luid,
    fence_completed_value,
};
use super::pool::{GpuSlotPool, PoolSlot, SlotPick, SlotState};
use super::swizzle::BgraSwizzle;
use super::{ExportOutcome, SlotCredits};

/// Fallback poll interval used only if arming a D3D12/Win32 event wait fails for a slot.
const FENCE_POLL_SLICE: Duration = Duration::from_millis(2);
const RELEASE_FENCE_STALL_TIMEOUT: Duration = Duration::from_secs(5);

struct WinSlotFence {
    // Declared before `release_fence` and `event` so any active threadpool wait is always
    // unregistered before the COM fence releases and `CloseHandle(event)` runs.
    wait: FenceWait,
    release_fence: Option<ID3D12Fence>,
    event: Option<OwnedHandle>,
    _handle: OwnedHandle,
    failed_seq: Option<u64>,
    name: String,
}

impl WinSlotFence {
    fn completed_value(&self) -> u64 {
        self.release_fence.as_ref().map_or(u64::MAX, fence_completed_value)
    }

    fn disarm_wait(&mut self) {
        self.wait.disarm();
        self.failed_seq = None;
    }

    fn arm_wait(&mut self, seq: u64, credits: &Arc<SlotCredits>) -> bool {
        if self.wait.is_poisoned() || self.failed_seq == Some(seq) {
            return false;
        }
        let Some(fence) = self.release_fence.as_ref() else {
            return false;
        };
        if self.event.is_none() {
            self.event = create_release_event();
        }
        let Some(event) = self.event.as_ref() else {
            self.failed_seq = Some(seq);
            return false;
        };
        if self.wait.arm(fence, event, seq, credits) {
            return true;
        }
        self.failed_seq = Some(seq);
        false
    }

    /// Disarms the threadpool wait (outside `SlotCredits`'s mutex) and retires or leaks
    /// `(release_fence, event)` before drop. Idempotent so both `D3dLane::drop` and
    /// `WinSlotFence::drop` can invoke it safely.
    fn release_wait_resources(&mut self) {
        self.disarm_wait();
        if self.wait.is_poisoned() {
            // `UnregisterWaitEx` failed to confirm cancellation; intentionally leak both handles
            // instead of closing them while the threadpool wait or D3D12 may still reference them.
            if let Some(fence) = self.release_fence.take() {
                std::mem::forget(fence);
            }
            if let Some(event) = self.event.take() {
                std::mem::forget(event);
            }
            return;
        }
        let target = self.wait.last_event_seq();
        // `u64::MAX` signals device removal, so `completed_value() < target` skips lost devices.
        if target > 0
            && self.completed_value() < target
            && self.event.is_some()
            && let (Some(fence), Some(event)) = (self.release_fence.take(), self.event.take())
        {
            dx12::retire_release_fence(fence, event, target);
        }
    }
}

impl Drop for WinSlotFence {
    fn drop(&mut self) {
        self.release_wait_resources();
    }
}

/// Explicit lifecycle state machine for the producer's D3D12 ready fence.
enum ReadyFenceState {
    Armed { fence: ID3D12Fence, event: OwnedHandle, seq: u64 },
    InFlight { fence: ID3D12Fence, event: OwnedHandle, seq: u64 },
    Retired,
}

/// Active same-adapter Windows D3D12 shared-texture producer pool scoped to one `epoch`.
pub struct D3dLane {
    device: wgpu::Device,
    queue: wgpu::Queue,
    nonce: String,
    swizzle: BgraSwizzle,
    ready: ReadyFenceState,
    pool: GpuSlotPool<SharedAllocation, WinSlotFence>,
}

impl Drop for D3dLane {
    fn drop(&mut self) {
        if let ReadyFenceState::InFlight { fence, event, .. } =
            std::mem::replace(&mut self.ready, ReadyFenceState::Retired)
            && fence_completed_value(&fence) != u64::MAX
        {
            dx12::retire_ready_fence(&self.device, &self.queue, fence, event);
        }
        for slot in &mut self.pool.slots {
            slot.extra.release_wait_resources();
        }
        dx12::drain_retired_release_fences();
    }
}

impl D3dLane {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        offer: GpuLaneOffer,
        credits: Arc<SlotCredits>,
    ) -> Result<Self, String> {
        dx12::drain_retired_release_fences();
        let actual_luid = device_adapter_luid(device)
            .ok_or_else(|| "GPU lane requires wgpu's DX12 backend".to_owned())?;
        if actual_luid != offer.adapter_luid {
            return Err(format!(
                "adapter LUID mismatch (wanted {:?}, got {:?})",
                offer.adapter_luid, actual_luid
            ));
        }
        check_device_alive(device)?;
        let (fence, event) = create_ready_fence(device)?;
        let swizzle = BgraSwizzle::new(device);
        let pool = GpuSlotPool::new(
            offer.epoch,
            offer.max_slots.min(MAX_GPU_POOL_SLOTS),
            offer.max_pool_bytes.min(MAX_GPU_POOL_BYTES),
            credits,
        );
        Ok(Self {
            device: device.clone(),
            queue: queue.clone(),
            nonce: offer.session_nonce,
            swizzle,
            ready: ReadyFenceState::Armed { fence, event, seq: 0 },
            pool,
        })
    }

    pub fn epoch(&self) -> u64 {
        self.pool.epoch
    }

    pub fn has_allocated_slots(&self) -> bool {
        self.pool.has_allocated_slots()
    }

    pub fn trim_idle_slots(&mut self, out: &Sender<(Response, Vec<u8>)>) -> Result<(), (String, bool)> {
        self.pool.drain_releases(apply_release)?;
        poll_waiting_fences(&mut self.pool, out)?;
        self.pool.retire_free(out)
    }

    pub fn export(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        src_view: &wgpu::TextureView,
        width: u32,
        height: u32,
        out: &Sender<(Response, Vec<u8>)>,
    ) -> ExportOutcome {
        let need_bytes = match self.pool.preflight(width, height, || check_device_alive(device)) {
            Ok(bytes) => bytes,
            Err(outcome) => return outcome,
        };
        let nonce = &self.nonce;
        let slot_idx = match self.pool.acquire(
            apply_release,
            |pool| poll_waiting_fences(pool, out),
            arm_waiting_fences,
            |pool| prepare_slot(pool, device, nonce, width, height, need_bytes, out),
        ) {
            Ok(Some(idx)) => idx,
            Ok(None) => return ExportOutcome::FallbackOnce,
            Err((reason, device_lost)) => {
                return ExportOutcome::LaneLost { epoch: self.pool.epoch, reason, device_lost };
            }
        };

        let release_fence_value = {
            let slot = &self.pool.slots[slot_idx];
            let Some(alloc) = slot.alloc.as_ref() else { return ExportOutcome::FallbackOnce };
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("office-bgra-export"),
            });
            self.swizzle.encode(device, &mut encoder, src_view, &alloc.view);
            // Shared D3D12 textures must leave every submission in `COMMON` (`PRESENT`).
            encoder.transition_resources(
                std::iter::empty(),
                std::iter::once(wgpu::TextureTransition {
                    texture: &alloc.texture,
                    selector: None,
                    state: wgpu::TextureUses::PRESENT,
                }),
            );
            queue.submit(Some(encoder.finish()));
            slot.next_seq.saturating_add(1)
        };

        let (fence, event, prev_seq) = match std::mem::replace(&mut self.ready, ReadyFenceState::Retired) {
            ReadyFenceState::Armed { fence, event, seq }
            | ReadyFenceState::InFlight { fence, event, seq } => (fence, event, seq),
            ReadyFenceState::Retired => {
                return ExportOutcome::LaneLost {
                    epoch: self.pool.epoch,
                    reason: "producer ready fence unavailable".to_owned(),
                    device_lost: false,
                };
            }
        };
        let ready_value = prev_seq.saturating_add(1);
        if let Err(err) = dx12::signal_and_wait_ready(queue, &fence, &event, ready_value) {
            self.ready = if err.signaled {
                ReadyFenceState::InFlight { fence, event, seq: ready_value }
            } else {
                ReadyFenceState::Armed { fence, event, seq: ready_value }
            };
            let device_lost = check_device_alive(device).is_err();
            return ExportOutcome::LaneLost { epoch: self.pool.epoch, reason: err.reason, device_lost };
        }
        self.ready = ReadyFenceState::Armed { fence, event, seq: ready_value };

        self.pool.publish(slot_idx, width, height, ready_value, release_fence_value)
    }
}

fn apply_release(
    slot: &mut PoolSlot<SharedAllocation, WinSlotFence>,
    use_seq: &mut u64,
    release: GpuSlotRelease,
) -> Result<(), String> {
    let SlotState::Leased { seq } = slot.state else { return Ok(()) };
    match release {
        GpuSlotRelease::Discarded => {
            *use_seq = use_seq.saturating_add(1);
            slot.state = SlotState::Free { last_used: *use_seq };
            Ok(())
        }
        GpuSlotRelease::FenceSignaled { fence_value: rv } if rv == seq => {
            slot.state = SlotState::WaitingGpuFence { seq, since: Instant::now() };
            Ok(())
        }
        GpuSlotRelease::FenceSignaled { fence_value: rv } if rv < seq => Ok(()),
        GpuSlotRelease::FenceSignaled { fence_value: rv } => Err(format!(
            "host release fence {rv} exceeded published value {seq} on slot {}",
            slot.slot_id
        )),
        GpuSlotRelease::Completed { .. } => Err(format!(
            "unexpected macOS Completed release on Windows D3D12 slot {}",
            slot.slot_id
        )),
    }
}

fn poll_waiting_fences(
    pool: &mut GpuSlotPool<SharedAllocation, WinSlotFence>,
    out: &Sender<(Response, Vec<u8>)>,
) -> Result<(), (String, bool)> {
    let now = Instant::now();
    let mut stalled = Vec::new();
    for (idx, slot) in pool.slots.iter_mut().enumerate() {
        let SlotState::WaitingGpuFence { seq, since } = slot.state else { continue };
        let completed = slot.extra.completed_value();
        if completed == u64::MAX {
            return Err(("D3D12 device removed while polling slot release fence".to_owned(), true));
        }
        if completed >= seq {
            slot.extra.disarm_wait();
            pool.use_seq = pool.use_seq.saturating_add(1);
            slot.state = SlotState::Free { last_used: pool.use_seq };
        } else if now.saturating_duration_since(since) >= RELEASE_FENCE_STALL_TIMEOUT {
            slot.extra.disarm_wait();
            stalled.push(idx);
        }
    }
    for idx in stalled {
        pool.retire_slot(idx, out)?;
    }
    Ok(())
}

fn arm_waiting_fences(
    pool: &mut GpuSlotPool<SharedAllocation, WinSlotFence>,
    remaining: Duration,
) -> Duration {
    // Clear before checking fences and arming waits so a callback firing mid-loop leaves
    // `fence_ready` latched and prevents `SlotCredits::wait_release` from sleeping past it.
    pool.credits.clear_fence_ready();
    let credits = &pool.credits;
    let now = Instant::now();
    let mut cap = remaining;
    for slot in &mut pool.slots {
        let SlotState::WaitingGpuFence { seq, since } = slot.state else { continue };
        let until_stall =
            RELEASE_FENCE_STALL_TIMEOUT.saturating_sub(now.saturating_duration_since(since));
        if until_stall.is_zero() || slot.extra.completed_value() >= seq {
            return Duration::ZERO;
        }
        cap = cap.min(until_stall);
        if !slot.extra.arm_wait(seq, credits) {
            cap = cap.min(FENCE_POLL_SLICE);
        }
    }
    cap
}

fn prepare_slot(
    pool: &mut GpuSlotPool<SharedAllocation, WinSlotFence>,
    device: &wgpu::Device,
    nonce: &str,
    width: u32,
    height: u32,
    need_bytes: u64,
    out: &Sender<(Response, Vec<u8>)>,
) -> Result<Option<usize>, (String, bool)> {
    let epoch = pool.epoch;
    let candidate = match pool.pick_candidate(width, height, need_bytes, out, |slot_id| {
        let name = fence_handle_name(nonce, epoch, slot_id);
        let (release_fence, _handle) = create_shared_fence(device, &name, slot_id)
            .map_err(|reason| (reason, check_device_alive(device).is_err()))?;
        Ok(WinSlotFence {
            wait: FenceWait::default(),
            release_fence: Some(release_fence),
            event: None,
            _handle,
            failed_seq: None,
            name,
        })
    })? {
        SlotPick::Reuse(idx) => return Ok(Some(idx)),
        SlotPick::Prepare(idx) => idx,
        SlotPick::Saturated => return Ok(None),
    };

    let next_gen = pool.slots[candidate].generation.saturating_add(1);
    let slot_id = pool.slots[candidate].slot_id;
    let texture_name = texture_handle_name(nonce, epoch, slot_id, next_gen);
    let alloc = create_shared_texture(device, &texture_name, width, height, need_bytes)
        .map_err(|reason| (reason, check_device_alive(device).is_err()))?;
    let release_fence_name = pool.slots[candidate].extra.name.clone();
    let (w, h, bytes) = (alloc.width, alloc.height, alloc.byte_size);
    pool.register_slot(candidate, next_gen, w, h, bytes, texture_name, release_fence_name, alloc, out)
        .map(Some)
}
