//! Bounded thumbnail scaling, pixel-weight estimation, and explicit fetch/slot state for
//! `MediaStore`. Keeps decoded RGBA8 mip chains within a strict CPU memory budget during
//! scrolling and tab switches while preserving layout dimensions and encoded bytes for instant
//! re-decode.

use std::collections::{HashMap, hash_map::Entry};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Condvar;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use rune::{Image, ImageCache, ImageLimits, Waker};
use rustc_hash::FxHashMap;

use super::{Fetch, Fetched};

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
pub const FAVICON_MAX_PT: f32 = 32.0;

/// Maximum number of newest attachments eagerly prepared/awaited on session open
/// (`prepare_images` and `MediaStore::transcript_ready`). Bounded well below `PIXEL_BUDGET` so
/// screenshot-heavy sessions never decode off-screen images on the UI thread or self-evict.
pub(super) const PREPARE_MAX_IMAGES: usize = 6;
/// Maximum decoded thumbnail pixel budget eagerly prepared/awaited on session open.
pub(super) const PREPARE_PIXEL_BUDGET: usize = 6 << 20;

/// Maximum decoded CPU pixel bytes kept in `MediaStore` (inline + `media:` refs combined).
/// Current-frame images are always protected by `evict_pixels`, so visible tiles never flicker.
pub const PIXEL_BUDGET: usize = 12 << 20;
/// Tight warm decoded pixel ceiling kept across tab switches (`trim_on_tab_switch`): dehydrates
/// departing-tab tiles (`RefSlot::Decoded -> RefSlot::Held`) while keeping compressed `ref_bytes`
/// intact for fast switch-back and leaving destination-tab pixels pinned.
pub const TAB_SWITCH_PIXEL_BUDGET: usize = 4 << 20;
/// Tighter decoded pixel budget kept on idle rest and active-server quiet maintenance
/// (keeps 1–2 recent 2× thumbnails warm while demoting older/background tiles to `RefSlot::Held`).
pub const REST_PIXEL_BUDGET: usize = 4 << 20;
/// Maximum encoded `media:` ref bytes kept in `MediaStore` while active.
/// `refs` holds only server-backed `media:<hash>` blobs (inline/`data:` attachments live in
/// `Attachment.bytes` and are never evicted here).
pub const REF_BYTES_BUDGET: usize = 24 << 20;
/// Tighter encoded `media:` ref bytes kept at idle rest (`rest`, with current-frame and open
/// lightbox entries pinned) and on 0-tab/parked servers (`rest_pixels`). Offscreen entries
/// refetch on demand via `Media::get` / `full_load` when scrolled back or opened in lightbox.
pub const REST_REF_BYTES_BUDGET: usize = 4 << 20;
/// Cap on auxiliary metadata caches (`ref_sizes`, `shas`, and failed `Media.state` records).
pub const MAX_META_ENTRIES: usize = 256;

/// Idle grace period before `opencode-media` drains its thread-local mimalloc heap.
#[cfg(not(target_arch = "wasm32"))]
const IDLE_COLLECT_DELAY: Duration = Duration::from_secs(2);
/// Minimum interval between consecutive `rune::task::idle()` runs on `opencode-media`.
#[cfg(not(target_arch = "wasm32"))]
const IDLE_COLLECT_MIN_GAP: Duration = Duration::from_secs(30);
/// Idle lifetime after which `opencode-media` exits back to `0` OS threads.
#[cfg(not(target_arch = "wasm32"))]
const IDLE_EXIT_DELAY: Duration = Duration::from_secs(30);

/// Explicit idle-heap collection and 30 s retirement state machine for `opencode-media`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MediaIdle {
    Clean { last: Option<rune::time::Instant>, exit_at: rune::time::Instant },
    Dirty { last: Option<rune::time::Instant> },
    Cooling { last: Option<rune::time::Instant>, collect_at: rune::time::Instant, exit_at: rune::time::Instant },
}

