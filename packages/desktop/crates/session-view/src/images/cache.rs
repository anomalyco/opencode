//! Bounded thumbnail scaling, pixel-weight estimation, and explicit fetch/slot state for
//! `MediaStore`. Keeps decoded RGBA8 mip chains within a strict CPU memory budget during
//! scrolling and tab switches while preserving layout dimensions and encoded bytes for instant
//! re-decode.

mod fetch;

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::sync::{Arc, Mutex};

use rune::{Image, ImageCache, ImageLimits};
use rustc_hash::FxHashMap;

use super::Fetched;
pub use fetch::Media;

/// Maximum logical side (points) for multi-image bento gallery thumbnails (hero tiles up to
/// ~480 pt). At 2× DPI this stays <= 960 px, packing into Rune's shared 1024×1024 atlas shelf
/// pages instead of standalone exact-size CPU/GPU pages.
pub const THUMB_MAX_PT: f32 = 480.0;
/// Maximum logical side (points) for single-image timeline tiles (matches `thumbnail_size`'s
/// 320×240 pt cap, decoding ~55% fewer pixels than `THUMB_MAX_PT` with no visual loss).
pub(super) const SINGLE_THUMB_MAX_PT: f32 = 320.0;
/// Maximum logical side (points) for markdown reply images.
pub const MD_MAX_PT: f32 = 720.0;
/// Maximum logical side (points) for favicons.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const FAVICON_MAX_PT: f32 = 32.0;

/// Maximum number of newest attachments eagerly prepared/awaited on session open
/// (`prepare_images` and `MediaStore::transcript_ready`). Bounded well below `PIXEL_BUDGET` so
/// screenshot-heavy sessions never decode off-screen images on the UI thread or self-evict.
pub(super) const PREPARE_MAX_IMAGES: usize = 6;
/// Maximum decoded thumbnail pixel budget eagerly prepared/awaited on session open.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const PREPARE_PIXEL_BUDGET: usize = 6 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const PREPARE_PIXEL_BUDGET: usize = 3 << 20;

/// Maximum decoded CPU pixel bytes kept in `MediaStore` (inline + `media:` refs combined).
/// Current-frame images are always protected by `evict_pixels`, so visible tiles never flicker.
#[cfg(not(target_arch = "wasm32"))]
pub const PIXEL_BUDGET: usize = 12 << 20;
#[cfg(target_arch = "wasm32")]
pub const PIXEL_BUDGET: usize = 6 << 20;
/// Tight warm decoded pixel ceiling kept across tab switches (`trim_on_tab_switch`): dehydrates
/// departing-tab tiles (`RefSlot::Decoded -> RefSlot::Held`) while keeping compressed `ref_bytes`
/// intact for fast switch-back and leaving destination-tab pixels pinned.
#[cfg(not(target_arch = "wasm32"))]
pub const TAB_SWITCH_PIXEL_BUDGET: usize = 1 << 20;
#[cfg(target_arch = "wasm32")]
pub const TAB_SWITCH_PIXEL_BUDGET: usize = 512 << 10;
/// Tighter decoded pixel budget kept on idle rest and active-server quiet maintenance
/// (keeps recent visible thumbnails warm while demoting older/background tiles to `RefSlot::Held`).
#[cfg(not(target_arch = "wasm32"))]
pub const REST_PIXEL_BUDGET: usize = 1 << 20;
#[cfg(target_arch = "wasm32")]
pub const REST_PIXEL_BUDGET: usize = 512 << 10;
/// Maximum encoded `media:` ref bytes kept in `MediaStore` while active.
/// `refs` holds only server-backed `media:<hash>` blobs (inline/`data:` attachments live in
/// `Attachment.bytes` and are never evicted here).
#[cfg(not(target_arch = "wasm32"))]
pub const REF_BYTES_BUDGET: usize = 24 << 20;
#[cfg(target_arch = "wasm32")]
pub const REF_BYTES_BUDGET: usize = 6 << 20;
/// Tighter encoded `media:` ref bytes kept at idle rest (`rest`, with current-frame and open
/// lightbox entries pinned) and on 0-tab/parked servers (`rest_pixels`). Offscreen entries
/// refetch on demand via `Media::get` / `full_load` when scrolled back or opened in lightbox.
#[cfg(not(target_arch = "wasm32"))]
pub const REST_REF_BYTES_BUDGET: usize = 1536 << 10;
#[cfg(target_arch = "wasm32")]
pub const REST_REF_BYTES_BUDGET: usize = 1 << 20;
/// Cap on auxiliary metadata caches (`ref_sizes`, `shas`, and failed `Media.state` records).
pub const MAX_META_ENTRIES: usize = 256;

/// Decoded animation byte threshold above which native animated GIF/WebP/APNG images stream frames
/// on demand (frame 0 + up to 2 resident frames) instead of eagerly decoding every frame up to
/// Rune's 256 MiB cap. Small animations (`<= 4 MiB`) stay eagerly decoded for smooth playback.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const STREAM_ANIMATIONS_OVER_BYTES: u64 = 4 << 20;

