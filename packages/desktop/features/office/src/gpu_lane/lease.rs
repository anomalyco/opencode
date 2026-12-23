//! Admission and release of individual frames from an active GPU slot pool.

use std::sync::Mutex;
#[cfg(target_os = "macos")]
use std::sync::atomic::Ordering;

use office_protocol::{GpuAlphaMode, GpuColorSpace, GpuFrame, GpuPixelFormat, GpuSlotRelease, Request};

#[cfg(target_os = "macos")]
use super::IN_FLIGHT_SLOTS;
use super::{
    ActiveLane, FrameReject, GpuLaneState, controller, discard_unaccepted_frame, is_epoch_active,
    report_import_failed,
};

/// Explicit lifecycle state machine for one accepted [`GpuFrameLease`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaseState {
    Pending,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Armed,
    Released,
    Abandoned,
}

#[derive(Clone, Copy, Debug)]
enum LeaseEvent {
    #[cfg(target_os = "windows")]
    FenceSignaled,
    #[cfg(target_os = "macos")]
    ArmCompleted,
    #[cfg(target_os = "macos")]
    Completed,
    Abandoned,
    Dropped,
}

#[derive(Clone, Copy, Debug)]
enum LeaseEffect {
    None,
    ClearOnly,
    Release(GpuSlotRelease),
}

fn step_lease(state: &mut LeaseState, event: LeaseEvent, release_fence_value: u64) -> LeaseEffect {
    match (*state, event) {
        #[cfg(target_os = "windows")]
        (LeaseState::Pending, LeaseEvent::FenceSignaled) => {
            *state = LeaseState::Released;
            LeaseEffect::Release(GpuSlotRelease::FenceSignaled { fence_value: release_fence_value })
        }
        #[cfg(target_os = "macos")]
        (LeaseState::Pending, LeaseEvent::ArmCompleted) => {
            *state = LeaseState::Armed;
            LeaseEffect::None
        }
        #[cfg(target_os = "macos")]
        (LeaseState::Armed, LeaseEvent::Completed) => {
            *state = LeaseState::Released;
            LeaseEffect::Release(GpuSlotRelease::Completed { sequence: release_fence_value })
        }
        #[cfg(target_os = "macos")]
        (LeaseState::Pending, LeaseEvent::Completed) => LeaseEffect::None,
        (LeaseState::Pending | LeaseState::Armed, LeaseEvent::Abandoned) => {
            *state = LeaseState::Abandoned;
            LeaseEffect::ClearOnly
        }
        (LeaseState::Pending | LeaseState::Armed, LeaseEvent::Dropped) => {
            *state = LeaseState::Released;
            LeaseEffect::Release(GpuSlotRelease::Discarded)
        }
        (LeaseState::Released | LeaseState::Abandoned, _) => LeaseEffect::None,
        #[cfg(target_os = "windows")]
        (LeaseState::Armed, LeaseEvent::FenceSignaled) => LeaseEffect::None,
        #[cfg(target_os = "macos")]
        (LeaseState::Armed, LeaseEvent::ArmCompleted) => LeaseEffect::None,
    }
}

/// RAII lease for one accepted cross-process GPU frame.
///
/// Guarantees a slot credit is ALWAYS returned to `opencode-office-engine` even if the page is
/// scrolled off, evicted, superseded by a newer ticket, or its document is closed before
/// `OfficeCompositor::prepare` imports it. On macOS, where `IOSurface` is sampled in place,
/// `mark_completed` fires from `PixelBuffer::on_release` strictly after every host handle and
/// Metal GPU command buffer finishes reading the surface.
pub struct GpuFrameLease {
    pub epoch: u64,
    pub slot_id: u32,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    #[cfg(target_os = "windows")]
    pub texture_name: String,
    #[cfg(target_os = "windows")]
    pub release_fence_name: String,
    pub release_fence_value: u64,
    #[cfg(target_os = "macos")]
    pub created_at: rune::time::Instant,
    state: Mutex<LeaseState>,
}

impl GpuFrameLease {
    fn apply(&self, event: LeaseEvent) {
        let effect = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            step_lease(&mut state, event, self.release_fence_value)
        };
        match effect {
            LeaseEffect::None => {}
            LeaseEffect::ClearOnly => {
                #[cfg(target_os = "macos")]
                IN_FLIGHT_SLOTS.fetch_sub(1, Ordering::AcqRel);
                clear_slot_in_flight(self.epoch, self.slot_id, self.generation);
            }
            LeaseEffect::Release(release) => {
                #[cfg(target_os = "macos")]
                IN_FLIGHT_SLOTS.fetch_sub(1, Ordering::AcqRel);
                clear_slot_in_flight(self.epoch, self.slot_id, self.generation);
                if is_epoch_active(self.epoch) {
                    crate::engine::send(
                        Request::ReleaseGpuSlot {
                            epoch: self.epoch,
                            slot_id: self.slot_id,
                            generation: self.generation,
                            release,
                        },
                        None,
                    );
                }
            }
        }
    }

    /// Windows: marks the frame as imported on Rune's D3D12 queue (which already queued a signal
    /// on `release_fence_name` for `release_fence_value`) and returns `FenceSignaled`.
    #[cfg(target_os = "windows")]
    pub fn mark_fence_signaled(&self) {
        self.apply(LeaseEvent::FenceSignaled);
    }

    /// macOS: arms `mark_completed` once `Frame::surface_texture` has succeeded and returned a
    /// live `ImportedSurface` retaining the `PixelBuffer` and its `on_release` callback.
    #[cfg(target_os = "macos")]
    pub fn arm_completed(&self) {
        self.apply(LeaseEvent::ArmCompleted);
    }

    /// macOS: invoked from `PixelBuffer::on_release` once every host reference, `CVMetalTexture`,
    /// and Metal command buffer sampling this `IOSurface` has retired.
    #[cfg(target_os = "macos")]
    pub fn mark_completed(&self) {
        self.apply(LeaseEvent::Completed);
    }

    /// Suppresses individual slot release after `DisableGpuLane` already tore down `self.epoch`.
    pub fn mark_abandoned(&self) {
        self.apply(LeaseEvent::Abandoned);
    }
}

