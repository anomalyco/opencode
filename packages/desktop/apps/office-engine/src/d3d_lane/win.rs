//! Safe pool orchestration and RGBA8 -> BGRA8 swizzle pass for the Windows shared GPU frame lane.
//! All raw DX12 / Win32 `unsafe` calls live in `super::dx12`.

use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use office_protocol::gpu::{fence_handle_name, frame_byte_size, texture_handle_name};
use office_protocol::{
    GpuAlphaMode, GpuColorSpace, GpuFrame, GpuLaneOffer, GpuPixelFormat, GpuPoolSlot,
    GpuSlotRelease, MAX_GPU_POOL_BYTES, MAX_GPU_POOL_SLOTS, Response,
};
use vello::wgpu;
use windows::Win32::Graphics::Direct3D12::ID3D12Fence;

use super::dx12::{
    self, OwnedHandle, SharedAllocation, check_device_alive, create_ready_fence,
    create_shared_fence, create_shared_texture, device_adapter_luid, fence_completed_value,
};
use super::{ExportOutcome, SlotCredits, SlotReleaseMsg};

/// Brief bounded wait when all shared slots are in flight before falling back to RGBA8 bytes for
/// the current frame so requested page/sheet tickets never stall or drop.
const SLOT_WAIT_TIMEOUT: Duration = Duration::from_millis(25);
/// Poll interval while waiting for a signaled consumer `ID3D12Fence` to complete on the GPU.
const FENCE_POLL_SLICE: Duration = Duration::from_millis(2);
/// Deadline after which a `WaitingGpuFence` slot is retired (e.g. host GPU device lost before
/// executing a queued release-fence signal) so the shared pool never remains pinned indefinitely.
const RELEASE_FENCE_STALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Lossless 1:1 fullscreen-triangle transfer from Vello's straight-alpha sRGB `Rgba8Unorm`
/// storage target into a shared `Bgra8Unorm` (`DXGI_FORMAT_B8G8R8A8_UNORM`) render target.
/// Hardware swaps R and B into memory without altering transfer encoding or partial alpha.
const SWIZZLE_WGSL: &str = r#"
@group(0) @binding(0) var src_rgba: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32(i32(i & 1u) * 4 - 1);
    let y = f32(i32(i & 2u) * 2 - 1);
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(src_rgba, vec2<i32>(pos.xy), 0);
}
"#;

/// Explicit lifecycle state machine for one bounded shared texture slot.
enum SlotState {
    Empty,
    Free { last_used: u64 },
    LeasedToHost { fence_value: u64 },
    WaitingGpuFence { fence_value: u64, since: Instant },
}

struct PoolSlot {
    slot_id: u32,
    generation: u64,
    next_fence_value: u64,
    release_fence: ID3D12Fence,
    _release_fence_handle: OwnedHandle,
    release_fence_name: String,
    alloc: Option<SharedAllocation>,
    state: SlotState,
}

impl PoolSlot {
    fn allocated_bytes(&self) -> u64 {
        self.alloc.as_ref().map_or(0, |a| a.byte_size)
    }
}

