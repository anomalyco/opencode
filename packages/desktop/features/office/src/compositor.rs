//! Draws Office pages and sheet viewports into their Rune effect slots: each page or sheet
//! bitmap rendered by the `opencode-office-engine` sidecar is either imported from a same-adapter
//! shared `Bgra8Unorm` GPU texture via `rune::NativeSurface` (Windows GPU frame lane, zero CPU
//! pixel readback) or uploaded into an `Rgba8Unorm` texture on the window's GPU, and blitted with
//! `blit.wgsl`. Both textures carry straight-alpha sRGB texels so channel order, transfer curve,
//! rounded-corner clipping, and partial alpha match identically across lanes.

use std::collections::HashMap;

use rune::compose::{DeviceKey, Frame};
use rune::render::{Instance, KIND_EFFECT};

use super::registry::{self, BitmapPixels};

/// Maximum pixels per rendered texture, matching the sidecar's ceiling.
const MAX_PIXELS: f64 = 4096.0 * 4096.0;

#[derive(Default)]
pub struct OfficeCompositor {
    gpu: Option<Result<Gpu, (DeviceKey, String)>>,
    /// Per-slot `NativeSurface` handles (at most `MAX_GPU_POOL_SLOTS`) scoped to `surfaces_epoch`
    /// so Rune's `SurfaceImporter` caches opened D3D12 textures and per-slot release fences cleanly.
    #[cfg(target_os = "windows")]
    last_device_key: Option<DeviceKey>,
    #[cfg(target_os = "windows")]
    surfaces_epoch: u64,
    #[cfg(target_os = "windows")]
    slot_surfaces: HashMap<u32, rune::NativeSurface>,
    #[cfg(target_os = "windows")]
    slot_retire_seen: [u64; office_protocol::MAX_GPU_POOL_SLOTS as usize],
}

struct Gpu {
    key: DeviceKey,
    blit: Blit,
    targets: HashMap<u32, Target>,
}

enum TargetBacking {
    Uploaded(wgpu::Texture),
    #[cfg(target_os = "windows")]
    Imported(#[allow(dead_code)] rune::native_surface::ImportedSurface),
}

/// One page or sheet viewport's bound texture.
struct Target {
    backing: TargetBacking,
    bind: wgpu::BindGroup,
    uniform: wgpu::Buffer,
    size: [u32; 2],
    version: u64,
}

struct Blit {
    layout: wgpu::BindGroupLayout,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    sampler: wgpu::Sampler,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SlotUniform {
    rect: [f32; 4],
    clip: [f32; 4],
    pass: [f32; 4],
    fade: [u32; 4],
    flags: [f32; 4],
}

impl OfficeCompositor {
    /// Only while a page or sheet slot is on screen: otherwise the window's frame is Rune's own.
    pub fn draws_own(&self) -> bool {
        matches!(self.gpu, Some(Ok(_)))
    }

    /// Imports pending shared GPU frames via `rune::NativeSurface`, uploads visible RGBA8 byte
    /// bitmaps, and notifies the registry of each slot's device-pixel size.
    pub fn prepare<S>(&mut self, f: &mut Frame<'_, S>) -> bool {
        let slots: Vec<(u32, [f32; 4])> = f
            .rt
            .instances
            .iter()
            .filter(|i| i.params[1] == KIND_EFFECT)
            .filter(|i| registry::is_mark(mark(i)))
            .map(|i| (mark(i), i.rect))
            .collect();
        let key = f.device_key();
        let max_dim = f.device.limits().max_texture_dimension_2d;

        #[cfg(target_os = "windows")]
        {
            let device_reset = self.last_device_key.is_some_and(|prev| prev != key);
            self.last_device_key = Some(key);
            if crate::gpu_lane::sync_host_device(key, device_reset) {
                self.slot_surfaces.clear();
                self.surfaces_epoch = 0;
                registry::invalidate_pending_gpu();
            }
            self.prune_retired_slot_surfaces();
            self.import_pending_gpu(f, key, max_dim);
        }

        if slots.is_empty() {
            self.gpu = None;
            #[cfg(target_os = "windows")]
            if !self.slot_surfaces.is_empty() {
                self.slot_surfaces.clear();
                self.surfaces_epoch = 0;
            }
            return false;
        }
        #[cfg(not(target_os = "windows"))]
        let _ = max_dim;
        self.prepare_inner(&slots, f.device, f.queue, key)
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
    fn import_pending_gpu<S>(&mut self, f: &mut Frame<'_, S>, key: DeviceKey, max_dim: u32) {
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
            let lease = &item.lease;
            if !crate::gpu_lane::is_epoch_active(lease.epoch) {
                lease.mark_abandoned();
                registry::retry_after_gpu_fallback(item.doc_id, item.target, item.seq);
                continue;
            }
            if lease.width == 0 || lease.height == 0 || lease.width > max_dim || lease.height > max_dim {
                let reason = format!(
                    "GPU frame {}x{} exceeds device max texture dimension {max_dim}",
                    lease.width, lease.height
                );
                let _ = crate::gpu_lane::report_import_failed(lease.epoch, reason);
                lease.mark_abandoned();
                self.slot_surfaces.clear();
                self.surfaces_epoch = 0;
                registry::retry_after_gpu_fallback(item.doc_id, item.target, item.seq);
                continue;
            }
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
                let _ = crate::gpu_lane::report_import_failed(lease.epoch, reason);
                lease.mark_abandoned();
                self.slot_surfaces.clear();
                self.surfaces_epoch = 0;
                registry::retry_after_gpu_fallback(item.doc_id, item.target, item.seq);
                continue;
            }
            match f.surface_texture(&surface) {
                Ok(Some(imported)) => {
                    // Rune has submitted the D3D12 copy into `imported.texture()` and queued the
                    // per-slot `ID3D12Fence::Signal` for `lease.release_fence_value`.
                    lease.mark_fence_signaled();
                    registry::promote_gpu_frame(item.doc_id, item.target, item.seq, key, imported);
                }
                Ok(None) => {
                    registry::retry_after_gpu_fallback(item.doc_id, item.target, item.seq);
                }
                Err(reason) => {
                    let _ = crate::gpu_lane::report_import_failed(lease.epoch, reason);
                    lease.mark_abandoned();
                    self.slot_surfaces.clear();
                    self.surfaces_epoch = 0;
                    registry::retry_after_gpu_fallback(item.doc_id, item.target, item.seq);
                }
            }
        }
    }