#[cfg(not(target_arch = "wasm32"))]
enum MediaIdleEvent {
    Worked,
    Empty { now: rune::time::Instant, timed_out: bool },
}

#[cfg(not(target_arch = "wasm32"))]
enum MediaIdleStep {
    Wait(Duration),
    CollectIdle,
    Exit,
}

#[cfg(not(target_arch = "wasm32"))]
fn step_media_idle(state: &mut MediaIdle, event: MediaIdleEvent) -> MediaIdleStep {
    match (*state, event) {
        (
            MediaIdle::Clean { last, .. } | MediaIdle::Dirty { last } | MediaIdle::Cooling { last, .. },
            MediaIdleEvent::Worked,
        ) => {
            *state = MediaIdle::Dirty { last };
            MediaIdleStep::Wait(Duration::ZERO)
        }
        (MediaIdle::Dirty { last }, MediaIdleEvent::Empty { now, .. }) => {
            let exit_at = now + IDLE_EXIT_DELAY;
            let quiet = now + IDLE_COLLECT_DELAY;
            let collect_at = last.map_or(quiet, |prev| (prev + IDLE_COLLECT_MIN_GAP).max(quiet));
            if collect_at < exit_at {
                *state = MediaIdle::Cooling { last, collect_at, exit_at };
                MediaIdleStep::Wait(collect_at.saturating_duration_since(now))
            } else {
                *state = MediaIdle::Clean { last, exit_at };
                MediaIdleStep::Wait(IDLE_EXIT_DELAY)
            }
        }
        (MediaIdle::Cooling { collect_at, exit_at, .. }, MediaIdleEvent::Empty { now, timed_out }) => {
            match (!timed_out).then(|| collect_at.checked_duration_since(now)).flatten().filter(|r| !r.is_zero()) {
                Some(rem) => MediaIdleStep::Wait(rem),
                None => {
                    *state = MediaIdle::Clean { last: Some(now), exit_at };
                    MediaIdleStep::CollectIdle
                }
            }
        }
        (MediaIdle::Clean { exit_at, .. }, MediaIdleEvent::Empty { now, timed_out }) => {
            match (!timed_out).then(|| exit_at.checked_duration_since(now)).flatten().filter(|r| !r.is_zero()) {
                Some(rem) => MediaIdleStep::Wait(rem),
                None => MediaIdleStep::Exit,
            }
        }
    }
}
/// Decoded animation byte threshold above which native animated GIF/WebP/APNG images stream frames
/// on demand (frame 0 + up to 2 resident frames) instead of eagerly decoding every frame up to
/// Rune's 256 MiB cap. Small animations (`<= 4 MiB`) stay eagerly decoded for smooth playback.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const STREAM_ANIMATIONS_OVER_BYTES: u64 = 4 << 20;

/// Per-load decode limits for `session-view` animated images: native streams over 4 MiB; `wasm32`
/// has no streaming decoder so `u64::MAX` (clamped to 256 MiB) keeps scaled web animations playing.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const ANIM_STREAM_LIMITS: ImageLimits =
    ImageLimits::new().with_stream_animations_over(STREAM_ANIMATIONS_OVER_BYTES);
#[cfg(target_arch = "wasm32")]
pub(crate) const ANIM_STREAM_LIMITS: ImageLimits =
    ImageLimits::new().with_stream_animations_over(u64::MAX);

/// Maximum pixel count (width × height) for inline timeline animations kept animated via
/// `load_scaled_with_limits`. Above this (e.g. a 4K animated WebP), thumbnails decode frame 0
/// still via `load_scaled` and full animation plays on demand in the lightbox viewer.
const MAX_INLINE_ANIM_PIXELS: u64 = 2_000_000;

/// Current display scale factor for thumbnail sizing, clamped to a safe range.
pub(crate) fn display_scale() -> f32 {
    crate::scroller::device_scale().clamp(1.0, 4.0)
}

