//! Safe pool orchestration for the macOS `IOSurface` + Mach-port zero-copy GPU frame lane.
//!
//! All raw Mach / CoreFoundation / `IOSurface` / Metal `unsafe` calls live in `super::iosurface`.
//! macOS samples imported `IOSurface`s in place without copying, so each leased slot stays
//! `LeasedToHost` until the host returns `GpuSlotRelease::Completed { sequence }` (fired from
//! `rune::native_surface::macos::PixelBuffer::on_release` after all host handles and Metal GPU
//! reads complete) or `GpuSlotRelease::Discarded`. On pool saturation, `export` returns
//! `ExportOutcome::FallbackOnce` so the requested page or sheet renders on the RGBA8 byte lane
//! without dropping the ticket or overwriting an in-use surface.

use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use office_protocol::gpu::{frame_byte_size, mach_service_name, parse_session_nonce_bytes};
use office_protocol::{
    GpuAlphaMode, GpuColorSpace, GpuFrame, GpuLaneOffer, GpuPixelFormat, GpuPoolSlot,
    GpuSlotRelease, MACOS_GPU_POOL_SLOTS, MAX_GPU_POOL_BYTES, Response,
};
use vello::wgpu;

use super::iosurface::{self, AllocResult, MachSender, SharedAllocation};
use super::swizzle::BgraSwizzle;
use super::{ExportOutcome, SlotCredits, SlotReleaseMsg};

/// Brief bounded wait when all `IOSurface` slots are in flight before falling back to RGBA8 bytes
/// for the current frame so requested page/sheet tickets never stall or drop.
const SLOT_WAIT_TIMEOUT: Duration = Duration::from_millis(25);
/// Maximum wait for the producer's own Metal swizzle submission to finish on the GPU before
/// publishing `Response::PageGpu` / `Response::FrameGpu`.
const READY_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Explicit lifecycle state machine for one bounded macOS `IOSurface` pool slot.
#[derive(Clone, Copy)]
enum SlotState {
    Empty,
    Free { last_used: u64 },
    LeasedToHost { sequence: u64 },
}

enum SlotEvent {
    Released(GpuSlotRelease),
}

enum SlotTransition {
    Unchanged,
    Freed,
    ProtocolError(String),
}

fn step_slot(state: &mut SlotState, slot_id: u32, use_seq: &mut u64, event: SlotEvent) -> SlotTransition {
    match (*state, event) {
        (SlotState::LeasedToHost { .. }, SlotEvent::Released(GpuSlotRelease::Discarded)) => {
            *use_seq = use_seq.saturating_add(1);
            *state = SlotState::Free { last_used: *use_seq };
            SlotTransition::Freed
        }
        (SlotState::LeasedToHost { sequence }, SlotEvent::Released(GpuSlotRelease::Completed { sequence: rv }))
            if rv == sequence =>
        {
            *use_seq = use_seq.saturating_add(1);
            *state = SlotState::Free { last_used: *use_seq };
            SlotTransition::Freed
        }
        (SlotState::LeasedToHost { sequence }, SlotEvent::Released(GpuSlotRelease::Completed { sequence: rv }))
            if rv < sequence =>
        {
            SlotTransition::Unchanged
        }
        (SlotState::LeasedToHost { sequence }, SlotEvent::Released(GpuSlotRelease::Completed { sequence: rv })) => {
            SlotTransition::ProtocolError(format!(
                "host release sequence {rv} exceeded published value {sequence} on slot {slot_id}"
            ))
        }
        (SlotState::LeasedToHost { .. }, SlotEvent::Released(GpuSlotRelease::FenceSignaled { .. })) => {
            SlotTransition::ProtocolError(format!(
                "unexpected D3D12 FenceSignaled release on macOS IOSurface slot {slot_id}"
            ))
        }
        _ => SlotTransition::Unchanged,
    }
}

struct PoolSlot {
    slot_id: u32,
    generation: u64,
    next_sequence: u64,
    alloc: Option<SharedAllocation>,
    state: SlotState,
}

impl PoolSlot {
    fn allocated_bytes(&self) -> u64 {
        self.alloc.as_ref().map_or(0, |a| a.alloc_bytes)
    }
}

