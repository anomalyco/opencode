//! Image magic-byte format allow-listing and header-only upright dimension sniffing.
//!
//! Native targets delegate to `image::ImageReader` / `image::guess_format`. Browser (`wasm32`)
//! builds omit the pure-Rust `image` codecs and probe upright dimensions (including PNG `eXIf`,
//! JPEG APP1, and WebP `EXIF` orientation) through `rune::probe_raster`.

/// Upright header dimensions `(width, height)` without decoding pixels.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn dimensions(bytes: &[u8]) -> Option<[u32; 2]> {
    use image::ImageDecoder;
    use image::metadata::Orientation::{Rotate90, Rotate90FlipH, Rotate270, Rotate270FlipH};
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let (w, h) = decoder.dimensions();
    let turned = matches!(
        decoder.orientation(),
        Ok(Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH)
    );
    (w > 0 && h > 0).then_some(if turned { [h, w] } else { [w, h] })
}

/// Upright header dimensions `(width, height)` without decoding pixels.
#[cfg(target_arch = "wasm32")]
pub(super) fn dimensions(bytes: &[u8]) -> Option<[u32; 2]> {
    let limits = rune::ImageLimits::new()
        .with_max_source_side(u32::MAX)
        .with_max_source_pixels(u64::MAX);
    let info = rune::probe_raster(bytes, limits).ok()?;
    Some(info.upright_size.unwrap_or(info.encoded_size))
}

/// Sniffs `bytes` against an explicit allow-list of safe raster image formats. Never trusts a
/// URL or attachment extension.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn image_ext(bytes: &[u8]) -> Option<&'static str> {
    match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => Some("png"),
        Ok(image::ImageFormat::Jpeg) => Some("jpg"),
        Ok(image::ImageFormat::Gif) => Some("gif"),
        Ok(image::ImageFormat::WebP) => Some("webp"),
        Ok(image::ImageFormat::Bmp) => Some("bmp"),
        Ok(image::ImageFormat::Ico) => Some("ico"),
        _ => avif_ext(bytes),
    }
}

/// Sniffs `bytes` against an explicit allow-list of safe raster image formats. Never trusts a
/// URL or attachment extension.
#[cfg(target_arch = "wasm32")]
pub(super) fn image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.starts_with(b"BM") {
        Some("bmp")
    } else if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        Some("ico")
    } else {
        avif_ext(bytes)
    }
}

fn avif_ext(bytes: &[u8]) -> Option<&'static str> {
    (bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && matches!(&bytes[8..12], b"avif" | b"avis"))
        .then_some("avif")
}
