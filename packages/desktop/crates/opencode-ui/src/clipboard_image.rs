//! Shared image-to-clipboard conversion for timeline images and the file viewer.

use std::path::PathBuf;
use std::sync::Arc;

use rune::{ClipboardContent, ClipboardImage};

pub fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

/// Wraps original PNG bytes without decoding or re-encoding them.
pub fn from_png(png: Arc<[u8]>) -> Option<ClipboardImage> {
    ClipboardImage::from_png(png)
}

/// PNG inputs reuse their original bytes; other formats transcode to PNG.
pub fn from_shared(bytes: Arc<[u8]>) -> Option<ClipboardImage> {
    if is_png(&bytes) {
        from_png(bytes)
    } else {
        transcode(&bytes)
    }
}

/// Encodes an already-decoded image as clipboard PNG.
#[cfg(not(target_arch = "wasm32"))]
pub fn from_decoded(image: &rune::Image) -> Option<ClipboardImage> {
    let (width, height, rgba) = image.to_rgba()?;
    ClipboardImage::from_rgba(width, height, &rgba)
}

/// Builds clipboard content with the image and optional local files.
pub fn content(
    image: ClipboardImage,
    files: impl IntoIterator<Item = PathBuf>,
) -> ClipboardContent {
    ClipboardContent::new("").with_image(image).with_files(files)
}

#[cfg(not(target_arch = "wasm32"))]
fn transcode(bytes: &[u8]) -> Option<ClipboardImage> {
    let cache = rune::ImageCache::new(Arc::new(|| {}));
    let limits = rune::ImageLimits::new()
        .with_max_side(8192)
        .with_max_alloc(256 * 1024 * 1024)
        .with_first_frame_only(true)
        .with_mips(false);
    let decoded = cache.load_with_limits(bytes, limits);
    decoded.wait().ok()?;
    let (width, height, rgba) = decoded.to_rgba()?;
    ClipboardImage::from_rgba(width, height, &rgba)
}

#[cfg(target_arch = "wasm32")]
fn transcode(_bytes: &[u8]) -> Option<ClipboardImage> {
    None
}