/// Active macOS `IOSurface` + Mach-port producer pool scoped to one `epoch`.
pub struct MacLane {
    epoch: u64,
    nonce_bytes: [u8; 16],
    max_slots: u32,
    max_pool_bytes: u64,
    credits: Arc<SlotCredits>,
    sender: MachSender,
    swizzle: BgraSwizzle,
    ready_seq: u64,
    use_seq: u64,
    slots: Vec<PoolSlot>,
    release_scratch: Vec<SlotReleaseMsg>,
}

impl MacLane {
    pub fn new(
        device: &wgpu::Device,
        offer: GpuLaneOffer,
        credits: Arc<SlotCredits>,
    ) -> Result<Self, String> {
        iosurface::verify_unified_metal_device(device)?;
        let nonce_bytes = parse_session_nonce_bytes(&offer.session_nonce)
            .ok_or_else(|| "invalid GPU lane session nonce".to_owned())?;
        let service_name = mach_service_name(&offer.session_nonce, offer.epoch);
        let sender = MachSender::connect(&service_name)?;
        let swizzle = BgraSwizzle::new(device);
        Ok(Self {
            epoch: offer.epoch,
            nonce_bytes,
            max_slots: offer.max_slots.min(MACOS_GPU_POOL_SLOTS),
            max_pool_bytes: offer.max_pool_bytes.min(MAX_GPU_POOL_BYTES),
            credits,
            sender,
            swizzle,
            ready_seq: 0,
            use_seq: 0,
            slots: Vec::new(),
            release_scratch: Vec::new(),
        })
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn has_allocated_slots(&self) -> bool {
        self.slots.iter().any(|s| s.alloc.is_some())
    }

    /// Reclaims all completed/idle `IOSurface` allocations (emitting `GpuSlotRetired`) so GPU
    /// memory returns to the OS when the last document closes, on host `on_rest`, or after idle.
    pub fn trim_idle_slots(&mut self, out: &Sender<(Response, Vec<u8>)>) -> Result<(), (String, bool)> {
        self.drain_and_apply_releases()?;
        for idx in 0..self.slots.len() {
            if matches!(self.slots[idx].state, SlotState::Free { .. }) {
                self.retire_slot_alloc(idx, out)?;
            }
        }
        Ok(())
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
        if self.credits.is_epoch_disabled(self.epoch) {
            return ExportOutcome::LaneLost {
                epoch: self.epoch,
                reason: "GPU frame lane disabled by host".to_owned(),
                device_lost: false,
            };
        }
        let Some(need_bytes) = frame_byte_size(width, height) else {
            return ExportOutcome::FallbackOnce;
        };
        if need_bytes > self.max_pool_bytes {
            return ExportOutcome::FallbackOnce;
        }

        let slot_idx = match self.acquire_slot(device, width, height, need_bytes, out) {
            Ok(Some(idx)) => idx,
            Ok(None) => return ExportOutcome::FallbackOnce,
            Err((reason, device_lost)) => {
                return ExportOutcome::LaneLost { epoch: self.epoch, reason, device_lost };
            }
        };

        let (slot_id, generation, sequence, submission) = {
            let slot = &self.slots[slot_idx];
            let Some(alloc) = slot.alloc.as_ref() else {
                return ExportOutcome::FallbackOnce;
            };
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("office-iosurface-export"),
            });
            self.swizzle.encode(device, &mut encoder, src_view, &alloc.view);
            let submission = queue.submit(Some(encoder.finish()));
            (slot.slot_id, slot.generation, slot.next_sequence.saturating_add(1), submission)
        };

