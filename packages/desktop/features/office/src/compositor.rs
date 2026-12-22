//! Draws Office pages and sheet viewports into their Rune effect slots: each page or sheet
//! bitmap rendered by the `opencode-office-engine` sidecar is either imported from a shared
//! `Bgra8Unorm` GPU texture via `rune::NativeSurface` (Windows DX12 shared-fence or macOS
//! `IOSurface` Mach-port lane, zero CPU pixel readback) or uploaded into an `Rgba8Unorm` texture
//! on the window's GPU, and blitted with `blit.wgsl`. Both textures carry straight-alpha sRGB
//! texels so channel order, transfer curve, rounded-corner clipping, and partial alpha match
//! identically across lanes.

mod blit;
mod cpu;

#[cfg(any(target_os = "windows", target_os = "macos"))]
use rune::NativeSurface;
use rune::compose::{DeviceKey, Frame};
#[cfg(any(target_os = "windows", target_os = "macos"))]
use rune::native_surface::ImportedSurface;
use rune::render::{Instance, KIND_EFFECT};
use rune::wgpu;
#[cfg(target_os = "windows")]
use rustc_hash::FxHashMap;

use super::registry;
use blit::Gpu;

#[cfg(any(target_os = "windows", target_os = "macos"))]
type SurfaceImportResult = Result<Option<ImportedSurface>, String>;

/// Bounded wait for an out-of-band macOS Mach `IOSurface` port right before falling back to bytes.
#[cfg(target_os = "macos")]
const MACH_PORT_ARRIVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// Explicit macOS Mach-port wait state for pending `IOSurface` slot rights.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MachWait {
    #[default]
    Idle,
    Awaiting,
}

/// Bounded 2-frame follow-up schedule for pumping Metal completion after dropping an evicted macOS
/// `ImportedSurface` so `PixelBuffer::on_release` returns its credit promptly.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ReleasePoll {
    #[default]
    Idle,
    FirstFollowUp,
    FinalFollowUp,
}

#[cfg(target_os = "macos")]
type MacSyncState = (MachWait, ReleasePoll);

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
enum MacSyncEvent {
    LaneInvalidated,
    MachPortPending,
    NoMachPortPending,
    SurfaceRetired,
    FrameWithoutRetirement,
    MetalReleasesDrained,
    MetalReleasePendingAfterRetirement,
    MetalReleasePendingOnFollowUp,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MacSyncEffect {
    None,
    PollDevice,
}

#[cfg(target_os = "macos")]
fn step_mac_sync((mach, poll): &mut MacSyncState, event: MacSyncEvent) -> MacSyncEffect {
    match event {
        MacSyncEvent::LaneInvalidated | MacSyncEvent::NoMachPortPending => *mach = MachWait::Idle,
        MacSyncEvent::MachPortPending => *mach = MachWait::Awaiting,
        MacSyncEvent::SurfaceRetired => return MacSyncEffect::PollDevice,
        MacSyncEvent::FrameWithoutRetirement => {
            if *poll != ReleasePoll::Idle {
                return MacSyncEffect::PollDevice;
            }
        }
        MacSyncEvent::MetalReleasesDrained => *poll = ReleasePoll::Idle,
        MacSyncEvent::MetalReleasePendingAfterRetirement => *poll = ReleasePoll::FirstFollowUp,
        MacSyncEvent::MetalReleasePendingOnFollowUp => {
            *poll = match *poll {
                ReleasePoll::FirstFollowUp => ReleasePoll::FinalFollowUp,
                ReleasePoll::Idle | ReleasePoll::FinalFollowUp => ReleasePoll::Idle,
            };
        }
    }
    MacSyncEffect::None
}

#[derive(Default)]
pub struct OfficeCompositor {
    gpu: Option<Result<Gpu, (DeviceKey, String)>>,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    last_device_key: Option<DeviceKey>,
    /// Per-slot `NativeSurface` handles (at most `MAX_GPU_POOL_SLOTS`) scoped to `surfaces_epoch`
    /// so Rune's `SurfaceImporter` caches opened D3D12 textures and per-slot release fences cleanly.
    #[cfg(target_os = "windows")]
    surfaces_epoch: u64,
    #[cfg(target_os = "windows")]
    slot_surfaces: FxHashMap<u32, rune::NativeSurface>,
    #[cfg(target_os = "windows")]
    slot_retire_seen: [u64; office_protocol::MAX_GPU_POOL_SLOTS as usize],
    /// Single scratch `NativeSurface` used transiently to import macOS `IOSurface` `PixelBuffer`s
    /// and immediately cleared so Rune's importer cache does not pin retired pool slots.
    #[cfg(target_os = "macos")]
    scratch_surface: rune::NativeSurface,
    /// Explicit synchronization state for macOS Mach-port arrival and bounded Metal release polls.
    #[cfg(target_os = "macos")]
    mac_sync: MacSyncState,
    /// Per-frame RGBA8 bitmap snapshots held between `prepare_cpu` and `finish_cpu`.
    cpu_targets: Vec<(u32, registry::PageDraw)>,
    /// Whether this compositor currently holds a CPU Office consumer registration in `gpu_lane`.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    cpu_consumer_active: std::sync::atomic::AtomicBool,
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
impl Drop for OfficeCompositor {
    fn drop(&mut self) {
        self.release_cpu_consumer();
    }
}

impl OfficeCompositor {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub(super) fn set_cpu_consumer_active(&self, active: bool) {
        let prev = self.cpu_consumer_active.swap(active, std::sync::atomic::Ordering::AcqRel);
        if prev != active && crate::gpu_lane::set_cpu_consumer(active) {
            registry::invalidate_pending_gpu();
        }
    }

