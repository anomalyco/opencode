//! Safe pool orchestration for the macOS `IOSurface` + Mach-port zero-copy GPU frame lane.
//!
//! All raw Mach / CoreFoundation / `IOSurface` / Metal `unsafe` calls live in `super::iosurface`.
//! macOS samples imported `IOSurface`s in place without copying, so each leased slot stays
//! `SlotState::Leased` until the host returns `GpuSlotRelease::Completed { sequence }` (fired from
//! `rune::native_surface::macos::PixelBuffer::on_release`) or `GpuSlotRelease::Discarded`.

use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

use office_protocol::gpu::{mach_service_name, parse_session_nonce_bytes};
use office_protocol::{
    GpuLaneOffer, GpuSlotRelease, MACOS_GPU_POOL_SLOTS, MAX_GPU_POOL_BYTES, Response,
};
use vello::wgpu;

use super::iosurface::{self, AllocResult, MachSender, SharedAllocation};
use super::pool::{GpuSlotPool, PoolSlot, SlotPick, SlotState};
use super::swizzle::BgraSwizzle;
use super::{ExportOutcome, SlotCredits};

/// Maximum wait for the producer's own Metal swizzle submission to finish on the GPU.
const READY_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Active macOS `IOSurface` + Mach-port producer pool scoped to one `epoch`.
pub struct MacLane {
    nonce_bytes: [u8; 16],
    sender: MachSender,
    swizzle: BgraSwizzle,
    ready_seq: u64,
    pool: GpuSlotPool<SharedAllocation>,
}

impl MacLane {
    pub fn new(device: &wgpu::Device, offer: GpuLaneOffer, credits: Arc<SlotCredits>) -> Result<Self, String> {
        iosurface::verify_unified_metal_device(device)?;
        let nonce_bytes = parse_session_nonce_bytes(&offer.session_nonce)
            .ok_or_else(|| "invalid GPU lane session nonce".to_owned())?;
        let sender = MachSender::connect(&mach_service_name(&offer.session_nonce, offer.epoch))?;
        let swizzle = BgraSwizzle::new(device);
        let pool = GpuSlotPool::new(
            offer.epoch,
            offer.max_slots.min(MACOS_GPU_POOL_SLOTS),
            offer.max_pool_bytes.min(MAX_GPU_POOL_BYTES),
            credits,
        );
        Ok(Self { nonce_bytes, sender, swizzle, ready_seq: 0, pool })
    }

    pub fn epoch(&self) -> u64 {
        self.pool.epoch
    }

    pub fn has_allocated_slots(&self) -> bool {
        self.pool.has_allocated_slots()
    }

    pub fn trim_idle_slots(&mut self, out: &Sender<(Response, Vec<u8>)>) -> Result<(), (String, bool)> {
        self.pool.drain_releases(apply_release)?;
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
        let need_bytes = match self.pool.preflight(width, height, || Ok(())) {
            Ok(bytes) => bytes,
            Err(outcome) => return outcome,
        };
        let (sender, nonce) = (&self.sender, self.nonce_bytes);
        let slot_idx = match self.pool.acquire(
            apply_release,
            |_| Ok(()),
            |_, rem| rem,
            |pool| prepare_slot(pool, device, sender, nonce, width, height, need_bytes, out),
        ) {
            Ok(Some(idx)) => idx,
            Ok(None) => return ExportOutcome::FallbackOnce,
            Err((reason, device_lost)) => {
                return ExportOutcome::LaneLost { epoch: self.pool.epoch, reason, device_lost };
            }
        };

        let (sequence, submission) = {
            let slot = &self.pool.slots[slot_idx];
            let Some(alloc) = slot.alloc.as_ref() else { return ExportOutcome::FallbackOnce };
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("office-iosurface-export"),
            });
            self.swizzle.encode(device, &mut encoder, src_view, &alloc.view);
            (slot.next_seq.saturating_add(1), queue.submit(Some(encoder.finish())))
        };

        if let Err(err) = device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(READY_WAIT_TIMEOUT),
        }) {
            return ExportOutcome::LaneLost {
                epoch: self.pool.epoch,
                reason: format!("Metal GPU export completion wait failed: {err}"),
                device_lost: true,
            };
        }

        self.ready_seq = self.ready_seq.saturating_add(1);
        self.pool.publish(slot_idx, width, height, self.ready_seq, sequence)
    }
}

fn apply_release(
    slot: &mut PoolSlot<SharedAllocation>,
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
        GpuSlotRelease::Completed { sequence: rv } if rv == seq => {
            *use_seq = use_seq.saturating_add(1);
            slot.state = SlotState::Free { last_used: *use_seq };
            Ok(())
        }
        GpuSlotRelease::Completed { sequence: rv } if rv < seq => Ok(()),
        GpuSlotRelease::Completed { sequence: rv } => Err(format!(
            "host release sequence {rv} exceeded published value {seq} on slot {}",
            slot.slot_id
        )),
        GpuSlotRelease::FenceSignaled { .. } => Err(format!(
            "unexpected D3D12 FenceSignaled release on macOS IOSurface slot {}",
            slot.slot_id
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_slot(
    pool: &mut GpuSlotPool<SharedAllocation>,
    device: &wgpu::Device,
    sender: &MachSender,
    nonce: [u8; 16],
    width: u32,
    height: u32,
    need_bytes: u64,
    out: &Sender<(Response, Vec<u8>)>,
) -> Result<Option<usize>, (String, bool)> {
    let candidate = match pool.pick_candidate(width, height, need_bytes, out, |_| Ok(()))? {
        SlotPick::Reuse(idx) => return Ok(Some(idx)),
        SlotPick::Prepare(idx) => idx,
        SlotPick::Saturated => return Ok(None),
    };
    let alloc = match iosurface::create_shared_texture(device, width, height, need_bytes, pool.max_pool_bytes) {
        Ok(AllocResult::Created(alloc)) => alloc,
        Ok(AllocResult::ExceedsBudget) => return Ok(None),
        Err(reason) => return Err((reason, false)),
    };
    if !pool.evict_until_fits(candidate, alloc.alloc_bytes, out)? {
        return Ok(None);
    }
    let next_gen = pool.slots[candidate].generation.saturating_add(1);
    let slot_id = pool.slots[candidate].slot_id;
    // Transfer the owned Mach send right strictly BEFORE announcing `GpuSlotRegistered` on stdout.
    sender
        .send_slot(nonce, pool.epoch, slot_id, next_gen, alloc.width, alloc.height, &alloc.surface)
        .map_err(|reason| (reason, false))?;
    let (w, h, bytes) = (alloc.width, alloc.height, alloc.alloc_bytes);
    pool.register_slot(candidate, next_gen, w, h, bytes, String::new(), String::new(), alloc, out).map(Some)
}