struct BgraSwizzle {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

impl BgraSwizzle {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("office-bgra-swizzle"),
            source: wgpu::ShaderSource::Wgsl(SWIZZLE_WGSL.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("office-bgra-swizzle"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("office-bgra-swizzle"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("office-bgra-swizzle"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Bgra8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self { layout, pipeline }
    }
}

/// Active same-adapter Windows D3D12 shared-texture producer pool scoped to one `epoch`.
pub struct D3dLane {
    device: wgpu::Device,
    queue: wgpu::Queue,
    epoch: u64,
    nonce: String,
    max_slots: u32,
    max_pool_bytes: u64,
    credits: Arc<SlotCredits>,
    swizzle: BgraSwizzle,
    ready: Option<(ID3D12Fence, OwnedHandle)>,
    ready_in_flight: bool,
    ready_seq: u64,
    use_seq: u64,
    slots: Vec<PoolSlot>,
    release_scratch: Vec<SlotReleaseMsg>,
}

impl Drop for D3dLane {
    fn drop(&mut self) {
        if self.ready_in_flight
            && let Some((fence, event)) = self.ready.take()
            && fence_completed_value(&fence) != u64::MAX
        {
            dx12::retire_ready_fence(&self.device, &self.queue, fence, event);
        }
    }
}

impl D3dLane {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        offer: GpuLaneOffer,
        credits: Arc<SlotCredits>,
    ) -> Result<Self, String> {
        let actual_luid = device_adapter_luid(device)
            .ok_or_else(|| "GPU lane requires wgpu's DX12 backend".to_owned())?;
        if actual_luid != offer.adapter_luid {
            return Err(format!(
                "adapter LUID mismatch (wanted {:?}, got {:?})",
                offer.adapter_luid, actual_luid
            ));
        }
        check_device_alive(device)?;
        let (ready_fence, ready_event) = create_ready_fence(device)?;
        let swizzle = BgraSwizzle::new(device);
        Ok(Self {
            device: device.clone(),
            queue: queue.clone(),
            epoch: offer.epoch,
            nonce: offer.session_nonce,
            max_slots: offer.max_slots.min(MAX_GPU_POOL_SLOTS),
            max_pool_bytes: offer.max_pool_bytes.min(MAX_GPU_POOL_BYTES),
            credits,
            swizzle,
            ready: Some((ready_fence, ready_event)),
            ready_in_flight: false,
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

    /// Reclaims all completed/idle shared texture allocations (emitting `GpuSlotRetired`) so VRAM
    /// returns to the OS when the last document closes, on host `on_rest`, or after idle timeout.
    pub fn trim_idle_slots(&mut self, out: &Sender<(Response, Vec<u8>)>) -> Result<(), (String, bool)> {
        self.reclaim_ready_slots(out)?;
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
        if let Err(reason) = check_device_alive(device) {
            return ExportOutcome::LaneLost { epoch: self.epoch, reason, device_lost: true };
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

        let (slot_id, generation, release_fence_value) = {
            let slot = &self.slots[slot_idx];
            let Some(alloc) = slot.alloc.as_ref() else {
                return ExportOutcome::FallbackOnce;
            };
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("office-bgra-swizzle"),
                layout: &self.swizzle.layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(src_view),
                }],
            });
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("office-bgra-export"),
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("office-bgra-swizzle"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &alloc.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.swizzle.pipeline);
                pass.set_bind_group(0, &bind, &[]);
                pass.draw(0..3, 0..1);
            }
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
            (slot.slot_id, slot.generation, slot.next_fence_value.saturating_add(1))
        };

        let Some((ready_fence, ready_event)) = self.ready.as_ref() else {
            return ExportOutcome::LaneLost {
                epoch: self.epoch,
                reason: "producer ready fence unavailable".to_owned(),
                device_lost: false,
            };
        };
        self.ready_seq = self.ready_seq.saturating_add(1);
        let ready_value = self.ready_seq;
        if let Err(err) = dx12::signal_and_wait_ready(queue, ready_fence, ready_event, ready_value) {
            self.ready_in_flight = err.signaled;
            let device_lost = check_device_alive(device).is_err();
            return ExportOutcome::LaneLost { epoch: self.epoch, reason: err.reason, device_lost };
        }
        self.ready_in_flight = false;
        if self.credits.is_epoch_disabled(self.epoch) {
            return ExportOutcome::LaneLost {
                epoch: self.epoch,
                reason: "GPU frame lane disabled during export".to_owned(),
                device_lost: false,
            };
        }

        let slot = &mut self.slots[slot_idx];
        slot.next_fence_value = release_fence_value;
        slot.state = SlotState::LeasedToHost { fence_value: release_fence_value };
        ExportOutcome::Published(GpuFrame {
            epoch: self.epoch,
            slot_id,
            generation,
            width,
            height,
            format: GpuPixelFormat::Bgra8Unorm,
            color_space: GpuColorSpace::Srgb,
            alpha: GpuAlphaMode::Straight,
            producer_fence_value: ready_value,
            release_fence_value,
        })
    }

    fn total_pool_bytes(&self) -> u64 {
        self.slots.iter().map(PoolSlot::allocated_bytes).fold(0u64, u64::saturating_add)
    }

    fn reclaim_ready_slots(&mut self, out: &Sender<(Response, Vec<u8>)>) -> Result<(), (String, bool)> {
        self.release_scratch.clear();
        self.credits.drain_releases(self.epoch, &mut self.release_scratch);
        self.apply_pending_releases()?;
        self.poll_waiting_fences(out)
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
            let SlotState::LeasedToHost { fence_value } = slot.state else {
                continue;
            };
            match msg.release {
                GpuSlotRelease::Discarded => {
                    self.use_seq = self.use_seq.saturating_add(1);
                    slot.state = SlotState::Free { last_used: self.use_seq };
                }
                GpuSlotRelease::FenceSignaled { fence_value: rv } if rv == fence_value => {
                    slot.state = SlotState::WaitingGpuFence { fence_value, since: Instant::now() };
                }
                GpuSlotRelease::FenceSignaled { fence_value: rv } if rv < fence_value => {}
                GpuSlotRelease::FenceSignaled { fence_value: rv } => {
                    result = Err((
                        format!(
                            "host release fence {rv} exceeded published value {fence_value} on slot {}",
                            slot.slot_id
                        ),
                        false,
                    ));
                    break;
                }
            }
        }
        self.release_scratch = pending;
        self.release_scratch.clear();
        result
    }