/// Maximum single-frame decoded RGBA8 bytes permitted for an animated image on `wasm32`
/// (`16 MiB`, covering 1920x1200+ lightbox GIFs without hitting Rune's 256 MiB desktop ceiling).
#[cfg(target_arch = "wasm32")]
pub(crate) const WASM_ANIM_FRAME_MAX_BYTES: u64 = 16 << 20;

/// Maximum multi-frame RGBA8 + mip-chain bytes retained eagerly for an animated GIF/WebP/APNG on
/// `wasm32` (`8 MiB`), falling back cleanly to frame 0 still above this threshold.
#[cfg(target_arch = "wasm32")]
pub(crate) const WASM_ANIM_MAX_BYTES: u64 = 8 << 20;

/// Per-load decode limits for `session-view` animated images: native streams over 4 MiB; `wasm32`
/// caps multi-frame animation retention at 8 MiB and single-frame decode at 16 MiB.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const ANIM_STREAM_LIMITS: ImageLimits = ImageLimits::new().with_stream_animations_over(STREAM_ANIMATIONS_OVER_BYTES);
#[cfg(target_arch = "wasm32")]
pub(crate) const ANIM_STREAM_LIMITS: ImageLimits = ImageLimits::new()
    .with_max_alloc(WASM_ANIM_FRAME_MAX_BYTES)
    .with_stream_animations_over(WASM_ANIM_MAX_BYTES);

/// Maximum output side (px at `scale = 1.0`) for native lightbox raster loads; never upscales.
#[cfg(not(target_arch = "wasm32"))]
const FULL_MAX_SIDE: u32 = 8192;

/// Static raster limits: native allows row-streamed downsampling up to 32,768 px/side and 200 MP
/// while inheriting Rune's 256 MiB `max_source_alloc` cap; `wasm32` keeps default limits.
#[cfg(not(target_arch = "wasm32"))]
const LARGE_STILL_LIMITS: ImageLimits =
    ImageLimits::new().with_max_source_side(32_768).with_max_source_pixels(200_000_000);
#[cfg(target_arch = "wasm32")]
const LARGE_STILL_LIMITS: ImageLimits = ImageLimits::new();

/// Maximum pixel count (width × height) for inline timeline animations kept animated via
/// `load_scaled_with_limits`. Above this (e.g. a 4K animated WebP), thumbnails decode frame 0
/// still via `load_scaled` and full animation plays on demand in the lightbox viewer.
const MAX_INLINE_ANIM_PIXELS: u64 = 2_000_000;

/// Current display scale factor for thumbnail sizing, clamped to a safe range.
pub(crate) fn display_scale() -> f32 { crate::scroller::device_scale().clamp(1.0, 4.0) }

#[cfg(not(target_arch = "wasm32"))]
impl super::MediaStore {
    /// Stage pre-shared fixture bytes as `RefSlot::Held` without copying from a `Vec<u8>`.
    pub fn stage_fixture_media_arc(&self, hash: &str, bytes: Option<Arc<[u8]>>) {
        let mut state = self.media.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(bytes) = bytes else {
            state.insert(hash.to_owned(), Fetched::Loading); drop(state);
            let prev = self.slot.refs.borrow_mut().remove(hash);
            self.slot.ref_sizes.borrow_mut().remove(hash); self.sync_fixtures.borrow_mut().remove(hash);
            if prev.is_some() { drop(prev); self.media.bump_version(); }
            return;
        };
        let size = dimensions(&bytes);
        state.insert(hash.to_owned(), Fetched::Ready(bytes.clone())); drop(state);
        let prev = self.slot.refs.borrow_mut().insert(hash.to_owned(), RefSlot::Held { bytes, size, last_used: self.slot.clock.next_tick(), last_frame: 0, live: Arc::new(()) }); drop(prev);
        let mut sizes = self.slot.ref_sizes.borrow_mut();
        match size { Some(sz) => { cap_map(&mut sizes); sizes.insert(hash.to_owned(), sz); } None => { sizes.remove(hash); } }
        drop(sizes);
        self.sync_fixtures.borrow_mut().insert(hash.to_owned());
        self.media.bump_version(); self.media.landed.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Stage fixture bytes as `RefSlot::Held` so first render decodes at the real scale, tier, waker, and tile target.
    pub(super) fn stage_fixture_media(&self, hash: &str, bytes: Option<Vec<u8>>) {
        self.stage_fixture_media_arc(hash, bytes.map(Into::into));
    }
}

/// Target device pixel side matching `rune_image::ImageCache::load_scaled`.
pub(crate) fn target_px(size_pt: f32, scale: f32) -> u32 {
    let raw = size_pt * scale;
    if !raw.is_finite() || raw <= 1.0 { 1 } else { raw.ceil().clamp(1.0, 8192.0) as u32 }
}

/// The image's upright header dimensions without decoding its pixels.
pub(crate) fn dimensions(bytes: &[u8]) -> Option<[u32; 2]> {
    super::sniff::dimensions(bytes)
}

/// Decoded RGBA8 + linear-light mip-chain weight in bytes for an image downscaled to fit
/// `max_px` square. Falls back to a conservative estimate when header dimensions aren't readable
/// (e.g. SVG/AVIF) until `image.size()` lands.
pub(crate) fn scaled_weight(size: Option<[u32; 2]>, max_px: u32) -> usize {
    let Some([w, h]) = size else {
        let side = max_px.min(512) as usize;
        return (side * side * 16 / 3).max(64 * 1024);
    };
    let scale_dim = |small: u32, big: u32| ((f64::from(small) * f64::from(max_px)) / f64::from(big)).round().clamp(1.0, f64::from(max_px)) as usize;
    let (nw, nh) = if max_px == 0 || w.max(h) <= max_px { (w as usize, h as usize) }
        else if w >= h { (max_px as usize, scale_dim(h, w)) }
        else { (scale_dim(w, h), max_px as usize) };
    (nw.saturating_mul(nh).saturating_mul(16) / 3).max(4096)
}

/// Whether `image` is a native streamed animation retaining an internal `Arc<[u8]>` clone of its
/// encoded bytes (`StreamMotion::bytes`). Always `false` on `wasm32` (no streaming decoder).
pub(crate) fn is_streamed_anim(image: &Image) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        image.is_animated()
            && image.size().is_some_and(|[w, h]| {
                let per_frame = (u64::from(w) * u64::from(h) * 16 / 3).max(1);
                (image.frame_count() as u64).saturating_mul(per_frame) > STREAM_ANIMATIONS_OVER_BYTES
            })
    }
    #[cfg(target_arch = "wasm32")]
    { let _ = image; false }
}

