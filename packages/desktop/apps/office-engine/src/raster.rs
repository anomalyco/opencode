//! Headless Vello rasterizer: renders a `vello::Scene` at the requested device-pixel dimensions
//! into `Rgba8Unorm` and either exports a lossless same-adapter shared BGRA8 GPU frame (`d3d_lane`
//! on Windows when negotiated) or reads tightly packed `Rgba8Unorm` bytes back over stdio.
//!
//! Lazily initializes `wgpu` on the first render or GPU lane negotiation so `--version` and
//! document parsing never touch a GPU driver. Tries hardware adapter + device + Vello renderer
//! first, then falls back cleanly to a software adapter (`WARP` / `llvmpipe`) and `use_cpu: true`
//! compute paths. Wraps every job in `catch_unwind` and resets the GPU device (notifying the host
//! with `GpuLaneStatus::FallbackBytes` if a shared lane was active) on panics or uncaptured errors.

use std::num::NonZeroUsize;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use office_protocol::{
    GpuFrame, GpuLaneOffer, GpuLaneStatus, GridMeta, HyperlinkRegion, Response,
};
#[cfg(windows)]
use office_protocol::{AdapterLuid, MAX_GPU_POOL_SLOTS};
#[cfg(target_os = "macos")]
use office_protocol::MACOS_GPU_POOL_SLOTS;
#[cfg(any(windows, target_os = "macos"))]
use office_protocol::MAX_GPU_POOL_BYTES;
use vello::kurbo::Affine;
use vello::peniko::Color;
use vello::{AaConfig, AaSupport, RenderParams, Renderer, RendererOptions, Scene, wgpu};

use crate::d3d_lane::{self, ExportOutcome, GpuLane, SlotCredits};

const MAX_PIXELS: f64 = 4096.0 * 4096.0;
/// Idle interval after which unreferenced shared slots, scratch buffers, and cached scenes are trimmed.
pub(crate) const IDLE_TRIM_AFTER: Duration = Duration::from_secs(30);

pub enum RasterJob {
    /// Lazily initializes `wgpu` + Vello shaders ahead of the first frame while a document parses.
    Warmup,
    /// Opt-in host request to bind the shared GPU frame lane to an exact adapter LUID and epoch.
    ConfigureGpuLane(GpuLaneOffer),
    /// Host instruction to tear down the shared GPU frame lane for `epoch` and return to bytes.
    DisableGpuLane { epoch: u64, reason: String },
    /// Reclaims idle shared pool slots and staging buffer (plus render target and scaled scene when `drop_scratch`).
    TrimIdlePool { drop_scratch: bool },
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

enum RenderedFrame {
    Bytes { width: u32, height: u32, rgba: Vec<u8> },
    Gpu(GpuFrame),
}

pub fn start(out: Sender<(Response, Vec<u8>)>, credits: Arc<SlotCredits>) -> Option<Sender<RasterJob>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("office-raster".into())
        .spawn(move || run(&rx, &out, &credits))
        .ok()?;
    Some(tx)
}