    fn poll_waiting_fences(&mut self, out: &Sender<(Response, Vec<u8>)>) -> Result<(), (String, bool)> {
        let now = Instant::now();
        let mut stalled = Vec::new();
        for (idx, slot) in self.slots.iter_mut().enumerate() {
            let SlotState::WaitingGpuFence { fence_value, since } = slot.state else {
                continue;
            };
            let completed = fence_completed_value(&slot.release_fence);
            if completed == u64::MAX {
                return Err(("D3D12 device removed while polling slot release fence".to_owned(), true));
            }
            if completed >= fence_value {
                self.use_seq = self.use_seq.saturating_add(1);
                slot.state = SlotState::Free { last_used: self.use_seq };
            } else if now.saturating_duration_since(since) >= RELEASE_FENCE_STALL_TIMEOUT {
                // Host device may have been lost before executing the queued Signal. Retiring
                // drops only our COM ref / NT handle; any live host copy retains its own COM ref,
                // and the next allocation gets a brand-new texture and bumped generation.
                stalled.push(idx);
            }
        }
        for idx in stalled {
            self.retire_slot_alloc(idx, out)?;
        }
        Ok(())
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
            self.reclaim_ready_slots(out)?;
            if let Some(idx) = self.try_pick_or_prepare_slot(device, width, height, need_bytes, out)? {
                return Ok(Some(idx));
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(None);
            };
            let has_waiting = self
                .slots
                .iter()
                .any(|s| matches!(s.state, SlotState::WaitingGpuFence { .. }));
            let slice = if has_waiting { remaining.min(FENCE_POLL_SLICE) } else { remaining };
            self.release_scratch.clear();
            self.credits.wait_release(self.epoch, slice, &mut self.release_scratch);
            self.apply_pending_releases()?;
        }
    }

    fn push_empty_slot(&mut self, device: &wgpu::Device) -> Result<usize, (String, bool)> {
        let slot_id = self.slots.len() as u32;
        let release_fence_name = fence_handle_name(&self.nonce, self.epoch, slot_id);
        let (release_fence, handle) = create_shared_fence(device, &release_fence_name, slot_id)
            .map_err(|reason| (reason, check_device_alive(device).is_err()))?;
        self.slots.push(PoolSlot {
            slot_id,
            generation: 0,
            next_fence_value: 0,
            release_fence,
            _release_fence_handle: handle,
            release_fence_name,
            alloc: None,
            state: SlotState::Empty,
        });
        Ok(self.slots.len() - 1)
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
            .filter(|s| matches!(s.state, SlotState::LeasedToHost { .. } | SlotState::WaitingGpuFence { .. }))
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
            self.push_empty_slot(device)?
        } else if let Some(idx) = lru_free {
            idx
        } else if (self.slots.len() as u32) < self.max_slots {
            self.push_empty_slot(device)?
        } else {
            return Ok(None);
        };

        self.retire_slot_alloc(candidate, out)?;
        while self.total_pool_bytes().saturating_add(need_bytes) > self.max_pool_bytes {
            let Some(victim) = self
                .slots
                .iter()
                .enumerate()
                .filter(|&(idx, _)| idx != candidate)
                .filter_map(|(idx, s)| match s.state {
                    SlotState::Free { last_used } if s.alloc.is_some() => Some((idx, last_used)),
                    _ => None,
                })
                .min_by_key(|&(_, last_used)| last_used)
                .map(|(idx, _)| idx)
            else {
                return Ok(None);
            };
            self.retire_slot_alloc(victim, out)?;
        }

        let next_gen = self.slots[candidate].generation.saturating_add(1);
        let slot_id = self.slots[candidate].slot_id;
        let texture_name = texture_handle_name(&self.nonce, self.epoch, slot_id, next_gen);
        let alloc = create_shared_texture(device, &texture_name, width, height, need_bytes)
            .map_err(|reason| (reason, check_device_alive(device).is_err()))?;
        let release_fence_name = self.slots[candidate].release_fence_name.clone();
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
                texture_name,
                release_fence_name,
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
