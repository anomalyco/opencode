//! Image magic-byte format allow-listing and header-only upright dimension sniffing.
//!
//! Probes upright dimensions (including PNG `eXIf`, JPEG APP1, WebP `EXIF`, and AVIF `irot`
//! orientation) through `rune::probe_raster` across both native and `wasm32` targets.

/// Upright header dimensions `(width, height)` without decoding pixels.
pub(super) fn dimensions(bytes: &[u8]) -> Option<[u32; 2]> {
    let limits = rune::ImageLimits::new()
        .with_max_source_side(u32::MAX)
        .with_max_source_pixels(u64::MAX);
    let info = rune::probe_raster(bytes, limits).ok()?;
    Some(info.upright_size.unwrap_or(info.encoded_size))
}

/// Sniffs `bytes` against an explicit allow-list of safe raster image formats. Never trusts a
/// URL or attachment extension.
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