        // Wait for the Metal swizzle command buffer to complete before publishing so the host's
        // cross-process `CVMetalTextureCache` always observes coherent, finalized pixels.
        if let Err(err) = device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(READY_WAIT_TIMEOUT),
        }) {
            return ExportOutcome::LaneLost {
                epoch: self.epoch,
                reason: format!("Metal GPU export completion wait failed: {err}"),
                device_lost: true,
            };
        }
        if self.credits.is_epoch_disabled(self.epoch) {
            return ExportOutcome::LaneLost {
                epoch: self.epoch,
                reason: "GPU frame lane disabled during export".to_owned(),
                device_lost: false,
            };
        }

        self.ready_seq = self.ready_seq.saturating_add(1);
        let slot = &mut self.slots[slot_idx];
        slot.next_sequence = sequence;
        slot.state = SlotState::LeasedToHost { sequence };
        ExportOutcome::Published(GpuFrame {
            epoch: self.epoch,
            slot_id,
            generation,
            width,
            height,
            format: GpuPixelFormat::Bgra8Unorm,
            color_space: GpuColorSpace::Srgb,
            alpha: GpuAlphaMode::Straight,
            producer_fence_value: self.ready_seq,
            release_fence_value: sequence,
        })
    }

    fn total_pool_bytes(&self) -> u64 {
        self.slots.iter().map(PoolSlot::allocated_bytes).fold(0u64, u64::saturating_add)
    }

    fn drain_and_apply_releases(&mut self) -> Result<(), (String, bool)> {
        self.release_scratch.clear();
        self.credits.drain_releases(self.epoch, &mut self.release_scratch);
        self.apply_pending_releases()
    }

    fn apply_pending_releases(&mut self) -> Result<(), (String, bool)> {
        let pending = std::mem::take(&mut self.release_scratch);
        let mut result = Ok(());
        for &msg in &pending {
            let Some(slot) = self.slots.get_mut(msg.slot_id as usize) else {
                continue;
            };
            if slot.generation != msg.generation {
                continue;
            }
            match step_slot(&mut slot.state, slot.slot_id, &mut self.use_seq, SlotEvent::Released(msg.release)) {
                SlotTransition::Unchanged | SlotTransition::Freed => {}
                SlotTransition::ProtocolError(reason) => {
                    result = Err((reason, false));
                    break;
                }
            }
        }
        self.release_scratch = pending;
        self.release_scratch.clear();
        result
    }

    fn acquire_slot(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
        need_bytes: u64,
        out: &Sender<(Response, Vec<u8>)>,
    ) -> Result<Option<usize>, (String, bool)> {
        let deadline = Instant::now() + SLOT_WAIT_TIMEOUT;
        loop {
            if self.credits.is_epoch_disabled(self.epoch) {
                return Err(("GPU frame lane disabled by host".to_owned(), false));
            }
            self.drain_and_apply_releases()?;
            if let Some(idx) = self.try_pick_or_prepare_slot(device, width, height, need_bytes, out)? {
                return Ok(Some(idx));
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(None);
            };
            self.release_scratch.clear();
            self.credits.wait_release(self.epoch, remaining, &mut self.release_scratch);
            self.apply_pending_releases()?;
        }
    }

    fn push_empty_slot(&mut self) -> usize {
        let slot_id = self.slots.len() as u32;
        self.slots.push(PoolSlot {
            slot_id,
            generation: 0,
            next_sequence: 0,
            alloc: None,
            state: SlotState::Empty,
        });
        self.slots.len() - 1
    }

    fn retire_slot_alloc(
        &mut self,
        idx: usize,
        out: &Sender<(Response, Vec<u8>)>,
    ) -> Result<(), (String, bool)> {
        if self.slots[idx].alloc.take().is_some() {
            self.slots[idx].state = SlotState::Empty;
            let resp = Response::GpuSlotRetired {
                epoch: self.epoch,
                slot_id: self.slots[idx].slot_id,
                generation: self.slots[idx].generation,
            };
            if out.send((resp, Vec::new())).is_err() {
                return Err(("stdout channel closed retiring GPU slot".to_owned(), false));
            }
        }
        Ok(())
    }

    fn evict_free_until_fits(
        &mut self,
        exclude: usize,
        need_bytes: u64,
        out: &Sender<(Response, Vec<u8>)>,
    ) -> Result<bool, (String, bool)> {
        while self.total_pool_bytes().saturating_add(need_bytes) > self.max_pool_bytes {
            let Some(victim) = self
                .slots
                .iter()
                .enumerate()
                .filter(|&(idx, _)| idx != exclude)
                .filter_map(|(idx, s)| match s.state {
                    SlotState::Free { last_used } if s.alloc.is_some() => Some((idx, last_used)),
                    _ => None,
                })
                .min_by_key(|&(_, last_used)| last_used)
                .map(|(idx, _)| idx)
            else {
                return Ok(false);
            };
            self.retire_slot_alloc(victim, out)?;
        }
        Ok(true)
    }

    fn try_pick_or_prepare_slot(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
        need_bytes: u64,
        out: &Sender<(Response, Vec<u8>)>,
    ) -> Result<Option<usize>, (String, bool)> {
        if let Some(idx) = self.slots.iter().enumerate().find_map(|(idx, s)| {
            matches!(s.state, SlotState::Free { .. })
                .then_some(s.alloc.as_ref())
                .flatten()
                .filter(|a| a.width == width && a.height == height)
                .map(|_| idx)
        }) {
            return Ok(Some(idx));
        }

        let busy_bytes: u64 = self
            .slots
            .iter()
            .filter(|s| matches!(s.state, SlotState::LeasedToHost { .. }))
            .map(PoolSlot::allocated_bytes)
            .fold(0u64, u64::saturating_add);
        if busy_bytes.saturating_add(need_bytes) > self.max_pool_bytes {
            return Ok(None);
        }

        let lru_free = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(idx, s)| match s.state {
                SlotState::Free { last_used } => Some((idx, last_used)),
                _ => None,
            })
            .min_by_key(|&(_, last_used)| last_used)
            .map(|(idx, _)| idx);

        let candidate = if let Some(idx) = self.slots.iter().position(|s| matches!(s.state, SlotState::Empty)) {
            idx
        } else if (self.slots.len() as u32) < self.max_slots
            && self.total_pool_bytes().saturating_add(need_bytes) <= self.max_pool_bytes
        {
            self.push_empty_slot()
        } else if let Some(idx) = lru_free {
            idx
        } else if (self.slots.len() as u32) < self.max_slots {
            self.push_empty_slot()
        } else {
            return Ok(None);
        };

        self.retire_slot_alloc(candidate, out)?;
        if !self.evict_free_until_fits(candidate, need_bytes, out)? {
            return Ok(None);
        }

        let alloc = match iosurface::create_shared_texture(
            device,
            width,
            height,
            need_bytes,
            self.max_pool_bytes,
        ) {
            Ok(AllocResult::Created(alloc)) => alloc,
            Ok(AllocResult::ExceedsBudget) => return Ok(None),
            Err(reason) => return Err((reason, false)),
        };

        // Re-check against actual row-aligned `IOSurface` allocation size so real residency stays
        // strictly within `self.max_pool_bytes`.
        if !self.evict_free_until_fits(candidate, alloc.alloc_bytes, out)? {
            return Ok(None);
        }

        let next_gen = self.slots[candidate].generation.saturating_add(1);
        let slot_id = self.slots[candidate].slot_id;
        // Transfer the owned Mach send right BEFORE announcing `GpuSlotRegistered` on stdout.
        // Never send numeric Mach ports or global `IOSurfaceID`s inside JSON metadata.
        self.sender
            .send_slot(
                self.nonce_bytes,
                self.epoch,
                slot_id,
                next_gen,
                width,
                height,
                &alloc.surface,
            )
            .map_err(|reason| (reason, false))?;

        let reg = Response::GpuSlotRegistered {
            slot: GpuPoolSlot {
                epoch: self.epoch,
                slot_id,
                generation: next_gen,
                width,
                height,
                format: GpuPixelFormat::Bgra8Unorm,
                color_space: GpuColorSpace::Srgb,
                alpha: GpuAlphaMode::Straight,
                texture_name: String::new(),
                release_fence_name: String::new(),
            },
        };
        if out.send((reg, Vec::new())).is_err() {
            return Err(("stdout channel closed registering GPU slot".to_owned(), false));
        }

        self.use_seq = self.use_seq.saturating_add(1);
        let slot = &mut self.slots[candidate];
        slot.generation = next_gen;
        slot.alloc = Some(alloc);
        slot.state = SlotState::Free { last_used: self.use_seq };
        Ok(Some(candidate))
    }
}