    /// Releases this compositor's active CPU Office consumer registration, if held.
    pub fn release_cpu_consumer(&self) {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        self.set_cpu_consumer_active(false);
    }

    /// Only while a page or sheet slot is on screen: otherwise the window's frame is Rune's own.
    pub fn draws_own(&self) -> bool {
        matches!(self.gpu, Some(Ok(_)))
    }

    /// Imports pending shared GPU frames via `rune::NativeSurface`, uploads visible RGBA8 byte
    /// bitmaps, and notifies the registry of each slot's device-pixel size.
    pub fn prepare<S>(&mut self, f: &mut Frame<'_, S>) -> bool {
        let key = f.device_key();
        let (device, queue) = (f.device, f.queue);
        // Collect visible effect slots before borrowing `f` mutably for `Frame::surface_texture`.
        let slots = collect_slots(&f.rt.instances);
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            self.prepare_erased(slots, key, device, queue, &mut |surface: &NativeSurface| {
                f.surface_texture(surface)
            })
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            self.prepare_erased(slots, key, device, queue)
        }
    }

    #[inline(never)]
    fn prepare_erased(
        &mut self,
        slots: Vec<(u32, [f32; 4])>,
        key: DeviceKey,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        import: &mut dyn FnMut(&NativeSurface) -> SurfaceImportResult,
    ) -> bool {
        self.cpu_targets.clear();
        self.release_cpu_consumer();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            let max_dim = device.limits().max_texture_dimension_2d;
            let device_reset = self.last_device_key.is_some_and(|prev| prev != key);
            self.last_device_key = Some(key);
            if crate::gpu_lane::sync_host_device(key, device_reset) {
                #[cfg(target_os = "windows")]
                {
                    self.slot_surfaces.clear();
                    self.surfaces_epoch = 0;
                }
                #[cfg(target_os = "macos")]
                {
                    self.scratch_surface.clear();
                    step_mac_sync(&mut self.mac_sync, MacSyncEvent::LaneInvalidated);
                }
                registry::invalidate_pending_gpu();
            }
            #[cfg(target_os = "windows")]
            self.prune_retired_slot_surfaces();
            self.import_pending_gpu(key, max_dim, import);
        }

