//! Bounded image decoding and decoded-RGBA LRU shared by Word and PowerPoint previews.
//!
//! Keeps embedded OOXML media compact as encoded bytes until a page or slide actually renders,
//! caps individual decoded bitmaps to [`MAX_DECODED_PIXELS`] (downscaling oversized photos
//! proportionally while preserving normalized crop coordinates), and bounds resident decoded RGBA8
//! buffers per open document to [`DECODED_IMAGE_CACHE_BYTES`].

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Cursor;

use docx_raster::{MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS};
use image::ImageDecoder as _;
use image::imageops::FilterType;
use sha2::{Digest as _, Sha256};
use vello::peniko::{Blob, ImageAlphaType, ImageData, ImageFormat};

/// Keys longer than this (such as multi-megabyte inline `data:` URLs) are hashed before storing
/// in the LRU map so encoded payloads are never retained as map keys.
const MAX_RAW_KEY_BYTES: usize = 256;

/// Maximum decoded RGBA8 bytes kept resident in a single document's lazy media cache (`16 MiB`).
pub const DECODED_IMAGE_CACHE_BYTES: usize = 16 * 1024 * 1024;

/// Safe decoded pixel ceiling per embedded image (`4 Mi` pixels = `16 MiB` RGBA8 max, e.g.
/// `2048 x 2048`). Oversized photos are downscaled proportionally so a single high-resolution
/// camera image cannot blow up preview RAM.
pub const MAX_DECODED_PIXELS: u64 = 4_194_304;

/// Maximum decoded side length (matches the compositor's `4096 px` surface ceiling).
pub const MAX_DECODED_DIM: u32 = 4096;

/// Cap on cached negative decode error entries per document.
const MAX_ERROR_ENTRIES: usize = 128;

/// Decodes an embedded raster image with decompression-bomb guards, EXIF orientation, and
/// proportional downscaling to [`MAX_DECODED_PIXELS`] / [`MAX_DECODED_DIM`].
pub fn decode_image(bytes: &[u8], label: &str) -> Result<ImageData, String> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("image {label} is undecodable: {e}"))?;
    if reader.format() == Some(image::ImageFormat::Tiff)
        && ooxml_drawingml::media::tiff_bounded_pixels(bytes).is_none()
    {
        return Err("unsupported TIFF encoding".to_owned());
    }
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("image {label} is undecodable: {e}"))?;
    let (declared_width, declared_height) = decoder.dimensions();
    let declared = u64::from(declared_width) * u64::from(declared_height);
    if declared == 0
        || declared > MAX_IMAGE_PIXELS
        || decoder
            .total_bytes()
            .saturating_add(declared.saturating_mul(4))
            > MAX_IMAGE_BYTES
    {
        return Err(format!("image {label} exceeds pixel or byte limit"));
    }
    let orientation = decoder
        .orientation()
        .map_err(|e| format!("image {label} orientation failed: {e}"))?;
    let mut image = image::DynamicImage::from_decoder(decoder)
        .map_err(|e| format!("image {label} is undecodable: {e}"))?;
    image.apply_orientation(orientation);
    let (w, h) = (image.width(), image.height());
    if u64::from(w) * u64::from(h) > MAX_DECODED_PIXELS || w > MAX_DECODED_DIM || h > MAX_DECODED_DIM
    {
        let scale_area = (MAX_DECODED_PIXELS as f64 / (f64::from(w) * f64::from(h))).sqrt();
        let scale_dim = f64::from(MAX_DECODED_DIM) / f64::from(w.max(h));
        let scale = scale_area.min(scale_dim).min(1.0);
        let nw = (f64::from(w) * scale).floor().max(1.0) as u32;
        let nh = (f64::from(h) * scale).floor().max(1.0) as u32;
        image = image.resize(nw, nh, FilterType::Triangle);
    }
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(ImageData {
        data: Blob::from(rgba.into_raw()),
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::Alpha,
        width,
        height,
    })
}

struct CacheEntry {
    result: Result<ImageData, String>,
    bytes: usize,
    last_used: u64,
}

/// Bounded decoded-RGBA8 LRU cache keyed by asset path or scoped image key.
pub struct DecodedImageCache {
    entries: HashMap<String, CacheEntry>,
    total_bytes: usize,
    error_count: usize,
    tick: u64,
    max_bytes: usize,
}

impl DecodedImageCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            error_count: 0,
            tick: 0,
            max_bytes,
        }
    }

    /// Returns a cached decoded image (cheap `Blob` `Arc` clone) or decodes lazily via `decode`,
    /// evicting the least-recently-used entries to stay within `max_bytes`.
    fn compact_key(key: &str) -> Cow<'_, str> {
        if key.len() <= MAX_RAW_KEY_BYTES {
            return Cow::Borrowed(key);
        }
        let digest: String = Sha256::digest(key.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        Cow::Owned(format!("sha256:{digest}"))
    }

    pub fn get_or_decode(
        &mut self,
        key: &str,
        decode: impl FnOnce() -> Result<ImageData, String>,
    ) -> Result<ImageData, String> {
        let key = Self::compact_key(key);
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if let Some(entry) = self.entries.get_mut(key.as_ref()) {
            entry.last_used = tick;
            return entry.result.clone();
        }
        let result = decode();
        match &result {
            Ok(image) => {
                let bytes = image.data.data().len();
                if bytes <= self.max_bytes {
                    self.evict_for(bytes);
                    self.total_bytes = self.total_bytes.saturating_add(bytes);
                    self.entries.insert(
                        key.into_owned(),
                        CacheEntry { result: result.clone(), bytes, last_used: tick },
                    );
                }
            }
            Err(_) => {
                if self.error_count >= MAX_ERROR_ENTRIES {
                    self.evict_oldest_error();
                }
                self.error_count += 1;
                self.entries.insert(
                    key.into_owned(),
                    CacheEntry { result: result.clone(), bytes: 0, last_used: tick },
                );
            }
        }
        result
    }

    fn evict_for(&mut self, incoming: usize) {
        while self.total_bytes.saturating_add(incoming) > self.max_bytes {
            let Some(oldest) = self
                .entries
                .iter()
                .filter(|(_, e)| e.bytes > 0)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
    }

    fn evict_oldest_error(&mut self) {
        if let Some(oldest) = self
            .entries
            .iter()
            .filter(|(_, e)| e.result.is_err())
            .min_by_key(|(_, e)| e.last_used)
            .map(|(k, _)| k.clone())
        {
            if self.entries.remove(&oldest).is_some() {
                self.error_count = self.error_count.saturating_sub(1);
            }
        }
    }
}