    fn prepare_inner(&mut self, slots: &[(u32, [f32; 4])], device: &wgpu::Device, queue: &wgpu::Queue, key: DeviceKey) -> bool {
        let marks: Vec<u32> = slots.iter().map(|(m, _)| *m).collect();
        let same = match &self.gpu {
            Some(Ok(g)) => g.key == key,
            Some(Err((k, _))) => *k == key,
            None => false,
        };
        if !same {
            self.gpu = Some(Gpu::new(device, key).map_err(|e| (key, e)));
        }
        let gpu = match self.gpu.as_mut() {
            Some(Ok(gpu)) => gpu,
            Some(Err((_, reason))) => {
                registry::fail_marks(&marks, reason);
                return false;
            }
            None => return false,
        };
        gpu.targets.retain(|m, _| slots.iter().any(|(s, _)| s == m));
        registry::note_painted(&marks);

        let max_dim = device.limits().max_texture_dimension_2d;
        let max = f64::from(max_dim);
        let blit = &gpu.blit;
        for (mark, rect) in slots {
            let (w, h) = (f64::from(rect[2]).max(1.0), f64::from(rect[3]).max(1.0));
            let fit = (MAX_PIXELS / (w * h)).sqrt().min(max / w.max(h)).min(1.0);
            let want = [(w * fit).round().max(1.0) as u32, (h * fit).round().max(1.0) as u32];
            registry::need_size(*mark, want);

            let Some(draw) = registry::bitmap(*mark) else { continue };
            let bmp = draw.bitmap();
            registry::drawn_at(*mark, f64::from(want[0]) / bmp.css_width.max(1.0));
            let size = [bmp.pixel_width, bmp.pixel_height];
            if size[0] == 0 || size[1] == 0 || size[0] > max_dim || size[1] > max_dim {
                continue;
            }
            let version = draw.version();
            if gpu.targets.get(mark).is_some_and(|t| t.size == size && t.version == version) {
                continue;
            }

            match &bmp.pixels {
                BitmapPixels::Rgba(rgba) => {
                    let Some(bytes_per_row) = size[0].checked_mul(4) else { continue };
                    let Some(expected_len) = (bytes_per_row as usize).checked_mul(size[1] as usize) else { continue };
                    if rgba.len() != expected_len {
                        continue;
                    }
                    let existing = gpu
                        .targets
                        .remove(mark)
                        .filter(|t| t.size == size && matches!(t.backing, TargetBacking::Uploaded(_)));
                    let uploaded = catch(|| {
                        let target = existing.unwrap_or_else(|| Target::new_uploaded(device, blit, size));
                        match &target.backing {
                            TargetBacking::Uploaded(texture) => {
                                queue.write_texture(
                                    wgpu::TexelCopyTextureInfo {
                                        texture,
                                        mip_level: 0,
                                        origin: wgpu::Origin3d::ZERO,
                                        aspect: wgpu::TextureAspect::All,
                                    },
                                    rgba,
                                    wgpu::TexelCopyBufferLayout {
                                        offset: 0,
                                        bytes_per_row: Some(bytes_per_row),
                                        rows_per_image: Some(size[1]),
                                    },
                                    wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                                );
                            }
                            #[cfg(target_os = "windows")]
                            TargetBacking::Imported(_) => {}
                        }
                        Ok(target)
                    });
                    match uploaded {
                        Ok(target) => {
                            gpu.targets.insert(*mark, Target { version, ..target });
                        }
                        Err(reason) => {
                            eprintln!("office: page could not be shown: {reason}");
                            registry::fail_marks(&[*mark], &reason);
                        }
                    }
                }
                #[cfg(target_os = "windows")]
                BitmapPixels::GpuPending(_) => {
                    // Pending frames are imported above before `prepare_inner`; if one remains it
                    // was abandoned or scheduled for retry.
                }
                #[cfg(target_os = "windows")]
                BitmapPixels::GpuImported { device: imported_key, surface } => {
                    if *imported_key != key {
                        registry::invalidate_mark_device(*mark, *imported_key);
                        continue;
                    }
                    let reuse_uniform = gpu.targets.remove(mark).map(|t| t.uniform);
                    let bound = catch(|| {
                        Ok(Target::new_imported(device, blit, size, version, surface.clone(), reuse_uniform))
                    });
                    match bound {
                        Ok(target) => {
                            gpu.targets.insert(*mark, target);
                        }
                        Err(reason) => {
                            eprintln!("office: imported GPU page could not be bound: {reason}");
                            registry::fail_marks(&[*mark], &reason);
                        }
                    }
                }
            }
        }
        true
    }