impl Drop for GpuFrameLease {
    fn drop(&mut self) {
        self.apply(LeaseEvent::Dropped);
    }
}

fn clear_slot_in_flight(epoch: u64, slot_id: u32, generation: u64) {
    if !is_epoch_active(epoch) {
        return;
    }
    let mut guard = controller().lock().unwrap_or_else(|e| e.into_inner());
    if let GpuLaneState::Active(act) = &mut guard.state
        && act.epoch == epoch
        && let Some(slot) = act.slots.get_mut(&slot_id)
        && slot.generation == generation
    {
        slot.in_flight = false;
    }
}

/// Validates an incoming GPU frame against the active pool slot, format/color/alpha contract,
/// dimensions, single-lease exclusivity, and per-slot monotonic release sequence, returning an
/// RAII [`GpuFrameLease`].
pub(crate) fn acquire_frame_lease(frame: &GpuFrame) -> Result<GpuFrameLease, FrameReject> {
    let mut guard = controller().lock().unwrap_or_else(|e| e.into_inner());
    let GpuLaneState::Active(act) = &mut guard.state else {
        return Err(FrameReject::StaleEpoch);
    };
    let ActiveLane { epoch, slots, watermarks, .. } = &mut **act;
    if frame.epoch != *epoch {
        return Err(FrameReject::StaleEpoch);
    }
    let check = (|| -> Result<GpuFrameLease, String> {
        if frame.format != GpuPixelFormat::Bgra8Unorm {
            return Err("GPU frame pixel format must be bgra8_unorm".to_owned());
        }
        if frame.color_space != GpuColorSpace::Srgb {
            return Err("GPU frame color space must be srgb".to_owned());
        }
        if frame.alpha != GpuAlphaMode::Straight {
            return Err("GPU frame alpha mode must be straight".to_owned());
        }
        if frame.producer_fence_value == 0 || frame.release_fence_value == 0 {
            return Err("GPU frame fence values must be non-zero".to_owned());
        }
        let slot = slots
            .get_mut(&frame.slot_id)
            .ok_or_else(|| format!("GPU frame referenced unregistered slot {}", frame.slot_id))?;
        if slot.in_flight {
            return Err(format!(
                "concurrent GPU frame published on already-leased slot {}",
                frame.slot_id
            ));
        }
        if slot.generation != frame.generation {
            return Err(format!(
                "GPU frame generation {} did not match registered slot {} generation {}",
                frame.generation, frame.slot_id, slot.generation
            ));
        }
        if slot.width != frame.width || slot.height != frame.height {
            return Err(format!(
                "GPU frame size {}x{} did not match registered slot size {}x{}",
                frame.width, frame.height, slot.width, slot.height
            ));
        }
        let wm = watermarks.entry(frame.slot_id).or_default();
        if frame.release_fence_value <= wm.last_release_fence_value {
            return Err(format!(
                "GPU frame release fence {} did not advance past {} on slot {}",
                frame.release_fence_value, wm.last_release_fence_value, frame.slot_id
            ));
        }
        wm.last_release_fence_value = frame.release_fence_value;
        slot.in_flight = true;
        #[cfg(target_os = "macos")]
        IN_FLIGHT_SLOTS.fetch_add(1, Ordering::AcqRel);
        Ok(GpuFrameLease {
            epoch: frame.epoch,
            slot_id: frame.slot_id,
            generation: frame.generation,
            width: frame.width,
            height: frame.height,
            #[cfg(target_os = "windows")]
            texture_name: slot.texture_name.clone(),
            #[cfg(target_os = "windows")]
            release_fence_name: slot.release_fence_name.clone(),
            release_fence_value: frame.release_fence_value,
            #[cfg(target_os = "macos")]
            created_at: rune::time::Instant::now(),
            state: Mutex::new(LeaseState::Pending),
        })
    })();
    match check {
        Ok(lease) => Ok(lease),
        Err(reason) => {
            let bad_epoch = frame.epoch;
            drop(guard);
            discard_unaccepted_frame(frame);
            let _ = report_import_failed(bad_epoch, reason);
            Err(FrameReject::InvalidatedLane)
        }
    }
}
