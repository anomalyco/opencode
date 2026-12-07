//! Headless Vello rasterizer: renders a `vello::Scene` at the requested device-pixel dimensions
//! into tightly packed `Rgba8Unorm` pixels ready for upload on the host GPU.
//!
//! Lazily initializes `wgpu` on the first render so `--version` and document parsing never touch a
//! GPU driver. Tries hardware adapter + device + Vello renderer first, then falls back cleanly to
//! a software adapter (`WARP` / `llvmpipe`) and `use_cpu: true` compute paths. Wraps every job
//! in `catch_unwind` and resets the GPU device on panics or uncaptured GPU errors.

use std::num::NonZeroUsize;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use office_protocol::{GridMeta, HyperlinkRegion, Response};
use vello::kurbo::Affine;
use vello::peniko::Color;
use vello::{AaConfig, AaSupport, RenderParams, Renderer, RendererOptions, Scene, wgpu};

const MAX_PIXELS: f64 = 4096.0 * 4096.0;

pub enum RasterJob {
    /// Lazily initializes `wgpu` + Vello shaders ahead of the first frame while a document parses.
    Warmup,
    Page {
        doc_id: u64,
        page: usize,
        ticket: u64,
        scene: Arc<Scene>,
        css_width: f64,
        css_height: f64,
        pixel_width: u32,
        pixel_height: u32,
    },
    Frame {
        doc_id: u64,
        sheet: usize,
        ticket: u64,
        scene: Arc<Scene>,
        css_width: f64,
        css_height: f64,
        pixel_width: u32,
        pixel_height: u32,
        grid: GridMeta,
        links: Vec<HyperlinkRegion>,
        viewport: [f64; 4],
    },
}

pub fn start(out: Sender<(Response, Vec<u8>)>) -> Option<Sender<RasterJob>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("office-raster".into())
        .spawn(move || run(&rx, &out))
        .ok()?;
    Some(tx)
}

fn run(jobs: &Receiver<RasterJob>, out: &Sender<(Response, Vec<u8>)>) {
    let mut gpu: Option<Gpu> = None;
    while let Ok(first) = jobs.recv() {
        let mut batch = vec![first];
        batch.extend(jobs.try_iter());
        let batch = coalesce(batch);
        for job in batch {
            // Reset device if a previous uncaptured GPU error was recorded.
            if gpu.as_ref().is_some_and(Gpu::is_faulted) {
                gpu = None;
            }
            let init_err = if gpu.is_none() {
                match catch_job(Gpu::init) {
                    Ok(g) => {
                        gpu = Some(g);
                        None
                    }
                    Err(e) => Some(e),
                }
            } else {
                None
            };

            match job {
                RasterJob::Warmup => continue,
                RasterJob::Page { doc_id, page, ticket, scene, css_width, css_height, pixel_width, pixel_height } => {
                    let reply = if let Some(reason) = init_err {
                        (Response::PageFailed { doc_id, page, ticket, error: reason }, Vec::new())
                    } else if let Some(g) = gpu.as_mut() {
                        match catch_job(|| g.render(&scene, css_width, css_height, pixel_width, pixel_height)) {
                            Ok((w, h, rgba)) => (
                                Response::Page { doc_id, page, ticket, css_width, css_height, pixel_width: w, pixel_height: h },
                                rgba,
                            ),
                            Err(error) => {
                                gpu = None;
                                (Response::PageFailed { doc_id, page, ticket, error }, Vec::new())
                            }
                        }
                    } else {
                        (Response::PageFailed { doc_id, page, ticket, error: "GPU renderer unavailable".to_owned() }, Vec::new())
                    };
                    if out.send(reply).is_err() {
                        return;
                    }
                }
                RasterJob::Frame { doc_id, sheet, ticket, scene, css_width, css_height, pixel_width, pixel_height, grid, links, viewport } => {
                    let reply = if let Some(reason) = init_err {
                        (Response::FrameFailed { doc_id, sheet, ticket, error: reason }, Vec::new())
                    } else if let Some(g) = gpu.as_mut() {
                        match catch_job(|| g.render(&scene, css_width, css_height, pixel_width, pixel_height)) {
                            Ok((w, h, rgba)) => (
                                Response::Frame {
                                    doc_id,
                                    sheet,
                                    ticket,
                                    css_width,
                                    css_height,
                                    pixel_width: w,
                                    pixel_height: h,
                                    grid,
                                    links,
                                    viewport,
                                },
                                rgba,
                            ),
                            Err(error) => {
                                gpu = None;
                                (Response::FrameFailed { doc_id, sheet, ticket, error }, Vec::new())
                            }
                        }
                    } else {
                        (Response::FrameFailed { doc_id, sheet, ticket, error: "GPU renderer unavailable".to_owned() }, Vec::new())
                    };
                    if out.send(reply).is_err() {
                        return;
                    }
                }
            }
        }
    }
}