    /// Draws page slot `site` into the open render pass.
    pub fn draw(&mut self, pass: &mut wgpu::RenderPass<'_>, site: &rune::render::EffectSite<'_>, queue: &wgpu::Queue, device: &wgpu::Device) {
        let Some(Ok(gpu)) = self.gpu.as_mut() else { return };
        let Some(target) = gpu.targets.get(&site.mark) else { return };
        let i = site.instance;
        let uniform = SlotUniform {
            rect: [i.rect[0] - site.origin[0], i.rect[1] - site.origin[1], i.rect[2], i.rect[3]],
            clip: i.clip,
            pass: [site.origin[0], site.origin[1], site.size[0] as f32, site.size[1] as f32],
            fade: i.fade,
            flags: [if site.srgb_blend { 1.0 } else { 0.0 }, 1.0, 1.0, 0.0],
        };
        let blit = &mut gpu.blit;
        let format = site.format;
        let pipeline = match catch(|| Ok(blit.pipeline(device, format) as *const wgpu::RenderPipeline)) {
            Ok(ptr) => ptr,
            Err(reason) => {
                eprintln!("office: page blit failed: {reason}");
                registry::fail_marks(&[site.mark], &reason);
                return;
            }
        };
        queue.write_buffer(&target.uniform, 0, bytemuck::bytes_of(&uniform));
        let _ = pipeline;
        pass.set_pipeline(gpu.blit.pipeline(device, format));
        pass.set_bind_group(0, &target.bind, &[]);
        pass.draw(0..4, 0..1);
    }

    pub fn animating(&self) -> bool {
        false
    }
}

fn mark(i: &Instance) -> u32 {
    (i.border[0] as u32 & 0xFFFF) | (i.border[1] as u32 & 0xFFFF) << 16
}

fn panic_reason(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "the Office compositor panicked".to_owned()
    }
}

fn catch<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|p| Err(panic_reason(p)))
}

impl Gpu {
    fn new(device: &wgpu::Device, key: DeviceKey) -> Result<Gpu, String> {
        let blit = catch(|| Ok(Blit::new(device)))?;
        Ok(Gpu { key, blit, targets: HashMap::new() })
    }
}

fn create_uniform(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("office slot"),
        size: std::mem::size_of::<SlotUniform>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn create_bind_group(device: &wgpu::Device, blit: &Blit, uniform: &wgpu::Buffer, view: &wgpu::TextureView) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("office slot"),
        layout: &blit.layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&blit.sampler) },
        ],
    })
}

impl Target {
    fn new_uploaded(device: &wgpu::Device, blit: &Blit, size: [u32; 2]) -> Target {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("office page"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let uniform = create_uniform(device);
        let bind = create_bind_group(device, blit, &uniform, &view);
        Target { backing: TargetBacking::Uploaded(texture), bind, uniform, size, version: u64::MAX }
    }

    #[cfg(target_os = "windows")]
    fn new_imported(
        device: &wgpu::Device,
        blit: &Blit,
        size: [u32; 2],
        version: u64,
        surface: rune::native_surface::ImportedSurface,
        reuse_uniform: Option<wgpu::Buffer>,
    ) -> Target {
        let view = surface.texture().create_view(&wgpu::TextureViewDescriptor::default());
        let uniform = reuse_uniform.unwrap_or_else(|| create_uniform(device));
        let bind = create_bind_group(device, blit, &uniform, &view);
        Target { backing: TargetBacking::Imported(surface), bind, uniform, size, version }
    }
}

impl Blit {
    fn new(device: &wgpu::Device) -> Blit {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("office blit"),
            source: wgpu::ShaderSource::Wgsl(format!("{}\n{}", rune::render::CLIP_WGSL, include_str!("blit.wgsl")).into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ty, count: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("office blit"),
            entries: &[
                entry(0, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
                entry(1, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                entry(2, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("office blit"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("office page"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Blit { layout, pipelines: HashMap::new(), shader, pipeline_layout, sampler }
    }

    fn pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> &wgpu::RenderPipeline {
        let (shader, layout) = (&self.shader, &self.pipeline_layout);
        self.pipelines.entry(format).or_insert_with(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("office blit"),
                layout: Some(layout),
                vertex: wgpu::VertexState { module: shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        })
    }
}