/// A renderer change must not serve a GPU-only handle to the CPU painter. Vector
/// and animated loads use the same retention policy on every renderer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Retention {
    Fixed,
    Cpu,
    Gpu,
}

impl Retention {
    /// Capture this on the requesting window's thread, before handing work to a reader.
    pub(super) fn current() -> Self {
        if !crate::style::permanent_cpu_canvas()
            && crate::style::render_tier().is_some_and(|tier| !tier.is_cpu())
        {
            return Self::Gpu;
        }
        Self::Cpu
    }

    /// Initial retention for a freshly created cache before frame 1 settles `render_tier()`:
    /// seeds `Retention::Gpu` on hardware-capable windows so early `prepare_images` jobs decode
    /// with `with_gpu_only(true)`, downgrading cleanly on the first `sync()` if a window settles
    /// on CPU software rendering.
    pub(super) fn seeded() -> Self {
        match crate::style::render_tier() {
            Some(_) => Self::current(),
            None if crate::style::permanent_cpu_canvas() => Self::Cpu,
            None => Self::Gpu,
        }
    }
}

// Page workers only receive &ImageCache, outside the window's render-tier scope.
// Share the tier by cache identity, never a process-wide "last renderer": a CPU
// and a GPU window may be opening sessions concurrently. No lock on frame hits.
static GPU_CACHES: Mutex<Vec<std::sync::Weak<ImageCache>>> = Mutex::new(Vec::new());

pub(super) struct WindowCache {
    pub(super) images: Arc<ImageCache>,
    pub(super) display: Retention,
}

impl WindowCache {
    pub(super) fn new(waker: rune::Waker) -> Self {
        let display = Retention::seeded();
        let cache = Self { images: Arc::new(ImageCache::new(waker)), display };
        if display == Retention::Gpu {
            let mut caches = GPU_CACHES.lock().unwrap_or_else(|e| e.into_inner());
            caches.retain(|c| c.strong_count() != 0);
            caches.push(Arc::downgrade(&cache.images));
        }
        cache
    }

    pub(super) fn sync(&mut self) {
        let display = match crate::style::render_tier() {
            Some(_) => Retention::current(),
            None if crate::style::permanent_cpu_canvas() => Retention::Cpu,
            None => return,
        };
        if self.display == display { return; }
        self.display = display;
        let mut caches = GPU_CACHES.lock().unwrap_or_else(|e| e.into_inner());
        caches.retain(|c| c.strong_count() != 0 && c.as_ptr() != Arc::as_ptr(&self.images));
        if display == Retention::Gpu { caches.push(Arc::downgrade(&self.images)); }
    }

    pub(super) fn page_display(cache: &ImageCache) -> Retention {
        if GPU_CACHES.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| std::ptr::eq(c.as_ptr(), cache)) {
            return Retention::Gpu;
        }
        Retention::Cpu
    }
}

#[derive(Clone, Copy)]
struct Decode {
    max_px: u32,
    estimate: usize,
    retention: Retention,
    // A cache hit can return the same image for a different allocation.
    retained_by_rune: bool,
}

impl Decode {
    fn supports(self, display: Retention) -> bool {
        self.retention == Retention::Fixed || self.retention == display
    }

    fn weight(self, image: &Image, bytes: usize) -> usize {
        live_weight(image, bytes, self.estimate)
    }

    fn reload_charge(self, bytes: usize) -> usize {
        if self.retention == Retention::Gpu { bytes.max(super::budget::RELOAD_MIN_CHARGE) } else { 0 }
    }

    fn holds_source(self, image: &Image) -> bool {
        // Rune takes ReloadSpec at request time and drops it on decode failure.
        self.retained_by_rune && ((self.retention == Retention::Gpu && image.error().is_none()) || is_streamed_anim(image))
    }
}

