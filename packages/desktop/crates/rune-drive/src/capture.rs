//! `ui.captureImage` and the recording's frames: the runtime rendered offscreen, read back as RGBA.

use base64::Engine as _;
use rune::Runtime;
use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use serde_json::{Value, json};

/// The GPU, made on the first capture or recorded frame: a run that never captures or records
/// never opens one. Capture and video recording share this GPU and offscreen target.
pub(crate) struct Pixels {
    gpu: Gpu,
    renderer: Renderer,
    target: Option<Offscreen>,
}

impl Pixels {
    /// Fails, rather than panicking, when no GPU adapter (or software rasterizer) is available,
    /// so the request gets an error and the app keeps serving.
    pub(crate) fn new() -> Result<Pixels, String> {
        let gpu = Gpu::try_new(Gpu::instance(), None).map_err(|error| format!("no GPU to render with: {error}"))?;
        let renderer = Renderer::try_new(&gpu.device, OFFSCREEN_FORMAT).map_err(|error| format!("cannot make a renderer: {error}"))?;
        Ok(Pixels { gpu, renderer, target: None })
    }

    /// The current frame rendered offscreen as tightly packed RGBA.
    pub(crate) fn render_rgba<S: 'static>(
        &mut self,
        rt: &mut Runtime<S>,
        size: (f32, f32),
        scale: f32,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        let (width, height) = ((size.0 * scale).round().max(1.0) as u32, (size.1 * scale).round().max(1.0) as u32);
        if self.target.as_ref().is_none_or(|t| (t.width, t.height) != (width, height)) {
            self.target = Some(Offscreen::new(&self.gpu.device, width, height));
        }
        let Some(target) = self.target.as_ref() else { return Err("no offscreen target".into()) };
        self.renderer.render_runtime_to_offscreen(&self.gpu.device, &self.gpu.queue, target, rt);
        let rgba = target.read(&self.gpu.device);
        Ok((width, height, rgba))
    }

    /// The current frame as `Frontend.CapturedImageFrame`.
    pub(crate) fn capture<S: 'static>(&mut self, rt: &mut Runtime<S>, size: (f32, f32), scale: f32) -> Result<Value, String> {
        let (width, height, rgba) = self.render_rgba(rt, size, scale)?;
        let png = encode(width, height, &rgba)?;
        Ok(json!({
            "format": "png",
            "width": width,
            "height": height,
            "scale": scale,
            "data": base64::engine::general_purpose::STANDARD.encode(png),
        }))
    }
}

fn encode(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let opts = rune_codecs::png::EncodeOptions {
        compression: 1,
        srgb: Some(rune_codecs::png::SrgbIntent::Perceptual),
        ..rune_codecs::png::EncodeOptions::default()
    };
    rune_codecs::png::encode_rgba8_with_options(width, height, rgba, &opts)
        .map_err(|e| e.to_string())
}
