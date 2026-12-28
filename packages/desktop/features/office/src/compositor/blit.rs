//! Bind Office bitmaps and draw their textures into Rune effect slots.

use rune::compose::DeviceKey;
use rune::wgpu;
use rustc_hash::FxHashMap;

use super::OfficeCompositor;
use crate::registry::{self, BitmapPixels};

/// Maximum pixels per rendered texture, matching the sidecar's ceiling.
const MAX_PIXELS: f64 = 4096.0 * 4096.0;

pub(super) struct Gpu {
    key: DeviceKey,
    blit: Blit,
    targets: FxHashMap<u32, Target>,
}

enum TargetBacking {
    Uploaded(wgpu::Texture),
    #[cfg(any(target_os = "windows", target_os = "macos"))]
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
    pipelines: FxHashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    sampler: wgpu::Sampler,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SlotUniform {
    rect: [f32; 4],
    clip: [f32; 4],
    pass: [f32; 4],
    fade: [u32; 4],
    flags: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<SlotUniform>() == 80);

impl SlotUniform {
    fn to_le_bytes(self) -> [u8; 80] {
        let mut out = [0u8; 80];
        write_f32_4(&mut out[0..16], self.rect);
        write_f32_4(&mut out[16..32], self.clip);
        write_f32_4(&mut out[32..48], self.pass);
        write_u32_4(&mut out[48..64], self.fade);
        write_f32_4(&mut out[64..80], self.flags);
        out
    }
}

fn write_f32_4(dst: &mut [u8], src: [f32; 4]) {
    for (chunk, v) in dst.chunks_exact_mut(4).zip(src) {
        chunk.copy_from_slice(&v.to_le_bytes());
    }
}

fn write_u32_4(dst: &mut [u8], src: [u32; 4]) {
    for (chunk, v) in dst.chunks_exact_mut(4).zip(src) {
        chunk.copy_from_slice(&v.to_le_bytes());
    }
}

impl OfficeCompositor {
    pub(super) fn prepare_inner(&mut self, slots: &[(u32, [f32; 4])], device: &wgpu::Device, queue: &wgpu::Queue, key: DeviceKey) -> (bool, bool) {
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut dropped_imported = false;
        let marks: Vec<u32> = slots.iter().map(|(m, _)| *m).collect();
        let same = match &self.gpu {
            Some(Ok(g)) => g.key == key,
            Some(Err((k, _))) => *k == key,
            None => false,
        };
        if !same {
            #[cfg(target_os = "macos")]
            if matches!(&self.gpu, Some(Ok(g)) if g.has_imported_targets()) {
                dropped_imported = true;
            }
            self.gpu = Some(Gpu::new(device, key).map_err(|e| (key, e)));
        }
        let gpu = match self.gpu.as_mut() {
            Some(Ok(gpu)) => gpu,
            Some(Err((_, reason))) => {
                registry::fail_marks(&marks, reason);
                return (false, dropped_imported);
            }
            None => return (false, dropped_imported),
        };
        gpu.targets.retain(|m, t| {
            let keep = slots.iter().any(|(s, _)| s == m);
            #[cfg(target_os = "macos")]
            if !keep && matches!(t.backing, TargetBacking::Imported(_)) {
                dropped_imported = true;
            }
            #[cfg(not(target_os = "macos"))]
            let _ = t;
            keep
        });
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
                    let Some(expected_len) = (bytes_per_row as usize).checked_mul(size[1] as usize) else {
                        continue;
                    };
                    if rgba.len() != expected_len {
                        continue;
                    }
                    let removed = gpu.targets.remove(mark);
                    #[cfg(target_os = "macos")]
                    if removed.as_ref().is_some_and(|t| matches!(t.backing, TargetBacking::Imported(_))) {
                        dropped_imported = true;
                    }
                    let existing = removed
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
                            #[cfg(any(target_os = "windows", target_os = "macos"))]
                            TargetBacking::Imported(_) => {}
                        }
                        Ok(target)
                    });
                    match uploaded {
                        Ok(target) => {
                            gpu.targets.insert(*mark, Target { version, ..target });
                        }
                        Err(reason) => {
                            opencode_kernel::diag_eprintln!("office: page could not be shown: {reason}");
                            registry::fail_marks(&[*mark], &reason);
                        }
                    }
                }
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                BitmapPixels::GpuPending(_) => {}
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                BitmapPixels::GpuImported { device: imported_key, surface } => {
                    if *imported_key != key {
                        registry::invalidate_mark_device(*mark, *imported_key);
                        continue;
                    }
                    let prev = gpu.targets.remove(mark);
                    #[cfg(target_os = "macos")]
                    if prev.as_ref().is_some_and(|t| matches!(t.backing, TargetBacking::Imported(_))) {
                        dropped_imported = true;
                    }
                    let reuse_uniform = prev.map(|t| t.uniform);
                    let bound = catch(|| {
                        Ok(Target::new_imported(device, blit, size, version, surface.clone(), reuse_uniform))
                    });
                    match bound {
                        Ok(target) => {
                            gpu.targets.insert(*mark, target);
                        }
                        Err(reason) => {
                            opencode_kernel::diag_eprintln!("office: imported GPU page could not be bound: {reason}");
                            registry::fail_marks(&[*mark], &reason);
                        }
                    }
                }
            }
        }
        (true, dropped_imported)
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
        if let Err(reason) = catch(|| Ok(blit.pipeline(device, format) as *const wgpu::RenderPipeline)) {
            opencode_kernel::diag_eprintln!("office: page blit failed: {reason}");
            registry::fail_marks(&[site.mark], &reason);
            return;
        }
        queue.write_buffer(&target.uniform, 0, &uniform.to_le_bytes());
        pass.set_pipeline(gpu.blit.pipeline(device, format));
        pass.set_bind_group(0, &target.bind, &[]);
        pass.draw(0..4, 0..1);
    }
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
        Ok(Gpu { key, blit, targets: FxHashMap::default() })
    }

    #[cfg(target_os = "macos")]
    pub(super) fn has_imported_targets(&self) -> bool {
        self.targets.values().any(|t| matches!(t.backing, TargetBacking::Imported(_)))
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

    #[cfg(any(target_os = "windows", target_os = "macos"))]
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
            source: wgpu::ShaderSource::Wgsl(format!("{}\n{}", rune::render::CLIP_WGSL, include_str!("../blit.wgsl")).into()),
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
        Blit { layout, pipelines: FxHashMap::default(), shader, pipeline_layout, sampler }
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