fn catch_job<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|p| Err(panic_message(p)))
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        format!("rasterizer panicked: {s}")
    } else if let Some(s) = payload.downcast_ref::<String>() {
        format!("rasterizer panicked: {s}")
    } else {
        "rasterizer panicked".to_owned()
    }
}

fn coalesce(batch: Vec<RasterJob>) -> Vec<RasterJob> {
    if batch.len() <= 1 {
        return batch;
    }
    let mut keep = vec![true; batch.len()];
    let has_render = batch.iter().any(|j| !matches!(j, RasterJob::Warmup));
    for i in 0..batch.len() {
        let superseded = match &batch[i] {
            RasterJob::Warmup => has_render || i + 1 < batch.len(),
            job => batch[i + 1..].iter().any(|later| match (job, later) {
                (RasterJob::Page { doc_id: d1, page: p1, .. }, RasterJob::Page { doc_id: d2, page: p2, .. }) => d1 == d2 && p1 == p2,
                (RasterJob::Frame { doc_id: d1, .. }, RasterJob::Frame { doc_id: d2, .. }) => d1 == d2,
                _ => false,
            }),
        };
        if superseded {
            keep[i] = false;
        }
    }
    batch.into_iter().zip(keep).filter_map(|(job, k)| k.then_some(job)).collect()
}

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Renderer,
    faulted: Arc<AtomicBool>,
    target: Option<Target>,
    staging: Option<Staging>,
}

struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    size: [u32; 2],
}

struct Staging {
    buffer: wgpu::Buffer,
    size: u64,
}

/// Ensures `staging.buffer.unmap()` always runs once `map_async` succeeded.
struct UnmapGuard<'a>(&'a wgpu::Buffer);

impl Drop for UnmapGuard<'_> {
    fn drop(&mut self) {
        self.0.unmap();
    }
}

impl Gpu {
    fn is_faulted(&self) -> bool {
        self.faulted.load(Ordering::Acquire)
    }

    fn init() -> Result<Self, String> {
        let instance = wgpu::Instance::default();
        let force_cpu = force_cpu_env();
        let mut last_err = "no compatible GPU or software rasterizer adapter was found".to_owned();

        // Try hardware adapter first, then software fallback adapter (WARP / llvmpipe).
        for fallback in [false, true] {
            let Some(adapter) = pollster::block_on(request_adapter(&instance, fallback)) else {
                continue;
            };
            let limits = adapter.limits();
            let (device, queue) = match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("office-engine"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                trace: wgpu::Trace::Off,
            })) {
                Ok(pair) => pair,
                Err(e) => {
                    last_err = format!("could not create GPU device (fallback={fallback}): {e}");
                    continue;
                }
            };

            let faulted = Arc::new(AtomicBool::new(false));
            let err_flag = faulted.clone();
            device.on_uncaptured_error(Arc::new(move |err| {
                eprintln!("opencode-office-engine: uncaptured GPU error: {err}");
                err_flag.store(true, Ordering::Release);
            }));

