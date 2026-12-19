//! SVG media previews shared by the timeline and plugin panels.

use std::sync::{Arc, OnceLock};

use memchr::memmem;
use rune::{Image, ImageCache, SvgRasterOptions};

static FALLBACK: OnceLock<&'static [u8]> = OnceLock::new();

/// Rune's SVG renderer is isolated from both system fonts and the app's text engine.
pub fn set_fallback(font: Option<&'static [u8]>) {
    if let Some(font) = font {
        let _ = FALLBACK.set(font);
    }
}

pub fn load(cache: &ImageCache, bytes: Arc<[u8]>) -> Image {
    let Some(&font) = FALLBACK.get() else {
        return cache.load(bytes);
    };
    let limits = cache.default_limits();
    if bytes.len() as u64 > limits.max_encoded_bytes() {
        return cache.load(bytes);
    }
    // Keep vector-only badges on Rune's direct path. Match namespaced elements too;
    // SVGZ can't be inspected before inflation.
    let tags: &[&[u8]] = &[b"<text", b":text", b"<foreignObject", b":foreignObject"];
    if !bytes.starts_with(&[0x1f, 0x8b]) && !tags.iter().any(|tag| memmem::find(&bytes, tag).is_some()) {
        return cache.load(bytes);
    }

    // Only the explicit raster API accepts fonts. Run it on a cache miss off the UI thread;
    // Rune's keyed fetch expects encoded bytes, so hand it a lossless in-memory PNG.
    let key = *rune_core::blake3::hash(&bytes).as_bytes();
    cache.fetch_keyed(key, move |_| {
        static FONT_BYTES: OnceLock<Arc<[u8]>> = OnceLock::new();
        let font = FONT_BYTES.get_or_init(|| Arc::from(font));
        let options = SvgRasterOptions::new(0).limits(limits).font_bytes(font.clone());
        let (width, height, rgba) = rune::svg_rgba_with_options(&bytes, &options)?;
        rune::encode_png_rgba8(width, height, &rgba).map(Arc::from)
    })
}