/// Target device pixel side matching `rune_image::ImageCache::load_scaled`.
pub(crate) fn target_px(size_pt: f32, scale: f32) -> u32 {
    let raw = size_pt * scale;
    if !raw.is_finite() || raw <= 1.0 { 1 } else { raw.ceil().clamp(1.0, 8192.0) as u32 }
}

/// The image's upright header dimensions without decoding its pixels.
pub(crate) fn dimensions(bytes: &[u8]) -> Option<[u32; 2]> {
    use image::ImageDecoder;
    use image::metadata::Orientation::{Rotate90, Rotate90FlipH, Rotate270, Rotate270FlipH};
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    let turned = matches!(decoder.orientation(), Ok(Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH));
    (w > 0 && h > 0).then_some(if turned { [h, w] } else { [w, h] })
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

/// Internal `Arc<[u8]>` refcount held by an inline entry's own `(bytes, image)` pair: `1` for
/// `bytes` plus `1` when `image` is a streamed animation holding `StreamMotion::bytes`.
pub(crate) fn self_byte_refs(image: &Image) -> usize {
    1 + usize::from(is_streamed_anim(image))
}

/// Actual decoded pixel weight once `image` is ready, using `Image::decoded_bytes()`. Subtracts
/// shared `encoded_bytes` for streamed animations (already counted in `Attachment.bytes` /
/// `ref_bytes` / `md_bytes`). Falls back to `fallback` while decode is still pending.
pub(crate) fn live_weight(image: &Image, encoded_bytes: usize, fallback: usize) -> usize {
    let decoded = image.decoded_bytes();
    if decoded == 0 {
        return if image.is_ready() { 0 } else { fallback };
    }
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

/// Decodes a thumbnail into `cache`, downscaling oversized rasters before mipmap generation via
/// `ImageCache::load_scaled`, and returns `(image, max_px, scaled_weight)`. SVGs (by MIME or
/// content sniff) keep `load` so small badges stay at natural 2× size; animations <= 2 MP use
/// `load_scaled_with_limits` with `ANIM_STREAM_LIMITS` so small GIF/WebP/APNGs play eagerly while
/// larger native ones stream at thumbnail scale (`wasm32` keeps scaled web animations eager).
pub(crate) fn decode_thumb(cache: &ImageCache, bytes: Arc<[u8]>, mime: &str, size: Option<[u32; 2]>, max_pt: f32, scale: f32) -> (Image, u32, usize) {
    let max_px = target_px(max_pt, scale);
    let is_svg = mime == "image/svg+xml" || is_svg_bytes(&bytes);
    let is_anim = !is_svg
        && is_animated_bytes(&bytes, mime)
        && size.is_some_and(|[w, h]| u64::from(w) * u64::from(h) <= MAX_INLINE_ANIM_PIXELS);
    let image = if is_svg {
        cache.load(bytes)
    } else if is_anim {
        cache.load_scaled_with_limits(bytes, max_pt, scale, ANIM_STREAM_LIMITS)
    } else {
        cache.load_scaled(bytes, max_pt, scale)
    };
    (image, max_px, scaled_weight(size, max_px))
}

/// Decodes an image at full source resolution for the lightbox viewer. On native, animated
/// GIF/WebP/APNG payloads use `load_with_limits` with `ANIM_STREAM_LIMITS` to stream over 4 MiB;
/// SVGs, static rasters, and `wasm32` loads use plain `load` to share cached `ImageCache` entries.
pub(crate) fn load_full(cache: &ImageCache, bytes: Arc<[u8]>) -> Image {
    #[cfg(not(target_arch = "wasm32"))]
    if !is_svg_bytes(&bytes) && is_animated_bytes(&bytes, "") {
        return cache.load_with_limits(bytes, ANIM_STREAM_LIMITS);
    }
    cache.load(bytes)
}

/// Unified per-ref entry state inside `MediaStore`.
pub(crate) enum RefSlot {
    /// Encoded bytes kept without decoded CPU pixels; re-decodes without refetching.
    Held { bytes: Arc<[u8]>, size: Option<[u32; 2]>, last_used: u64, last_frame: u64 },
    /// Decoded thumbnail pixels + encoded bytes (kept intact so lightbox/copy/drag always work).
    Decoded { image: Image, bytes: Arc<[u8]>, size: Option<[u32; 2]>, max_px: u32, weight: usize, last_used: u64, last_frame: u64 },
}

impl RefSlot {
    pub(crate) fn bytes(&self) -> &Arc<[u8]> { let (RefSlot::Held { bytes, .. } | RefSlot::Decoded { bytes, .. }) = self; bytes }
    pub(crate) fn last_used(&self) -> u64 { let (RefSlot::Held { last_used, .. } | RefSlot::Decoded { last_used, .. }) = self; *last_used }
    pub(crate) fn last_frame(&self) -> u64 { let (RefSlot::Held { last_frame, .. } | RefSlot::Decoded { last_frame, .. }) = self; *last_frame }

    pub(crate) fn size(&self) -> Option<[u32; 2]> {
        match self {
            RefSlot::Held { size, .. } => *size,
            RefSlot::Decoded { size, image, .. } => (*size).or_else(|| image.size()),
        }
    }

    pub(crate) fn pixel_weight(&self) -> usize {
        match self {
            RefSlot::Held { .. } => 0,
            RefSlot::Decoded { image, bytes, weight, .. } => live_weight(image, bytes.len(), *weight),
        }
    }

    pub(crate) fn demote(&mut self) -> Option<(usize, Image)> {
        let RefSlot::Decoded { image, bytes, size, weight, last_used, last_frame, .. } = self else { return None };
        let freed = live_weight(image, bytes.len(), *weight);
        let sz = (*size).or_else(|| image.size());
        let held = RefSlot::Held { bytes: bytes.clone(), size: sz, last_used: *last_used, last_frame: *last_frame };
        match std::mem::replace(self, held) {
            RefSlot::Decoded { image, .. } => Some((freed, image)),
            RefSlot::Held { .. } => None,
        }
    }
}

pub(crate) use super::MediaGarbage;

#[cfg(not(target_arch = "wasm32"))]
enum QueueState {
    /// Worker thread is alive and draining this LIFO stack.
    Running(Vec<String>),
    /// Worker retired after `IDLE_EXIT_DELAY` with an empty stack; next `Media::get` observes
    /// `Idle` under `queue.0` lock, steps `Running -> Ready`, and spawns a fresh worker.
    Idle,
    /// `Media` dropped or reconnected; worker exits immediately.
    Closed,
}

#[cfg(not(target_arch = "wasm32"))]
type FetchQueue = (Mutex<QueueState>, Condvar);

/// Owning handle for `opencode-media`'s LIFO queue; marks it `Closed` and wakes the worker on drop.
#[cfg(not(target_arch = "wasm32"))]
struct FetcherQueue(Arc<FetchQueue>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for FetcherQueue {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = QueueState::Closed;
        self.0.1.notify_all();
    }
}

/// Explicit lifecycle state of `Media`'s elastic `0..=1` ref-fetch worker.
#[derive(Default)]
enum FetcherState {
    #[default]
    Unset,
    Ready { fetch: Fetch },
    #[cfg(not(target_arch = "wasm32"))]
    Running { fetch: Fetch, queue: FetcherQueue },
}

enum FetcherEvent {
    SetFetch(Fetch),
    #[cfg(not(target_arch = "wasm32"))]
    Start(FetcherQueue),
    #[cfg(not(target_arch = "wasm32"))]
    WorkerExited,
}

fn step_fetcher(state: FetcherState, event: FetcherEvent) -> FetcherState {
    match (state, event) {
        (_, FetcherEvent::SetFetch(fetch)) => FetcherState::Ready { fetch },
        #[cfg(not(target_arch = "wasm32"))]
        (FetcherState::Ready { fetch }, FetcherEvent::Start(queue)) => FetcherState::Running { fetch, queue },
        #[cfg(not(target_arch = "wasm32"))]
        (FetcherState::Running { fetch, .. }, FetcherEvent::WorkerExited) => FetcherState::Ready { fetch },
        #[cfg(not(target_arch = "wasm32"))]
        (state, FetcherEvent::Start(_) | FetcherEvent::WorkerExited) => state,
    }
}

/// Ref fetches on one LIFO worker thread so the newest (bottom of transcript) image lands first.
#[derive(Default)]
pub struct Media {
    fetcher: std::cell::RefCell<FetcherState>,
    pub(super) state: Arc<Mutex<FxHashMap<String, Fetched>>>,
    pub(super) landed: Arc<AtomicBool>,
}

impl Media {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, FxHashMap<String, Fetched>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn set_fetch(&mut self, fetch: Fetch) {
        let mut f = self.fetcher.borrow_mut();
        *f = step_fetcher(std::mem::take(&mut *f), FetcherEvent::SetFetch(fetch));
        // Clear any in-flight `Loading` markers whose old worker was retired on reconnect so the
        // next ask re-queues them against the new fetch callback instead of stalling forever.
        self.lock_state().retain(|_, v| !matches!(v, Fetched::Loading));
    }

    pub fn get(&self, hash: &str, waker: Option<&Waker>) -> Fetched {
        let mut state = self.lock_state();
        if let Some(f) = state.get(hash) { return f.clone(); }
        let fetch = {
            let f = self.fetcher.borrow();
            match &*f {
                FetcherState::Unset => { drop(state); return Fetched::Failed("no server".into()); }
                FetcherState::Ready { fetch } => fetch.clone(),
                #[cfg(not(target_arch = "wasm32"))]
                FetcherState::Running { fetch, .. } => fetch.clone(),
            }
        };
        state.insert(hash.to_owned(), Fetched::Loading);
        drop(state);

        #[cfg(target_arch = "wasm32")]
        {
            let (state, landed, hash) = (self.state.clone(), self.landed.clone(), hash.to_owned());
            let wake = waker.cloned().unwrap_or_else(|| Arc::new(|| {}));
            rune::task::spawn("opencode-media", move || fetch_into_state(&fetch, hash, &state, &landed, &wake)).ok();
            Fetched::Loading
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut f = self.fetcher.borrow_mut();
            if let FetcherState::Running { queue, .. } = &*f {
                let mut guard = queue.0.0.lock().unwrap_or_else(|e| e.into_inner());
                if let QueueState::Running(stack) = &mut *guard {
                    stack.push(hash.to_owned());
                    drop(guard);
                    queue.0.1.notify_one();
                    return Fetched::Loading;
                }
                drop(guard);
                *f = step_fetcher(std::mem::take(&mut *f), FetcherEvent::WorkerExited);
            }
            let q = Arc::new((Mutex::new(QueueState::Running(vec![hash.to_owned()])), Condvar::new()));
            let wake = waker.cloned().unwrap_or_else(|| Arc::new(|| {}));
            if spawn_fetcher(q.clone(), self.state.clone(), self.landed.clone(), fetch, wake) {
                *f = step_fetcher(std::mem::take(&mut *f), FetcherEvent::Start(FetcherQueue(q)));
                Fetched::Loading
            } else {
                let err = Fetched::Failed("media worker unavailable".into());
                self.lock_state().insert(hash.to_owned(), err.clone());
                err
            }
        }
    }

    pub(super) fn has_ready(&self) -> bool { self.lock_state().values().any(|v| matches!(v, Fetched::Ready(_))) }

    /// Drops fetched-but-unconsumed `Fetched::Ready` bytes that never entered `refs` (for example
    /// when a row scrolled away or a tab switched before the HTTP fetch completed), bounds stale
    /// `Fetched::Failed` entries to `MAX_META_ENTRIES`, and shrinks excess bucket capacity.
    pub(super) fn prune_orphaned_ready(&self, refs: &FxHashMap<String, RefSlot>, pin: super::budget::Pin<'_>, garbage: &mut MediaGarbage) {
        let mut state = self.lock_state();
        garbage.fetched.extend(state.extract_if(|hash, v| matches!(v, Fetched::Ready(_)) && !pin.matches_ref(hash) && !refs.contains_key(hash)).map(|(_, v)| v));
        let _ = cap_matching(&mut state, MAX_META_ENTRIES, |v| matches!(v, Fetched::Failed(_)));
        shrink_map(&mut state, 16);
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct MediaExitGuard<'a>(&'a FetchQueue);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for MediaExitGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*st, QueueState::Running(_)) {
            *st = QueueState::Idle;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_fetcher(
    queue: Arc<FetchQueue>,
    state: Arc<Mutex<FxHashMap<String, Fetched>>>,
    landed: Arc<AtomicBool>,
    fetch: Fetch,
    wake: Waker,
) -> bool {
    std::thread::Builder::new().name("opencode-media".into()).spawn(move || {
        let _exit_guard = MediaExitGuard(&queue);
        let mut idle = MediaIdle::Clean { last: None, exit_at: rune::time::now() + IDLE_EXIT_DELAY };
        loop {
            let hash = {
                let mut st = queue.0.lock().unwrap_or_else(|e| e.into_inner());
                let mut timed_out = false;
                loop {
                    let stack = match &mut *st {
                        QueueState::Running(stack) => stack,
                        QueueState::Idle | QueueState::Closed => return,
                    };
                    if let Some(hash) = stack.pop() {
                        if stack.is_empty() && stack.capacity() > 64 {
                            stack.shrink_to(16);
                        }
                        let _ = step_media_idle(&mut idle, MediaIdleEvent::Worked);
                        break hash;
                    }
                    let step = step_media_idle(
                        &mut idle,
                        MediaIdleEvent::Empty { now: rune::time::now(), timed_out },
                    );
                    timed_out = false;
                    match step {
                        MediaIdleStep::CollectIdle => {
                            // Release the queue mutex before draining this thread's mimalloc heap
                            // so UI pushes never block on allocator collection.
                            drop(st);
                            rune::task::idle();
                            st = queue.0.lock().unwrap_or_else(|e| e.into_inner());
                        }
                        MediaIdleStep::Wait(rem) => {
                            let (guard, wait) = queue.1.wait_timeout(st, rem).unwrap_or_else(|e| e.into_inner());
                            st = guard;
                            timed_out = wait.timed_out();
                        }
                        MediaIdleStep::Exit => {
                            *st = QueueState::Idle;
                            drop(st);
                            rune::task::idle();
                            return;
                        }
                    }
                }
            };
            fetch_into_state(&fetch, hash, &state, &landed, &wake);
        }
    }).is_ok()
}

fn fetch_into_state(fetch: &Fetch, hash: String, state: &Mutex<FxHashMap<String, Fetched>>, landed: &AtomicBool, wake: &Waker) {
    let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fetch(&hash))) {
        Ok(Ok(bytes)) => Fetched::Ready(bytes.into()),
        Ok(Err(e)) => Fetched::Failed(e),
        Err(_) => Fetched::Failed("image fetch panicked".into()),
    };
    state.lock().unwrap_or_else(|e| e.into_inner()).insert(hash, result);
    landed.store(true, Ordering::Release);
    wake();
}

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
    images: &mut FxHashMap<(usize, usize), super::InlineEntry>,
    refs: &FxHashMap<String, RefSlot>,
    media_state: &Mutex<FxHashMap<String, Fetched>>,
    garbage: &mut MediaGarbage,
) {
    if images.is_empty() {
        return;
    }
    let needs_ref_scan = !refs.is_empty()
        && images.values().any(|e| {
            let own = self_byte_refs(&e.prepared.image);
            let c = Arc::strong_count(&e.prepared.bytes);
            c > own && c <= own + 3
        });
    if !needs_ref_scan {
        garbage.inlines.extend(
            images.extract_if(|_, e| Arc::strong_count(&e.prepared.bytes) <= self_byte_refs(&e.prepared.image)).map(|(_, e)| e),
        );
        return;
    }
    let state = media_state.lock().unwrap_or_else(|e| e.into_inner());
    garbage.inlines.extend(
        images
            .extract_if(|_, e| {
                let own = self_byte_refs(&e.prepared.image);
                let count = Arc::strong_count(&e.prepared.bytes);
                if count <= own { return true; }
                let own_id = is_streamed_anim(&e.prepared.image).then(|| e.prepared.image.id());
                let (mut in_refs, mut ref_streamed) = (0usize, 0usize);
                for s in refs.values().filter(|s| Arc::ptr_eq(s.bytes(), &e.prepared.bytes)) {
                    in_refs += 1;
                    if let RefSlot::Decoded { image, .. } = s && is_streamed_anim(image) && own_id != Some(image.id()) {
                        ref_streamed += 1;
                    }
                }
                if in_refs == 0 { return false; }
                let in_ready = state.values().filter(|v| matches!(v, Fetched::Ready(b) if Arc::ptr_eq(b, &e.prepared.bytes))).count();
                count <= own + in_refs + ref_streamed + in_ready
            })
            .map(|(_, e)| e),
    );
}