        if slots.is_empty() {
            #[cfg(target_os = "macos")]
            let dropped_imported = matches!(&self.gpu, Some(Ok(g)) if g.has_imported_targets());
            self.gpu = None;
            #[cfg(target_os = "windows")]
            if !self.slot_surfaces.is_empty() {
                self.slot_surfaces.clear();
                self.surfaces_epoch = 0;
            }
            #[cfg(target_os = "macos")]
            self.maybe_poll_mac_releases(device, dropped_imported);
            return false;
        }
        let (drawn, dropped_imported) = self.prepare_inner(&slots, device, queue, key);
        #[cfg(target_os = "macos")]
        self.maybe_poll_mac_releases(device, dropped_imported);
        #[cfg(not(target_os = "macos"))]
        let _ = dropped_imported;
        drawn
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn fail_gpu_import(&mut self, item: &registry::PendingGpuFrame, reason: String) {
        let _ = crate::gpu_lane::report_import_failed(item.lease.epoch, reason);
        item.lease.mark_abandoned();
        #[cfg(target_os = "windows")]
        {
            self.slot_surfaces.clear();
            self.surfaces_epoch = 0;
        }
        registry::retry_after_gpu_fallback(item.doc_id, item.target, item.seq);
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn check_pending_gpu(&mut self, item: &registry::PendingGpuFrame, max_dim: u32) -> bool {
        let lease = &item.lease;
        if !crate::gpu_lane::is_epoch_active(lease.epoch) {
            lease.mark_abandoned();
            registry::retry_after_gpu_fallback(item.doc_id, item.target, item.seq);
            return false;
        }
        if lease.width == 0 || lease.height == 0 || lease.width > max_dim || lease.height > max_dim {
            let reason = format!(
                "GPU frame {}x{} exceeds device max texture dimension {max_dim}",
                lease.width, lease.height
            );
            self.fail_gpu_import(item, reason);
            return false;
        }
        true
    }

    #[cfg(target_os = "windows")]
    fn prune_retired_slot_surfaces(&mut self) {
        for (slot_idx, seen) in self.slot_retire_seen.iter_mut().enumerate() {
            let current = crate::gpu_lane::slot_retire_gen(slot_idx as u32);
            if current != *seen {
                *seen = current;
                if let Some(surface) = self.slot_surfaces.remove(&(slot_idx as u32)) {
                    surface.clear();
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    fn import_pending_gpu(
        &mut self,
        key: DeviceKey,
        max_dim: u32,
        import: &mut dyn FnMut(&NativeSurface) -> SurfaceImportResult,
    ) {
        let active_epoch = crate::gpu_lane::active_epoch();
        if active_epoch != Some(self.surfaces_epoch) {
            self.slot_surfaces.clear();
            self.surfaces_epoch = active_epoch.unwrap_or(0);
        }
        let mut pending = registry::collect_pending_gpu();
        if pending.is_empty() {
            return;
        }
        pending.sort_unstable_by_key(|item| (item.lease.slot_id, item.lease.release_fence_value));
        for item in pending {
            if !self.check_pending_gpu(&item, max_dim) {
                continue;
            }
            let lease = &item.lease;
            if self.surfaces_epoch != lease.epoch {
                self.slot_surfaces.clear();
                self.surfaces_epoch = lease.epoch;
            }
            let surface = self.slot_surfaces.entry(lease.slot_id).or_default().clone();
            let shared = rune::native_surface::windows::SharedTexture::named(
                lease.texture_name.as_str(),
                lease.width,
                lease.height,
            )
            .release_fence(lease.release_fence_name.as_str(), lease.release_fence_value);
            if let Err(reason) = surface.push_shared(shared, lease.release_fence_value) {
                self.fail_gpu_import(&item, reason);
                continue;
            }
            match import(&surface) {
                Ok(Some(imported)) => {
                    // Rune has submitted the D3D12 copy into `imported.texture()` and queued the
                    // per-slot `ID3D12Fence::Signal` for `lease.release_fence_value`.
                    lease.mark_fence_signaled();
                    registry::promote_gpu_frame(item.doc_id, item.target, item.seq, key, imported);
                }
                Ok(None) => registry::retry_after_gpu_fallback(item.doc_id, item.target, item.seq),
                Err(reason) => self.fail_gpu_import(&item, reason),
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn maybe_poll_mac_releases(&mut self, device: &rune::wgpu::Device, dropped_imported: bool) {
        let surface_retired = dropped_imported || registry::take_mac_gpu_evicted();
        let check_event = if surface_retired {
            MacSyncEvent::SurfaceRetired
        } else {
            MacSyncEvent::FrameWithoutRetirement
        };
        if step_mac_sync(&mut self.mac_sync, check_event) == MacSyncEffect::PollDevice {
            device.poll(rune::wgpu::PollType::Poll).ok();
            let awaiting_gpu =
                crate::gpu_lane::in_flight_slot_count() > registry::resident_gpu_frame_count();
            let done_event = match (awaiting_gpu, surface_retired) {
                (false, _) => MacSyncEvent::MetalReleasesDrained,
                (true, true) => MacSyncEvent::MetalReleasePendingAfterRetirement,
                (true, false) => MacSyncEvent::MetalReleasePendingOnFollowUp,
            };
            step_mac_sync(&mut self.mac_sync, done_event);
        }
    }

    #[cfg(target_os = "macos")]
    fn import_pending_gpu(
        &mut self,
        key: DeviceKey,
        max_dim: u32,
        import: &mut dyn FnMut(&NativeSurface) -> SurfaceImportResult,
    ) {
        use crate::gpu_lane::mac_mach::{SlotLookup, lookup_slot_surface, wrap_iosurface_for_frame};
        let mut pending = registry::collect_pending_gpu();
        if pending.is_empty() {
            step_mac_sync(&mut self.mac_sync, MacSyncEvent::NoMachPortPending);
            return;
        }
        let mut scan_event = MacSyncEvent::NoMachPortPending;
        pending.sort_unstable_by_key(|item| (item.lease.slot_id, item.lease.release_fence_value));
        let now = rune::time::Instant::now();
        for item in pending {
            if !self.check_pending_gpu(&item, max_dim) {
                continue;
            }
            let lease = &item.lease;
            let owned = match lookup_slot_surface(lease.epoch, lease.slot_id, lease.generation) {
                SlotLookup::Ready(surface) => surface,
                SlotLookup::Pending => {
                    if now.saturating_duration_since(lease.created_at) < MACH_PORT_ARRIVAL_TIMEOUT {
                        scan_event = MacSyncEvent::MachPortPending;
                    } else {
                        self.fail_gpu_import(
                            &item,
                            format!(
                                "timed out waiting for macOS IOSurface Mach port on slot {} gen {}",
                                lease.slot_id, lease.generation
                            ),
                        );
                    }
                    continue;
                }
                SlotLookup::Failed(reason) => {
                    self.fail_gpu_import(&item, reason);
                    continue;
                }
                SlotLookup::Missing => {
                    self.fail_gpu_import(
                        &item,
                        format!(
                            "missing macOS IOSurface Mach port for slot {} gen {}",
                            lease.slot_id, lease.generation
                        ),
                    );
                    continue;
                }
            };
            if owned.width() != lease.width || owned.height() != lease.height {
                self.fail_gpu_import(
                    &item,
                    format!(
                        "macOS IOSurface {}x{} did not match frame {}x{}",
                        owned.width(),
                        owned.height(),
                        lease.width,
                        lease.height
                    ),
                );
                continue;
            }
            let release_lease = std::sync::Arc::clone(lease);
            let pb = match wrap_iosurface_for_frame(&owned, move || release_lease.mark_completed()) {
                Ok(pb) => pb,
                Err(reason) => {
                    self.fail_gpu_import(&item, reason);
                    continue;
                }
            };
            if let Err(reason) = self.scratch_surface.push(pb, lease.release_fence_value) {
                self.fail_gpu_import(&item, reason);
                continue;
            }
            match import(&self.scratch_surface) {
                Ok(Some(imported)) => {
                    // Arm `on_release` only after `imported` retains the `CVMetalTexture` and
                    // `PixelBuffer`, then evict `scratch_surface` from Rune's importer cache so
                    // retiring the page drops the last reference once Metal finishes sampling.
                    lease.arm_completed();
                    self.scratch_surface.clear();
                    import(&self.scratch_surface).ok();
                    registry::promote_gpu_frame(item.doc_id, item.target, item.seq, key, imported);
                }
                Ok(None) => {
                    self.scratch_surface.clear();
                    registry::retry_after_gpu_fallback(item.doc_id, item.target, item.seq);
                }
                Err(reason) => {
                    self.scratch_surface.clear();
                    self.fail_gpu_import(&item, reason);
                }
            }
        }
        step_mac_sync(&mut self.mac_sync, scan_event);
    }

    pub fn animating(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.mac_sync != (MachWait::Idle, ReleasePoll::Idle)
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }
}

#[inline(never)]
fn collect_slots(instances: &[Instance]) -> Vec<(u32, [f32; 4])> {
    instances
        .iter()
        .filter(|i| i.params[1] == KIND_EFFECT)
        .filter(|i| registry::is_mark(mark(i)))
        .map(|i| (mark(i), i.rect))
        .collect()
}

fn mark(i: &Instance) -> u32 {
    (i.border[0] as u32 & 0xFFFF) | (i.border[1] as u32 & 0xFFFF) << 16
}