/// Keep just the last usable bucket during a resize, even across rapid retargets.
#[derive(Clone)]
enum Resize {
    Direct,
    Replacing(Box<(Image, Decode)>),
}

#[derive(Clone)]
pub(crate) struct Thumb {
    target: Decode,
    resize: Resize,
}

enum ResizeEvent<'a> {
    Request(&'a Image, &'a Thumb),
    Completed,
}

impl Thumb {
    pub(super) fn supports(&self, display: Retention) -> bool { self.target.supports(display) }

    pub(super) fn covers(&self, wanted_px: u32, display: Retention) -> bool {
        self.target.max_px >= wanted_px && self.supports(display)
    }

    fn step(&mut self, image: &mut Image, event: ResizeEvent<'_>) {
        self.resize = match event {
            ResizeEvent::Request(previous, thumb) => {
                if cfg!(target_arch = "wasm32") || !thumb.supports(self.target.retention)
                    || (image.is_ready() && image.error().is_none()) {
                    return;
                }
                if previous.is_ready() && previous.error().is_none() {
                    Resize::Replacing(Box::new((previous.clone(), thumb.target)))
                } else {
                    thumb.resize.clone()
                }
            }
            ResizeEvent::Completed => {
                // A failed upgrade must not replace a good thumbnail with an error tile.
                if image.error().is_some() && let Resize::Replacing(old) = &self.resize {
                    *image = old.0.clone();
                    self.target = Decode { max_px: self.target.max_px, ..old.1 };
                }
                Resize::Direct
            }
        };
    }

    pub(super) fn shown(&self, image: &Image) -> Image {
        match &self.resize {
            Resize::Replacing(old) if !image.is_ready() || image.error().is_some() => old.0.clone(),
            _ => image.clone(),
        }
    }
    /// Drops a completed `Resize::Replacing` handle on cache hit instead of waiting for `Upgrades::poll`.
    pub(super) fn shown_settled(&mut self, image: &mut Image) -> Image {
        if matches!(self.resize, Resize::Replacing(_)) && image.is_ready() { self.step(image, ResizeEvent::Completed); }
        self.shown(image)
    }

    pub(super) fn weight(&self, image: &Image, bytes: usize) -> usize {
        self.target.weight(image, bytes).saturating_add(match &self.resize {
            Resize::Direct => 0,
            Resize::Replacing(old) => old.1.weight(&old.0, bytes),
        })
    }

    pub(super) fn reload_charge(&self, bytes: usize) -> usize {
        self.target.reload_charge(bytes).saturating_add(match &self.resize {
            Resize::Direct => 0,
            Resize::Replacing(old) => old.1.reload_charge(bytes),
        })
    }

    fn sources<'a>(&'a self, image: &'a Image) -> impl Iterator<Item = &'a Image> {
        let old = match &self.resize {
            Resize::Direct => None,
            Resize::Replacing(old) => Some((&old.0, old.1)),
        };
        std::iter::once((image, self.target)).chain(old)
            .filter_map(|(img, decode)| decode.holds_source(img).then_some(img))
    }

    pub(super) fn owns_stream(&self, image: &Image) -> bool {
        (self.target.retained_by_rune && is_streamed_anim(image))
            || matches!(&self.resize, Resize::Replacing(old) if old.1.retained_by_rune && is_streamed_anim(&old.0))
    }
}

/// Only poll upgraded tiles. Keys don't keep evicted handles or sources alive.
#[derive(Hash, PartialEq, Eq)]
pub(super) enum TileKey {
    Inline((usize, usize)),
    Ref(String),
}

#[derive(Default)]
pub(super) struct Upgrades(std::cell::RefCell<rustc_hash::FxHashSet<TileKey>>);

impl Upgrades {
    pub(super) fn watch(&self, key: impl FnOnce() -> TileKey, image: &Image) {
        if !image.is_ready() {
            self.0.borrow_mut().insert(key());
        }
    }

    pub(super) fn request(&self, key: impl FnOnce() -> TileKey, image: &mut Image, thumb: &mut Thumb, old: &Image, prior: &Thumb) {
        thumb.step(image, ResizeEvent::Request(old, prior));
        if image.is_ready() {
            if matches!(thumb.resize, Resize::Replacing(_)) {
                thumb.step(image, ResizeEvent::Completed);
            }
        } else {
            self.0.borrow_mut().insert(key());
        }
    }