/// Looks up an inline entry whose SHA-256 matches `hash`, removing it on transfer when no
/// external `Attachment` still owns its bytes so `images` and `refs` do not pin each other.
pub(crate) fn take_inline_copy(
    images: &mut FxHashMap<(usize, usize), super::InlineEntry>,
    shas: &mut FxHashMap<rune::ImageId, String>,
    hash: &str,
) -> Option<super::PreparedImage> {
    use sha2::{Digest, Sha256};
    cap_map(shas);
    let key = images.iter().find_map(|(&k, e)| {
        let digest = shas
            .entry(e.prepared.image.id())
            .or_insert_with(|| format!("{:x}", Sha256::digest(&e.prepared.bytes)));
        (digest == hash).then_some(k)
    })?;
    match images.entry(key) {
        Entry::Occupied(occ) => {
            if Arc::strong_count(&occ.get().prepared.bytes) <= self_byte_refs(&occ.get().prepared.image) {
                let e = occ.remove();
                shas.remove(&e.prepared.image.id());
                Some(e.prepared)
            } else {
                Some(occ.get().prepared.clone())
            }
        }
        Entry::Vacant(_) => None,
    }
}

/// Shrinks `MediaStore`'s auxiliary hash tables back toward `floor`.
pub(crate) fn shrink_store_tables(
    images: &mut FxHashMap<(usize, usize), super::InlineEntry>,
    refs: &mut FxHashMap<String, RefSlot>,
    ref_sizes: &mut FxHashMap<String, [u32; 2]>,
    shas: &mut FxHashMap<rune::ImageId, String>,
    floor: usize,
) {
    shrink_map(images, floor);
    shrink_map(refs, floor);
    shrink_map(ref_sizes, floor);
    shrink_map(shas, floor);
}

