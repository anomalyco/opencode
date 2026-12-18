//! The GPU path for STL previews: the same view as [`crate::stl::render`] (rotation,
//! perspective, fit, key + fill + ambient flat shading, nearest-wins depth, transparent ground),
//! rasterized on a small standalone wgpu device and read back into the RGBA buffer the image
//! pipeline already takes. It runs only on the `stl-render` worker thread. The CPU rasterizer
//! stays the fallback: on wasm32, when no adapter or device can be had, and for good after any
//! device error.
//!
//! Framing stays on the CPU (one cheap pass over the rotated corners, exactly the CPU renderer's
//! first pass), so both paths fit the model identically and the shader only projects and shades.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::stl::{self, Mesh};

/// How long the worker waits for the next frame before releasing the mesh buffer and render
/// targets (the device stays, so the next drag starts without re-initializing).
const IDLE_TRIM: Duration = Duration::from_secs(3);
/// Triangles staged per vertex-buffer upload, bounding the transient CPU copy of a big mesh.
const UPLOAD_TRIS: usize = 32 * 1024;
/// Bytes per vertex: position then normal, three `f32` each.
const VERTEX_BYTES: u64 = 24;

/// The GPU path's lifecycle. `Init` until the first frame asks for a device; `Ready` while it
/// works; `Failed` for good once creation or any frame fails, so every later frame takes the CPU
/// renderer and the reason is logged once.
#[derive(Default)]
pub(crate) enum Gpu {
    #[default]
    Init,
    Ready(Box<Ready>),
    Failed,
}

impl Gpu {
    /// Renders one frame as tightly packed RGBA rows, or `None` when the GPU path is unavailable
    /// and the caller should take the CPU renderer.
    pub(crate) fn render(&mut self, mesh: &Arc<Mesh>, yaw: f32, pitch: f32, width: u32, height: u32) -> Option<Vec<u8>> {
        if matches!(self, Gpu::Init) {
            *self = match Ready::new() {
                Ok(ready) => Gpu::Ready(Box::new(ready)),
                Err(why) => {
                    eprintln!("stl preview: no GPU ({why}), using the CPU renderer");
                    Gpu::Failed
                }
            };
        }
        let Gpu::Ready(ready) = self else { return None };
        match ready.frame(mesh, yaw, pitch, width, height) {
            Ok(rgba) => Some(rgba),
            Err(why) => {
                eprintln!("stl preview: GPU render failed ({why}), using the CPU renderer");
                *self = Gpu::Failed;
                None
            }
        }
    }