    /// Drops a settled synchronous-fixture ref from pending upgrade tracking so `poll` does not
    /// bump `media.version()` on the following frame.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn forget_ref(&self, hash: &str) {
        let mut keys = self.0.borrow_mut();
        if !keys.is_empty() { keys.retain(|k| !matches!(k, TileKey::Ref(h) if h == hash)); }
    }

    pub(super) fn poll(&self, store: &super::MediaStore) -> bool {
        let mut keys = self.0.borrow_mut();
        if keys.is_empty() { return false; }
        let mut images = store.slot.images.borrow_mut();
        let mut refs = store.slot.refs.borrow_mut();
        let mut changed = false;
        keys.retain(|key| {
            let (image, thumb) = match key {
                TileKey::Inline(key) => {
                    let Some(entry) = images.get_mut(key) else { changed = true; return false; };
                    (&mut entry.prepared.image, &mut entry.prepared.thumb)
                }
                TileKey::Ref(hash) => {
                    let Some(RefSlot::Decoded { image, thumb, .. }) = refs.get_mut(hash) else { changed = true; return false; };
                    (image, thumb)
                }
            };
            if !image.is_ready() { return true; }
            if matches!(thumb.resize, Resize::Replacing(_)) {
                thumb.step(image, ResizeEvent::Completed);
            }
            changed = true;
            false
        });
        // A memoized row holds the placeholder or old Pixels; waking the window alone won't replace them.
        if changed { store.media.bump_version(); }
        changed
    }
}

impl super::PreparedImage {
    /// The inline byte field plus this allocation's actual reload/stream sources.
    pub(super) fn self_byte_refs(&self) -> usize {
        1 + self.thumb.sources(&self.image).count()
    }

    fn reload_charge(&self) -> usize { self.thumb.reload_charge(self.bytes.len()) }
}

/// Actual decoded pixel weight once `image` is ready, using `Image::decoded_bytes()`. Subtracts
/// shared `encoded_bytes` for streamed animations (already counted in `Attachment.bytes` /
/// `ref_bytes` / `md_bytes`). Falls back to `fallback` while decode is still pending.
pub(crate) fn live_weight(image: &Image, encoded_bytes: usize, fallback: usize) -> usize {
    let decoded = image.decoded_bytes();
    if decoded == 0 { return if image.is_ready() { 0 } else { fallback }; }
    if is_streamed_anim(image) { decoded.saturating_sub(encoded_bytes) } else { decoded }
}

/// Content-sniffed SVG / SVGZ check (handles extensionless URLs like shields.io badges).
pub(crate) fn is_svg_bytes(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0x1f, 0x8b]) { return true; }
    let rest = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let Some(i) = rest.iter().position(|b| !b.is_ascii_whitespace()) else { return false };
    let trimmed = &rest[i..];
    trimmed.starts_with(b"<")
        && [b"<svg".as_slice(), b"<?xml", b"<!doctype"].iter().any(|p| trimmed.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p)))
}

/// Sniffs whether `bytes` is an animated PNG (APNG `acTL` chunk before `IDAT`), animated WebP
/// (RFC 9649 `VP8X` animation flag or `ANIM` chunk), or GIF (so APNGs served as `image/png` keep
/// animating in the timeline).
fn is_animated_bytes(bytes: &[u8], mime: &str) -> bool {
    if matches!(mime, "image/gif" | "image/apng") || bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return true;
    }
    // PNG: scan chunk headers before IDAT for `acTL`.
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let mut at = 8usize;
        while at + 12 <= bytes.len() {
            let len = u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
            match &bytes[at + 4..at + 8] {
                b"acTL" => return true,
                b"IDAT" | b"IEND" => return false,
                _ => {}
            }
            let Some(next) = at.checked_add(12).and_then(|n| n.checked_add(len)) else { break };
            at = next;
        }
        return false;
    }
    // WebP: check RFC 9649 VP8X animation flag directly; fall back to `ANIM` chunk scan otherwise.
    if bytes.len() >= 20 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return if bytes.len() >= 21 && &bytes[12..16] == b"VP8X" { (bytes[20] & 0x02) != 0 }
            else { bytes[12..bytes.len().min(64)].windows(4).any(|w| w == b"ANIM") };
    }
    false
}

/// Effective `max_pt` for markdown images: tall portrait images (`h > w`) scale up their
/// long-side target so their decoded width still fills the column up to `max_pt` (capped at 1440 pt).
pub(crate) fn md_effective_pt(size: Option<[u32; 2]>, max_pt: f32) -> f32 {
    match size {
        Some([w, h]) if h > w && w > 0 => (max_pt * (h as f32 / w as f32)).min(1440.0),
        _ => max_pt,
    }
}

/// Only still display rasters may release their CPU mips. Keep SVG badges at natural
/// size and preserve both the streaming and frame-zero-only animation paths.
pub(super) fn decode_thumb(cache: &ImageCache, bytes: &Arc<[u8]>, mime: &str, size: Option<[u32; 2]>, max_pt: f32, scale: f32, display: Retention) -> (Image, Thumb) {
    let max_px = target_px(max_pt, scale);
    // A content hit returns the existing handle without adopting this allocation.
    // Sample immediately around the request, not across sniffing or later polling.
    let limited = |limits| {
        let before = Arc::strong_count(bytes);
        let image = cache.load_scaled_with_limits(bytes.clone(), max_pt, scale, limits);
        (image, Arc::strong_count(bytes) > before)
    };
    let (image, retention, retained_by_rune) = if mime == "image/svg+xml" || is_svg_bytes(bytes) {
        (cache.load(bytes.clone()), Retention::Fixed, false)
    } else if is_animated_bytes(bytes, mime) {
        let (image, retained) = if size.is_some_and(|[w, h]| u64::from(w) * u64::from(h) <= MAX_INLINE_ANIM_PIXELS) {
            limited(ANIM_STREAM_LIMITS)
        } else {
            (cache.load_scaled(bytes.clone(), max_pt, scale), false)
        };
        (image, Retention::Fixed, retained)
    } else if display == Retention::Gpu {
        let (image, retained) = limited(LARGE_STILL_LIMITS.with_gpu_only(true));
        (image, display, retained)
    } else {
        (cache.load_scaled_with_limits(bytes.clone(), max_pt, scale, LARGE_STILL_LIMITS), display, false)
    };
    let target = Decode { max_px, estimate: scaled_weight(size, max_px), retention, retained_by_rune };
    (image, Thumb { target, resize: Resize::Direct })
}