fn run(jobs: &Receiver<RasterJob>, out: &Sender<(Response, Vec<u8>)>, credits: &Arc<SlotCredits>) {
    let mut gpu: Option<Gpu> = None;
    let mut highest_epoch = 0u64;
    loop {
        let first = if gpu.as_ref().is_some_and(Gpu::has_reclaimable_memory) {
            match jobs.recv_timeout(IDLE_TRIM_AFTER) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => {
                    trim_gpu_idle(&mut gpu, out, true);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match jobs.recv() {
                Ok(job) => job,
                Err(_) => break,
            }
        };
        let mut batch = vec![first];
        batch.extend(jobs.try_iter());
        let batch = coalesce(batch);
        for job in batch {
            // Reset device if a previous uncaptured GPU error was recorded.
            if gpu.as_ref().is_some_and(Gpu::is_faulted) {
                drop_gpu_with_fallback(&mut gpu, out, "GPU device reported uncaptured error");
            }

            match job {
                RasterJob::ConfigureGpuLane(offer) => {
                    if !configure_gpu_lane(offer, &mut gpu, &mut highest_epoch, credits, out) {
                        return;
                    }
                    continue;
                }
                RasterJob::DisableGpuLane { epoch, reason } => {
                    credits.disable_epoch(epoch);
                    if let Some(g) = gpu.as_mut()
                        && g.lane.as_ref().is_some_and(|l| l.epoch() == epoch)
                    {
                        g.lane = None;
                        let resp = Response::GpuLane {
                            status: GpuLaneStatus::FallbackBytes { epoch, reason },
                        };
                        if out.send((resp, Vec::new())).is_err() {
                            return;
                        }
                    }
                    continue;
                }
                RasterJob::TrimIdlePool { drop_scratch } => {
                    trim_gpu_idle(&mut gpu, out, drop_scratch);
                    continue;
                }
                RasterJob::Warmup => {
                    if gpu.is_none()
                        && let Ok(g) = catch_job(Gpu::init_default)
                    {
                        gpu = Some(g);
                    }
                    continue;
                }
                RasterJob::Page { doc_id, page, ticket, scene, css_width, css_height, pixel_width, pixel_height } => {
                    let reply = match render_with_recovery(&mut gpu, &scene, css_width, css_height, pixel_width, pixel_height, out) {
                        Ok(RenderedFrame::Bytes { width, height, rgba }) => (
                            Response::Page { doc_id, page, ticket, css_width, css_height, pixel_width: width, pixel_height: height },
                            rgba,
                        ),
                        Ok(RenderedFrame::Gpu(frame)) => (
                            Response::PageGpu { doc_id, page, ticket, css_width, css_height, frame },
                            Vec::new(),
                        ),
                        Err(error) => (Response::PageFailed { doc_id, page, ticket, error }, Vec::new()),
                    };
                    if out.send(reply).is_err() {
                        return;
                    }
                }
                RasterJob::Frame { doc_id, sheet, ticket, scene, css_width, css_height, pixel_width, pixel_height, grid, links, viewport } => {
                    let reply = match render_with_recovery(&mut gpu, &scene, css_width, css_height, pixel_width, pixel_height, out) {
                        Ok(RenderedFrame::Bytes { width, height, rgba }) => (
                            Response::Frame {
                                doc_id,
                                sheet,
                                ticket,
                                css_width,
                                css_height,
                                pixel_width: width,
                                pixel_height: height,
                                grid,
                                links,
                                viewport,
                            },
                            rgba,
                        ),
                        Ok(RenderedFrame::Gpu(frame)) => (
                            Response::FrameGpu {
                                doc_id,
                                sheet,
                                ticket,
                                css_width,
                                css_height,
                                grid,
                                links,
                                viewport,
                                frame,
                            },
                            Vec::new(),
                        ),
                        Err(error) => (Response::FrameFailed { doc_id, sheet, ticket, error }, Vec::new()),
                    };
                    if out.send(reply).is_err() {
                        return;
                    }
                }
            }
        }
    }
}

fn render_with_recovery(
    gpu: &mut Option<Gpu>,
    scene: &Scene,
    css_width: f64,
    css_height: f64,
    pixel_width: u32,
    pixel_height: u32,
    out: &Sender<(Response, Vec<u8>)>,
) -> Result<RenderedFrame, String> {
    if gpu.is_none() {
        *gpu = Some(catch_job(Gpu::init_default)?);
    }
    let Some(g) = gpu.as_mut() else {
        return Err("GPU renderer unavailable".to_owned());
    };
    let had_lane = g.lane.is_some();
    match catch_job(|| g.render(scene, css_width, css_height, pixel_width, pixel_height, out)) {
        Ok(frame) => Ok(frame),
        Err(error) => {
            drop_gpu_with_fallback(gpu, out, &error);
            if !had_lane {
                return Err(error);
            }
            // If an active GPU lane faulted or lost its device mid-frame, retry once on a clean
            // byte-pipe device so the requested page/sheet still lands seamlessly.
            let mut fresh = catch_job(Gpu::init_default)?;
            let retried = catch_job(|| fresh.render(scene, css_width, css_height, pixel_width, pixel_height, out));
            match retried {
                Ok(frame) => {
                    *gpu = Some(fresh);
                    Ok(frame)
                }
                Err(retry_err) => Err(retry_err),
            }
        }
    }
}

fn trim_gpu_idle(gpu: &mut Option<Gpu>, out: &Sender<(Response, Vec<u8>)>, drop_scratch: bool) {
    let Some(g) = gpu.as_mut() else { return };
    g.staging = None;
    if drop_scratch {
        g.target = None;
        g.scaled = Scene::new();
    }
    g.device.poll(wgpu::PollType::Poll).ok();
    if let Some(lane) = g.lane.as_mut()
        && let Err((reason, device_lost)) = lane.trim_idle_slots(out)
    {
        let epoch = lane.epoch();
        g.lane = None;
        let _ = send_fallback(out, epoch, reason);
        if device_lost || g.is_faulted() {
            *gpu = None;
        }
    }
}

fn drop_gpu_with_fallback(gpu: &mut Option<Gpu>, out: &Sender<(Response, Vec<u8>)>, reason: &str) {
    if let Some(mut old) = gpu.take()
        && let Some(lane) = old.lane.take()
    {
        let resp = Response::GpuLane {
            status: GpuLaneStatus::FallbackBytes { epoch: lane.epoch(), reason: reason.to_owned() },
        };
        out.send((resp, Vec::new())).ok();
    }
}

fn send_fallback(out: &Sender<(Response, Vec<u8>)>, epoch: u64, reason: impl Into<String>) -> bool {
    out.send((
        Response::GpuLane { status: GpuLaneStatus::FallbackBytes { epoch, reason: reason.into() } },
        Vec::new(),
    ))
    .is_ok()
}

fn configure_gpu_lane(
    offer: GpuLaneOffer,
    gpu: &mut Option<Gpu>,
    highest_epoch: &mut u64,
    credits: &Arc<SlotCredits>,
    out: &Sender<(Response, Vec<u8>)>,
) -> bool {
    if offer.epoch <= *highest_epoch {
        return send_fallback(out, offer.epoch, "stale GPU lane epoch");
    }
    *highest_epoch = offer.epoch;
    if let Some(g) = gpu.as_mut() {
        g.lane = None;
    }
    if let Err(reason) = d3d_lane::validate_offer(&offer) {
        return send_fallback(out, offer.epoch, reason);
    }
    if d3d_lane::gpu_lane_disabled_env() {
        return send_fallback(out, offer.epoch, "GPU frame lane disabled by environment");
    }
    credits.reset_epoch(offer.epoch);

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        send_fallback(out, offer.epoch, "shared GPU frame lane is not supported on this platform")
    }

    #[cfg(target_os = "macos")]
    {
        if credits.is_epoch_disabled(offer.epoch) {
            return send_fallback(out, offer.epoch, "GPU frame lane already disabled for epoch");
        }
        let reuse = gpu
            .as_ref()
            .is_some_and(|g| !g.is_faulted() && d3d_lane::is_metal_device(&g.device));
        if !reuse {
            match catch_job(Gpu::init_metal_hardware) {
                Ok(matched) => *gpu = Some(matched),
                Err(reason) => return send_fallback(out, offer.epoch, reason),
            }
        }
        let Some(g) = gpu.as_mut() else {
            return send_fallback(out, offer.epoch, "Metal GPU device unavailable");
        };
        let status = match catch_job(|| GpuLane::new(&g.device, offer.clone(), Arc::clone(credits))) {
            Ok(lane) if !g.is_faulted() => {
                g.lane = Some(lane);
                GpuLaneStatus::Active {
                    epoch: offer.epoch,
                    transport: offer.transport,
                    adapter_luid: offer.adapter_luid,
                    format: offer.format,
                    color_space: offer.color_space,
                    alpha: offer.alpha,
                    max_slots: offer.max_slots.min(MACOS_GPU_POOL_SLOTS),
                    max_pool_bytes: offer.max_pool_bytes.min(MAX_GPU_POOL_BYTES),
                }
            }
            Ok(_) => {
                *gpu = None;
                GpuLaneStatus::FallbackBytes {
                    epoch: offer.epoch,
                    reason: "Metal GPU device faulted during IOSurface lane init".to_owned(),
                }
            }
            Err(reason) => GpuLaneStatus::FallbackBytes { epoch: offer.epoch, reason },
        };
        out.send((Response::GpuLane { status }, Vec::new())).is_ok()
    }

    #[cfg(windows)]
    {
        if credits.is_epoch_disabled(offer.epoch) {
            return send_fallback(out, offer.epoch, "GPU frame lane already disabled for epoch");
        }
        let reuse = gpu.as_ref().is_some_and(|g| {
            !g.is_faulted() && d3d_lane::device_adapter_luid(&g.device) == Some(offer.adapter_luid)
        });
        if !reuse {
            match catch_job(|| Gpu::init_on_dx12_luid(offer.adapter_luid)) {
                Ok(matched) => *gpu = Some(matched),
                Err(reason) => return send_fallback(out, offer.epoch, reason),
            }
        }
        let Some(g) = gpu.as_mut() else {
            return send_fallback(out, offer.epoch, "GPU device unavailable after LUID match");
        };
        let status = match catch_job(|| GpuLane::new(&g.device, &g.queue, offer.clone(), Arc::clone(credits))) {
            Ok(lane) if !g.is_faulted() => {
                g.lane = Some(lane);
                GpuLaneStatus::Active {
                    epoch: offer.epoch,
                    transport: offer.transport,
                    adapter_luid: offer.adapter_luid,
                    format: offer.format,
                    color_space: offer.color_space,
                    alpha: offer.alpha,
                    max_slots: offer.max_slots.min(MAX_GPU_POOL_SLOTS),
                    max_pool_bytes: offer.max_pool_bytes.min(MAX_GPU_POOL_BYTES),
                }
            }
            Ok(_) => {
                *gpu = None;
                GpuLaneStatus::FallbackBytes {
                    epoch: offer.epoch,
                    reason: "GPU device faulted during shared lane init".to_owned(),
                }
            }
            Err(reason) => GpuLaneStatus::FallbackBytes { epoch: offer.epoch, reason },
        };
        out.send((Response::GpuLane { status }, Vec::new())).is_ok()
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
    let has_render = batch
        .iter()
        .any(|j| matches!(j, RasterJob::Page { .. } | RasterJob::Frame { .. } | RasterJob::ConfigureGpuLane(_)));
    for i in 0..batch.len() {
        let superseded = match &batch[i] {
            RasterJob::Warmup => has_render || i + 1 < batch.len(),
            // Never drop control messages so every ConfigureGpuLane / DisableGpuLane stays ordered.
            RasterJob::ConfigureGpuLane(_) | RasterJob::DisableGpuLane { .. } => false,
            RasterJob::TrimIdlePool { drop_scratch } => batch[i + 1..].iter().any(|later| {
                matches!(later, RasterJob::TrimIdlePool { drop_scratch: later_drop } if *later_drop || !*drop_scratch)
            }),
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
    lane: Option<GpuLane>,
    scaled: Scene,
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

    fn has_reclaimable_memory(&self) -> bool {
        self.staging.is_some()
            || self.target.is_some()
            || self.lane.as_ref().is_some_and(GpuLane::has_allocated_slots)
    }

    fn init_from_adapter(adapter: &wgpu::Adapter, force_cpu: bool, label: &str) -> Result<Self, String> {
        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("office-engine"),
            required_features: wgpu::Features::empty(),
            required_limits: limits,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| format!("could not create GPU device ({label}): {e}"))?;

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
        }
        .map_err(|e| format!("could not initialize Vello renderer ({label}): {e}"))?;

        if faulted.load(Ordering::Acquire) {
            return Err(format!("GPU device reported uncaptured error during init ({label})"));
        }
        Ok(Self { device, queue, renderer, faulted, target: None, staging: None, lane: None, scaled: Scene::new() })
    }

    fn init_default() -> Result<Self, String> {
        let instance = wgpu::Instance::default();
        let force_cpu = d3d_lane::force_cpu_env();
        let mut last_err = "no compatible GPU or software rasterizer adapter was found".to_owned();

        // Try hardware adapter first, then software fallback adapter (WARP / llvmpipe).
        for fallback in [false, true] {
            let Some(adapter) = pollster::block_on(request_adapter(&instance, fallback)) else {
                continue;
            };
            let tag = if fallback { "fallback=true" } else { "fallback=false" };
            match Self::init_from_adapter(&adapter, force_cpu, tag) {
                Ok(gpu) => return Ok(gpu),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    #[cfg(target_os = "macos")]
    fn init_metal_hardware() -> Result<Self, String> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(request_adapter(&instance, false))
            .ok_or_else(|| "no hardware Metal adapter found for IOSurface lane".to_owned())?;
        if adapter.get_info().backend != wgpu::Backend::Metal {
            return Err("hardware adapter is not backed by Metal".to_owned());
        }
        let gpu = Self::init_from_adapter(&adapter, false, "metal-iosurface")?;
        if !d3d_lane::is_metal_device(&gpu.device) {
            return Err("created adapter device is not backed by Metal".to_owned());
        }
        Ok(gpu)
    }

    #[cfg(windows)]
    fn init_on_dx12_luid(target: AdapterLuid) -> Result<Self, String> {
        let instance = wgpu::Instance::default();
        let adapter = d3d_lane::find_dx12_adapter_by_luid(&instance, target).ok_or_else(|| {
            format!(
                "no DX12 adapter matched host LUID ({:#x}, {:#x})",
                target.high, target.low
            )
        })?;
        let gpu = Self::init_from_adapter(&adapter, false, "dx12-luid")?;
        let actual = d3d_lane::device_adapter_luid(&gpu.device);
        if actual != Some(target) {
            return Err(format!(
                "created DX12 device LUID {actual:?} did not match requested host LUID {target:?}"
            ));
        }
        Ok(gpu)
    }

    fn render(
        &mut self,
        page_scene: &Scene,
        css_width: f64,
        css_height: f64,
        req_w: u32,
        req_h: u32,
        out: &Sender<(Response, Vec<u8>)>,
    ) -> Result<RenderedFrame, String> {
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
                usage: wgpu::TextureUsages::STORAGE_BINDING
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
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
        self.scaled.reset();
        let transform = Affine::scale_non_uniform(f64::from(width) / css_w, f64::from(height) / css_h);
        self.scaled.append(page_scene, Some(transform));

        let params = RenderParams {
            base_color: Color::TRANSPARENT,
            width,
            height,
            antialiasing_method: AaConfig::Area,
        };
        let render_result = self
            .renderer
            .render_to_texture(&self.device, &self.queue, &self.scaled, &target.view, &params);
        // Drop cloned image/font handles right after submit while keeping scratch Vec capacities warm.
        self.scaled.reset();
        render_result.map_err(|e| format!("vello render failed: {e}"))?;

        if let Some(lane) = self.lane.as_mut() {
            match lane.export(&self.device, &self.queue, &target.view, width, height, out) {
                ExportOutcome::Published(frame) => {
                    if self.is_faulted() {
                        return Err("GPU device encountered an uncaptured error".to_owned());
                    }
                    return Ok(RenderedFrame::Gpu(frame));
                }
                ExportOutcome::FallbackOnce => {}
                ExportOutcome::LaneLost { epoch, reason, device_lost } => {
                    // Dropping `lane` retires any timed-out ready fence behind a trailing wgpu submit.
                    self.lane = None;
                    let _ = send_fallback(out, epoch, reason.clone());
                    if device_lost || self.is_faulted() {
                        return Err(reason);
                    }
                }
            }
        }

        let rgba = self.readback_rgba(width, height)?;
        Ok(RenderedFrame::Bytes { width, height, rgba })
    }

    fn readback_rgba(&mut self, width: u32, height: u32) -> Result<Vec<u8>, String> {
        let Some(target) = self.target.as_ref() else {
            return Err("render target unavailable".to_owned());
        };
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
        Ok(rgba)
    }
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