    /// The worker's next message. While GPU buffers are held it waits at most [`IDLE_TRIM`],
    /// releases them, then waits as long as it takes.
    pub(crate) fn next<T>(&mut self, inbox: &Receiver<T>) -> Option<T> {
        let Gpu::Ready(ready) = self else { return inbox.recv().ok() };
        if ready.mesh.is_none() && ready.target.is_none() {
            return inbox.recv().ok();
        }
        match inbox.recv_timeout(IDLE_TRIM) {
            Ok(msg) => Some(msg),
            Err(RecvTimeoutError::Timeout) => {
                ready.mesh = None;
                ready.target = None;
                inbox.recv().ok()
            }
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }
}

/// A working device with its pipeline, plus the last mesh's vertex buffer and the last frame
/// size's targets, each rebuilt only when the mesh or size changes.
pub(crate) struct Ready {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// Set by the device's error and loss callbacks; the next frame then fails over to the CPU.
    broken: Arc<AtomicBool>,
    mesh: Option<MeshBuffer>,
    target: Option<Target>,
}

/// One mesh's interleaved vertices. `Weak` identifies the mesh without keeping it alive.
struct MeshBuffer {
    mesh: Weak<Mesh>,
    buffer: wgpu::Buffer,
    vertices: u32,
}

/// The render targets and readback buffer for one frame size.
struct Target {
    size: [u32; 2],
    color: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    staging: wgpu::Buffer,
    /// Bytes per staged row, padded to `COPY_BYTES_PER_ROW_ALIGNMENT`.
    row: u32,
}

impl Ready {
    fn new() -> Result<Self, String> {
        // `Instance::new` panics when the build enabled no backend (a standalone files build).
        if wgpu::Instance::enabled_backend_features().is_empty() {
            return Err("no wgpu backend in this build".into());
        }
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = rune::task::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
        let (device, queue) = rune::task::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("stl-preview"),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
        let broken = Arc::new(AtomicBool::new(false));
        let flag = broken.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            eprintln!("stl preview: GPU error: {e}");
            flag.store(true, Ordering::Relaxed);
        }));
        let flag = broken.clone();
        device.set_device_lost_callback(move |_, why| {
            eprintln!("stl preview: GPU device lost: {why}");
            flag.store(true, Ordering::Relaxed);
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("stl-preview"),
            source: wgpu::ShaderSource::Wgsl(shader_source().into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("stl-preview"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("stl-preview-uniforms"),
            size: 48,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("stl-preview"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("stl-preview"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("stl-preview"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: VERTEX_BYTES,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
                    ],
                })],
            },
            // The CPU rasterizer draws both faces, so the GPU culls nothing either.
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Ok(Self { device, queue, pipeline, uniforms, bind_group, broken, mesh: None, target: None })
    }

    /// One frame: frame on the CPU, draw, copy out, unpad. A model with no visible extent gives
    /// the CPU renderer's transparent frame without touching the GPU.
    fn frame(&mut self, mesh: &Arc<Mesh>, yaw: f32, pitch: f32, width: u32, height: u32) -> Result<Vec<u8>, String> {
        let (w, h) = (width as usize, height as usize);
        let radius = mesh.radius();
        let Some(view) = (!mesh.is_empty() && w >= 2 && h >= 2 && radius.is_finite() && radius > 0.0)
            .then(|| framing(mesh, yaw, pitch, w as f32, h as f32))
            .flatten()
        else {
            return Ok(vec![0; w * h * 4]);
        };
        self.upload_mesh(mesh);
        self.ensure_target([width, height]);
        let (Some(buf), Some(target)) = (&self.mesh, &self.target) else {
            return Err("missing GPU buffers".into());
        };
        let uniforms: Vec<u8> = view.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.queue.write_buffer(&self.uniforms, 0, &uniforms);
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stl-preview") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("stl-preview"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &target.depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.set_vertex_buffer(0, buf.buffer.slice(..));
            pass.draw(0..buf.vertices, 0..1);
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target.color,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &target.staging,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(target.row), rows_per_image: Some(height) },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);
        let slice = target.staging.slice(..);
        let (tx, rx) = channel();
        slice.map_async(wgpu::MapMode::Read, move |mapped| {
            tx.send(mapped.is_ok()).ok();
        });
        self.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
        if rx.try_recv() != Ok(true) || self.broken.load(Ordering::Relaxed) {
            return Err("readback failed".into());
        }
        let mut rgba = vec![0u8; w * h * 4];
        {
            let mapped = slice.get_mapped_range().map_err(|e| e.to_string())?;
            for (dst, src) in rgba.chunks_exact_mut(w * 4).zip(mapped.chunks_exact(target.row as usize)) {
                dst.copy_from_slice(&src[..w * 4]);
            }
        }
        target.staging.unmap();
        Ok(rgba)
    }

    /// Uploads `mesh`'s interleaved vertices unless they are already on the GPU, staging at most
    /// [`UPLOAD_TRIS`] triangles at a time.
    fn upload_mesh(&mut self, mesh: &Arc<Mesh>) {
        // A dead weak's `as_ptr` still names the freed allocation, which a later mesh can reuse,
        // so identity only counts while the referent is alive.
        if self.mesh.as_ref().is_some_and(|m| m.mesh.upgrade().is_some_and(|old| Arc::ptr_eq(&old, mesh))) {
            return;
        }
        // Free the previous mesh's buffer before allocating the next one.
        self.mesh = None;
        let faces = mesh.faces();
        let tris = faces.len();
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("stl-preview-vertices"),
            size: (tris as u64 * 3 * VERTEX_BYTES).max(VERTEX_BYTES),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut chunk: Vec<u8> = Vec::with_capacity(tris.min(UPLOAD_TRIS) * 3 * VERTEX_BYTES as usize);
        let mut offset = 0u64;
        for (i, (corners, normal)) in faces.enumerate() {
            for corner in corners {
                for v in corner.iter().chain(normal.iter()) {
                    chunk.extend_from_slice(&v.to_le_bytes());
                }
            }
            if (i + 1) % UPLOAD_TRIS == 0 || i + 1 == tris {
                self.queue.write_buffer(&buffer, offset, &chunk);
                offset += chunk.len() as u64;
                chunk.clear();
            }
        }
        self.mesh = Some(MeshBuffer { mesh: Arc::downgrade(mesh), buffer, vertices: (tris * 3) as u32 });
    }

    /// Makes the targets match `size`, rebuilding them only when it changed.
    fn ensure_target(&mut self, size: [u32; 2]) {
        if self.target.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        self.target = None;
        let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
        let texture = |label, format, usage| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let color = texture(
            "stl-preview-color",
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let depth = texture("stl-preview-depth", wgpu::TextureFormat::Depth32Float, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let row = (size[0] * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("stl-preview-readback"),
            size: u64::from(row) * u64::from(size[1]),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let color_view = color.create_view(&Default::default());
        let depth_view = depth.create_view(&Default::default());
        self.target = Some(Target { size, color, color_view, depth_view, staging, row });
    }
}

/// The uniforms for one frame, or `None` when the model has no visible extent: the rotation's
/// sines and cosines, the camera distance and the screen fit (the CPU renderer's first pass,
/// corner for corner), and the frame size with the depth range mapped onto `0..1`.
fn framing(mesh: &Mesh, yaw: f32, pitch: f32, w: f32, h: f32) -> Option<[f32; 12]> {
    let (sin_yaw, cos_yaw) = yaw.sin_cos();
    let (sin_pitch, cos_pitch) = pitch.sin_cos();
    let radius = mesh.radius();
    let dist = radius * 2.8 + 1e-3;
    let margin = 0.06 * w.min(h);
    let (mut bx0, mut bx1, mut by0, mut by1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for (corners, _) in mesh.faces() {
        for p in corners {
            let r = stl::rotate(p, sin_yaw, cos_yaw, sin_pitch, cos_pitch);
            let inv = 1.0 / (dist + r[2]);
            let (sx, sy) = (r[0] * inv, -r[1] * inv);
            bx0 = bx0.min(sx);
            bx1 = bx1.max(sx);
            by0 = by0.min(sy);
            by1 = by1.max(sy);
        }
    }
    let (bw, bh) = (bx1 - bx0, by1 - by0);
    if !bw.is_finite() || !bh.is_finite() || bw <= 1e-9 || bh <= 1e-9 {
        return None;
    }
    let fit = ((w - 2.0 * margin).max(1.0) / bw).min((h - 2.0 * margin).max(1.0) / bh);
    let ox = (w - bw * fit) / 2.0 - bx0 * fit;
    let oy = (h - bh * fit) / 2.0 - by0 * fit;
    // Every corner sits within `radius` of the origin, so depth spans `dist ± radius`; a hair of
    // slack keeps the extremes off the clip planes.
    let near = dist - radius * 1.01;
    let inv_range = 1.0 / (radius * 2.02);
    Some([sin_yaw, cos_yaw, sin_pitch, cos_pitch, dist, fit, ox, oy, w, h, near, inv_range])
}

/// The WGSL program, with the lighting constants spliced in from [`crate::stl`] so the two
/// renderers can't drift. Depth is linear in screen space (`w = 1`), as the CPU z-buffer
/// interpolates it; shading is per face, computed once per corner from the face normal.
fn shader_source() -> String {
    let v = |c: [f32; 3]| format!("vec3<f32>({:?}, {:?}, {:?})", c[0], c[1], c[2]);
    format!(
        r"
struct U {{ rot: vec4<f32>, view: vec4<f32>, size: vec4<f32> }}
@group(0) @binding(0) var<uniform> u: U;
struct Out {{ @builtin(position) pos: vec4<f32>, @location(0) @interpolate(flat) color: vec4<f32> }}

fn turn(v: vec3<f32>) -> vec3<f32> {{
    let x1 = v.x * u.rot.y + v.z * u.rot.x;
    let z1 = -v.x * u.rot.x + v.z * u.rot.y;
    return vec3<f32>(x1, v.y * u.rot.w - z1 * u.rot.z, v.y * u.rot.z + z1 * u.rot.w);
}}

@vertex
fn vs(@location(0) p: vec3<f32>, @location(1) n: vec3<f32>) -> Out {{
    let r = turn(p);
    let depth = u.view.x + r.z;
    let px = r.x / depth * u.view.y + u.view.z;
    let py = -r.y / depth * u.view.y + u.view.w;
    let rn = turn(n);
    let light = {ambient:?} + {key_strength:?} * max(dot(rn, {key}), 0.0) + {fill_strength:?} * max(dot(rn, {fill}), 0.0);
    var o: Out;
    o.pos = vec4<f32>(px / u.size.x * 2.0 - 1.0, 1.0 - py / u.size.y * 2.0, (depth - u.size.z) * u.size.w, 1.0);
    o.color = vec4<f32>(clamp({base} * light, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    return o;
}}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {{
    return i.color;
}}
",
        ambient = stl::AMBIENT,
        key_strength = stl::KEY_STRENGTH,
        fill_strength = stl::FILL_STRENGTH,
        key = v(stl::KEY_LIGHT),
        fill = v(stl::FILL_LIGHT),
        base = v(stl::BASE_COLOR),
    )
}