/// Decodes an image for the lightbox viewer. Animated GIF/WebP/APNG payloads use
/// `ANIM_STREAM_LIMITS`; SVGs use plain `load`; native static rasters over 8192 px/side stream-
/// downsample while preserving intrinsic source dimensions; other stills (and `wasm32`) stay on
/// `load` / `load_with_limits`, releasing decoded CPU mips on hardware GPU windows.
pub(crate) fn load_full(cache: &ImageCache, bytes: Arc<[u8]>, display: Retention) -> Image {
    if is_svg_bytes(&bytes) { return cache.load(bytes); }
    if is_animated_bytes(&bytes, "") { return cache.load_with_limits(bytes, ANIM_STREAM_LIMITS); }
    #[cfg(not(target_arch = "wasm32"))]
    if dimensions(&bytes).is_some_and(|[w, h]| w > FULL_MAX_SIDE || h > FULL_MAX_SIDE)
        && !super::sniff::is_avif_sequence(&bytes)
    {
        let side = FULL_MAX_SIDE as f32;
        let limits = if display == Retention::Gpu { LARGE_STILL_LIMITS.with_gpu_only(true) } else { LARGE_STILL_LIMITS };
        return cache.load_resized_with_limits(bytes, [side, side], 1.0, rune::SurfaceFit::Fit, limits);
    }
    if display == Retention::Gpu {
        return cache.load_with_limits(bytes, ImageLimits::new().with_gpu_only(true));
    }
    cache.load(bytes)
}

/// Unified per-ref entry state inside `MediaStore`.
pub(crate) enum RefSlot {
    /// Encoded bytes kept without decoded CPU pixels; re-decodes without refetching.
    Held { bytes: Arc<[u8]>, size: Option<[u32; 2]>, last_used: u64, last_frame: u64, live: Arc<()> },
    /// Decoded thumbnail pixels + encoded bytes (kept intact so lightbox/copy/drag always work).
    Decoded { image: Image, bytes: Arc<[u8]>, size: Option<[u32; 2]>, thumb: Thumb, last_used: u64, last_frame: u64, live: Arc<()> },
}

impl RefSlot {
    pub(crate) fn bytes(&self) -> &Arc<[u8]> { let (RefSlot::Held { bytes, .. } | RefSlot::Decoded { bytes, .. }) = self; bytes }
    pub(crate) fn last_used(&self) -> u64 { let (RefSlot::Held { last_used, .. } | RefSlot::Decoded { last_used, .. }) = self; *last_used }
    pub(crate) fn last_frame(&self) -> u64 { let (RefSlot::Held { last_frame, .. } | RefSlot::Decoded { last_frame, .. }) = self; *last_frame }
    pub(super) fn live(&self) -> &Arc<()> { let (RefSlot::Held { live, .. } | RefSlot::Decoded { live, .. }) = self; live }

    pub(crate) fn size(&self) -> Option<[u32; 2]> {
        match self {
            RefSlot::Held { size, .. } => *size,
            RefSlot::Decoded { size, image, .. } => (*size).or_else(|| image.size()),
        }
    }

    fn reload_charge(&self) -> usize {
        match self {
            Self::Decoded { bytes, thumb, .. } => thumb.reload_charge(bytes.len()),
            Self::Held { .. } => 0,
        }
    }

    pub(crate) fn pixel_weight(&self) -> usize {
        let RefSlot::Decoded { image, bytes, thumb, .. } = self else { return 0 };
        thumb.weight(image, bytes.len())
    }

    pub(crate) fn demote(&mut self) -> Option<(usize, Image)> {
        let RefSlot::Decoded { image, bytes, size, thumb, last_used, last_frame, live } = self else { return None };
        let freed = thumb.weight(image, bytes.len());
        let sz = (*size).or_else(|| image.size());
        let held = RefSlot::Held { bytes: bytes.clone(), size: sz, last_used: *last_used, last_frame: *last_frame, live: live.clone() };
        let RefSlot::Decoded { image, .. } = std::mem::replace(self, held) else { return None };
        Some((freed, image))
    }
}

pub(crate) use super::MediaGarbage;

/// Clears `map` once it exceeds `MAX_META_ENTRIES` and releases its bucket table.
pub(crate) fn cap_map<K: Eq + std::hash::Hash, V, S: BuildHasher>(map: &mut HashMap<K, V, S>) {
    if map.len() > MAX_META_ENTRIES { map.clear(); map.shrink_to_fit(); }
}