            let init_threads = if cfg!(target_os = "macos") {
                NonZeroUsize::new(1)
            } else {
                std::thread::available_parallelism()
                    .ok()
                    .and_then(|n| NonZeroUsize::new(n.get().clamp(2, 8)))
                    .or_else(|| NonZeroUsize::new(2))
            };
            let make_renderer = |use_cpu: bool| {
                Renderer::new(
                    &device,
                    RendererOptions {
                        use_cpu,
                        antialiasing_support: AaSupport::area_only(),
                        num_init_threads: init_threads,
                        pipeline_cache: None,
                    },
                )
                .map_err(|e| e.to_string())
            };
            let renderer = if force_cpu {
                make_renderer(true)
            } else {
                make_renderer(false).or_else(|_| make_renderer(true))
            };
            match renderer {
                Ok(renderer) if !faulted.load(Ordering::Acquire) => {
                    return Ok(Self { device, queue, renderer, faulted, target: None, staging: None });
                }
                Ok(_) => {
                    last_err = format!("GPU device reported uncaptured error during init (fallback={fallback})");
                }
                Err(e) => {
                    last_err = format!("could not initialize Vello renderer (fallback={fallback}): {e}");
                }
            }
        }
        Err(last_err)
    }

    fn render(&mut self, page_scene: &Scene, css_width: f64, css_height: f64, req_w: u32, req_h: u32) -> Result<(u32, u32, Vec<u8>), String> {
        let max_dim = f64::from(self.device.limits().max_texture_dimension_2d);
        let (w, h) = (f64::from(req_w.max(1)), f64::from(req_h.max(1)));
        let fit = (MAX_PIXELS / (w * h)).sqrt().min(max_dim / w.max(h)).min(1.0);
        let width = (w * fit).round().max(1.0) as u32;
        let height = (h * fit).round().max(1.0) as u32;

        if !self.target.as_ref().is_some_and(|t| t.size == [width, height]) {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("office-engine-target"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.target = Some(Target { texture, view, size: [width, height] });
        }

        let Some(target) = self.target.as_ref() else {
            return Err("render target unavailable".to_owned());
        };

        let css_w = if css_width.is_finite() && css_width > 0.0 { css_width } else { 1.0 };
        let css_h = if css_height.is_finite() && css_height > 0.0 { css_height } else { 1.0 };
        let mut scaled = Scene::new();
        let transform = Affine::scale_non_uniform(f64::from(width) / css_w, f64::from(height) / css_h);
        scaled.append(page_scene, Some(transform));

        let params = RenderParams {
            base_color: Color::TRANSPARENT,
            width,
            height,
            antialiasing_method: AaConfig::Area,
        };
        self.renderer
            .render_to_texture(&self.device, &self.queue, &scaled, &target.view, &params)
            .map_err(|e| format!("vello render failed: {e}"))?;

        let unpadded_row = width.checked_mul(4).ok_or_else(|| "bitmap row overflow".to_owned())?;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_row = unpadded_row.div_ceil(align) * align;
        let total_bytes = u64::from(padded_row) * u64::from(height);

        if !self.staging.as_ref().is_some_and(|s| s.size >= total_bytes) {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("office-engine-readback"),
                size: total_bytes,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            self.staging = Some(Staging { buffer, size: total_bytes });
        }
        let Some(staging) = self.staging.as_ref() else {
            return Err("readback buffer unavailable".to_owned());
        };

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("office-engine-copy") });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.queue.submit(Some(encoder.finish()));

        let slice = staging.buffer.slice(0..total_bytes);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            tx.send(res).ok();
        });
        self.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| format!("GPU poll failed: {e}"))?;
        rx.recv()
            .map_err(|_| "GPU readback channel closed".to_owned())?
            .map_err(|e| format!("GPU buffer map failed: {e}"))?;

        let _unmap = UnmapGuard(&staging.buffer);
        let mapped = slice.get_mapped_range().map_err(|e| format!("GPU mapped range failed: {e}"))?;
        let byte_count = (unpadded_row as usize).checked_mul(height as usize).ok_or_else(|| "bitmap size overflow".to_owned())?;
        let rgba = if padded_row == unpadded_row {
            mapped[..byte_count].to_vec()
        } else {
            let mut rgba = Vec::with_capacity(byte_count);
            for row in 0..height as usize {
                let start = row * padded_row as usize;
                rgba.extend_from_slice(&mapped[start..start + unpadded_row as usize]);
            }
            rgba
        };
        drop(mapped);
        drop(_unmap);
        if self.is_faulted() {
            return Err("GPU device encountered an uncaptured error".to_owned());
        }
        Ok((width, height, rgba))
    }
}

#[allow(clippy::disallowed_methods)]
fn force_cpu_env() -> bool {
    std::env::var("OPENCODE_OFFICE_USE_CPU").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

async fn request_adapter(instance: &wgpu::Instance, fallback: bool) -> Option<wgpu::Adapter> {
    // Respect `WGPU_POWER_PREF` when set. On Windows default to `None` so DXGI picks the primary
    // display adapter instead of forcing a small iGPU over a discrete GPU (e.g. Arc B50); keep
    // `LowPower` on macOS/Linux so wgpu-core still sorts hardware adapters ahead of `llvmpipe`.
    let default = if cfg!(windows) { wgpu::PowerPreference::None } else { wgpu::PowerPreference::LowPower };
    let power_preference = wgpu::PowerPreference::from_env().unwrap_or(default);
    instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference,
            force_fallback_adapter: fallback,
            compatible_surface: None,
            ..Default::default()
        })
        .await
        .ok()
}