/// Thumbnail target logical size for a slice of attachments (320 pt for a lone image tile,
/// matching `thumbnail_size`; 480 pt for multi-image bento grids).
fn shown_in_slice(files: &[opencode_kit::model::Attachment]) -> usize {
    files.iter().filter(|f| super::shows(std::slice::from_ref(f))).count()
}

pub(crate) fn slice_max_pt(files: &[opencode_kit::model::Attachment]) -> f32 {
    if shown_in_slice(files) == 1 { SINGLE_THUMB_MAX_PT } else { THUMB_MAX_PT }
}

/// Thumbnail target logical size across an assistant message's tool parts (320 pt only when the
/// whole message holds 1 shown image, since sibling tool calls merge into one bento gallery).
pub(crate) fn assistant_max_pt(parts: &[opencode_kit::model::Part]) -> f32 {
    let count: usize = parts.iter().filter_map(|p| match p { opencode_kit::model::Part::Tool(t) => Some(shown_in_slice(t.files())), _ => None }).sum();
    if count == 1 { SINGLE_THUMB_MAX_PT } else { THUMB_MAX_PT }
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

/// Total retained encoded bytes across `media:` ref slots.
pub(crate) fn ref_bytes(refs: &FxHashMap<String, RefSlot>) -> usize { refs.values().map(|s| s.bytes().len()).sum() }

/// Evicts least-recently-used decoded thumbnails across `images` and `refs` until total decoded
/// pixel weight fits `budget`, never evicting `pin` or any image touched on `cur_frame`.
pub(crate) fn evict_pixels(
    images: &mut FxHashMap<(usize, usize), super::InlineEntry>, refs: &mut FxHashMap<String, RefSlot>,
    budget: usize, pin: super::budget::Pin<'_>, cur_frame: Option<u64>, garbage: &mut MediaGarbage,
) -> Vec<(String, Arc<[u8]>)> {
    let mut total = pixel_bytes(images, refs);
    let mut demoted = Vec::new();
    while total > budget {
        let oldest_inline = images.iter()
            .filter(|(k, e)| !pin.matches_inline(**k) && !is_recent_frame(e.last_frame, cur_frame))
            .min_by_key(|(_, e)| e.last_used).map(|(&k, e)| (k, e.last_used));
        let oldest_ref = refs.iter()
            .filter(|(k, s)| s.pixel_weight() > 0 && !pin.matches_ref(k.as_str()) && !is_recent_frame(s.last_frame(), cur_frame))
            .min_by_key(|(_, s)| s.last_used()).map(|(k, s)| (k.clone(), s.last_used()));
        if let Some((k, ti)) = oldest_inline
            && oldest_ref.as_ref().is_none_or(|(_, tr)| ti <= *tr)
        {
            if let Some(removed) = images.remove(&k) {
                total = total.saturating_sub(removed.weight());
                garbage.inlines.push(removed);
            }
        } else if let Some((hash, _)) = oldest_ref {
            if let Some(slot) = refs.get_mut(&hash)
                && let Some((freed, image)) = slot.demote()
            {
                total = total.saturating_sub(freed);
                garbage.images.push(image);
                demoted.push((hash, slot.bytes().clone()));
            }
        } else {
            break;
        }
    }
    demoted
}

/// Evicts oldest encoded `media:` ref entries once total cached ref bytes exceed `budget`,
/// preferring `Held` entries and never evicting `pin` or any entry touched on `cur_frame`.
pub(crate) fn evict_ref_bytes(
    refs: &mut FxHashMap<String, RefSlot>, budget: usize, pin: super::budget::Pin<'_>,
    cur_frame: Option<u64>, garbage: &mut MediaGarbage,
) -> Vec<String> {
    let mut total = ref_bytes(refs);
    let mut dropped = Vec::new();
    evict_lru_while(
        refs, &mut total, budget,
        |k, s| (!pin.matches_ref(k.as_str()) && !is_recent_frame(s.last_frame(), cur_frame)).then(|| (s.pixel_weight() > 0, s.last_used())),
        |map, hash| map.remove(&hash).map_or(0, |slot| {
            let len = slot.bytes().len();
            garbage.refs.push(slot);
            dropped.push(hash);
            len
        }),
    );
    dropped
}