/// Removes every entry matching `is_match` once their count exceeds `max`.
pub(crate) fn cap_matching<K: Eq + std::hash::Hash, V, S: BuildHasher>(map: &mut HashMap<K, V, S>, max: usize, mut is_match: impl FnMut(&V) -> bool) -> bool {
    if map.values().filter(|v| is_match(v)).count() > max { map.retain(|_, v| !is_match(v)); true } else { false }
}

/// Evicts entries from `map` in ascending `key_of` order until `*total <= budget` or no
/// eligible entry remains, cloning only the selected victim key per iteration.
pub(crate) fn evict_lru_while<K: Eq + std::hash::Hash + Clone, V, S: BuildHasher, O: Ord + Copy>(
    map: &mut HashMap<K, V, S>, total: &mut usize, budget: usize,
    mut key_of: impl FnMut(&K, &V) -> Option<O>,
    mut evict: impl FnMut(&mut HashMap<K, V, S>, K) -> usize,
) {
    while *total > budget {
        let Some(victim) = map.iter().filter_map(|(k, v)| key_of(k, v).map(|o| (k, o))).min_by_key(|(_, o)| *o).map(|(k, _)| k.clone()) else { break };
        *total = total.saturating_sub(evict(map, victim));
    }
}

/// Releases excess hash-table bucket capacity once a map shrinks well below its allocation.
pub(crate) fn shrink_map<K: Eq + std::hash::Hash, V, S: BuildHasher>(map: &mut HashMap<K, V, S>, floor: usize) {
    if map.capacity() > map.len().saturating_mul(2).saturating_add(floor) { map.shrink_to(map.len().max(floor)); }
}

/// Drops inline cache entries that have no external `Attachment` references left, discounting
/// internal clones shared with `refs` or demoted `Fetched::Ready` slots (which otherwise pinned
/// promoted composer pastes in `images` forever).
pub(crate) fn prune_orphan_inline(
    images: &mut FxHashMap<(usize, usize), super::InlineEntry>, refs: &FxHashMap<String, RefSlot>,
    media_state: &Mutex<FxHashMap<String, Fetched>>, garbage: &mut MediaGarbage,
) {
    if images.is_empty() { return; }
    let needs_ref_scan = !refs.is_empty() && images.values().any(|e| {
        let (own, c) = (e.prepared.self_byte_refs(), Arc::strong_count(&e.prepared.bytes));
        // A paste maps to one content hash: its slot, reload source and Ready clone.
        c > own && c <= own + 3
    });
    if !needs_ref_scan {
        garbage.inlines.extend(images.extract_if(|_, e| Arc::strong_count(&e.prepared.bytes) <= e.prepared.self_byte_refs()).map(|(_, e)| e));
        return;
    }
    let state = media_state.lock().unwrap_or_else(|e| e.into_inner());
    garbage.inlines.extend(images.extract_if(|_, e| {
        let own = e.prepared.self_byte_refs();
        let count = Arc::strong_count(&e.prepared.bytes);
        if count <= own { return true; }
        let mut in_refs = 0;
        let mut sources = rustc_hash::FxHashSet::default();
        for s in refs.values().filter(|s| Arc::ptr_eq(s.bytes(), &e.prepared.bytes)) {
            in_refs += 1;
            if let RefSlot::Decoded { image, thumb, .. } = s {
                for source in thumb.sources(image) {
                    if !e.prepared.thumb.sources(&e.prepared.image).any(|img| img.id() == source.id()) {
                        sources.insert(source.id());
                    }
                }
            }
        }
        if in_refs == 0 { return false; }
        let in_ready = state.values().filter(|v| matches!(v, Fetched::Ready(b) if Arc::ptr_eq(b, &e.prepared.bytes))).count();
        count <= own + in_refs + sources.len() + in_ready
    }).map(|(_, e)| e));
}

/// Shrinks `MediaStore`'s auxiliary hash tables back toward `floor`.
pub(crate) fn shrink_store_tables(
    images: &mut FxHashMap<(usize, usize), super::InlineEntry>, refs: &mut FxHashMap<String, RefSlot>,
    ref_sizes: &mut FxHashMap<String, [u32; 2]>, shas: &mut FxHashMap<rune::ImageId, String>, floor: usize,
) {
    shrink_map(images, floor);
    shrink_map(refs, floor);
    shrink_map(ref_sizes, floor);
    shrink_map(shas, floor);
}

/// Whether `last_frame` is the current or immediately preceding render frame (protects later
/// visible rows that have not yet run on frame `N` when an earlier row triggers eviction).
pub(crate) fn is_recent_frame(last_frame: u64, cur_frame: Option<u64>) -> bool {
    cur_frame.is_some_and(|cur| last_frame > 0 && last_frame.saturating_add(1) >= cur)
}

/// Total decoded CPU pixel weight across inline attachments and `media:` refs.
pub(crate) fn pixel_bytes(images: &FxHashMap<(usize, usize), super::InlineEntry>, refs: &FxHashMap<String, RefSlot>) -> usize {
    images.values().map(super::InlineEntry::weight).fold(0usize, usize::saturating_add)
        .saturating_add(refs.values().map(RefSlot::pixel_weight).fold(0usize, usize::saturating_add))
}

/// The tab switch fast path must use the same byte and minimum-handle charges as eviction.
pub(super) fn reload_bytes(images: &FxHashMap<(usize, usize), super::InlineEntry>, refs: &FxHashMap<String, RefSlot>) -> usize {
    images.values().map(|e| e.prepared.reload_charge())
        .chain(refs.values().map(RefSlot::reload_charge)).fold(0usize, usize::saturating_add)
}

/// Total retained encoded bytes across `media:` ref slots.
pub(crate) fn ref_bytes(refs: &FxHashMap<String, RefSlot>) -> usize { refs.values().map(|s| s.bytes().len()).sum() }

/// Evicts least-recently-used decoded thumbnails across `images` and `refs` until total decoded
/// pixel weight fits `budget`, skipping `pin`, `cur_frame`, and (when `protect_mounted`) mounted tiles.
pub(crate) fn evict_pixels(
    images: &mut FxHashMap<(usize, usize), super::InlineEntry>, refs: &mut FxHashMap<String, RefSlot>,
    budget: usize, pin: super::budget::Pin<'_>, cur_frame: Option<u64>, protect_mounted: bool,
    garbage: &mut MediaGarbage,
) -> (Vec<(String, Arc<[u8]>)>, bool) {
    let (mut total, mut demoted, mut cancelled_decode) = (pixel_bytes(images, refs), Vec::new(), false);
    let mut reload = reload_bytes(images, refs);
    let reload_limit = if budget == 0 { 0 } else { super::budget::RELOAD_BYTES };
    while total > budget || reload > reload_limit {
        let trim_reload = reload > reload_limit;
        let oldest_inline = images.iter()
            .filter(|(_, e)| {
                let has_reload = e.prepared.reload_charge() > 0;
                (trim_reload && has_reload) || (total > budget && (!has_reload || e.weight() > 0))
            })
            .filter(|(k, e)| {
                !pin.matches_inline(**k)
                    && !is_recent_frame(e.last_frame, cur_frame)
                    && !(protect_mounted && Arc::strong_count(&e.live) > 1)
            })
            .min_by_key(|(_, e)| e.last_used).map(|(&k, e)| (k, e.last_used));
        let oldest_ref = refs.iter()
            .filter(|(_, s)| (trim_reload && s.reload_charge() > 0) || (total > budget && s.pixel_weight() > 0))
            .filter(|(k, s)| {
                !pin.matches_ref(k.as_str())
                    && !is_recent_frame(s.last_frame(), cur_frame)
                    && !(protect_mounted && Arc::strong_count(s.live()) > 1)
            })
            .min_by_key(|(_, s)| s.last_used()).map(|(k, s)| (k.clone(), s.last_used()));
        if let Some((k, ti)) = oldest_inline
            && oldest_ref.as_ref().is_none_or(|(_, tr)| ti <= *tr)
        {
            if let Some(removed) = images.remove(&k) {
                cancelled_decode |= !removed.prepared.image.is_ready();
                reload = reload.saturating_sub(removed.prepared.reload_charge());
                total = total.saturating_sub(removed.weight());
                garbage.inlines.push(removed);
            }
        } else if let Some((hash, _)) = oldest_ref {
            if let Some(slot) = refs.get_mut(&hash) {
                reload = reload.saturating_sub(slot.reload_charge());
                let Some((freed, image)) = slot.demote() else { break };
                cancelled_decode |= !image.is_ready();
                total = total.saturating_sub(freed);
                garbage.images.push(image);
                demoted.push((hash, slot.bytes().clone()));
            }
        } else {
            break;
        }
    }
    (demoted, cancelled_decode)
}

/// Evicts oldest encoded `media:` ref entries once total cached ref bytes exceed `budget`,
/// preferring `Held` entries and skipping `pin`, `cur_frame`, and (when `protect_mounted`) mounted tiles.
pub(crate) fn evict_ref_bytes(
    refs: &mut FxHashMap<String, RefSlot>, budget: usize, pin: super::budget::Pin<'_>,
    cur_frame: Option<u64>, protect_mounted: bool, garbage: &mut MediaGarbage,
) -> (Vec<String>, bool) {
    let (mut total, mut dropped, mut cancelled_decode) = (ref_bytes(refs), Vec::new(), false);
    evict_lru_while(
        refs, &mut total, budget,
        |k, s| {
            (!pin.matches_ref(k.as_str())
                && !is_recent_frame(s.last_frame(), cur_frame)
                && !(protect_mounted && Arc::strong_count(s.live()) > 1))
                .then(|| (s.reload_charge() > 0 || s.pixel_weight() > 0, s.last_used()))
        },
        |map, hash| map.remove(&hash).map_or(0, |slot| {
            if let RefSlot::Decoded { image, .. } = &slot {
                cancelled_decode |= !image.is_ready();
            }
            let len = slot.bytes().len();
            garbage.refs.push(slot);
            dropped.push(hash);
            len
        }),
    );
    (dropped, cancelled_decode)
}
