//! Media on attachments: `media:` ref fetches on a worker thread, scaled thumbnail handles, and
//! a byte-budgeted LRU cache behind a transcript's thumbnails.

pub mod bento;
mod budget;
mod cache;
pub mod drag;
pub mod markdown;
pub mod menu;
mod sniff;
pub mod viewer;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune::{Color, El, Image, ImageCache, SurfaceFit, TextStyle, Waker, col, el, row, text};

use opencode_kit::model::{Attachment, Message, Transcript};

use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;

use budget::{
    GLOBAL_PIXEL_BUDGET, GLOBAL_REF_BYTES_BUDGET, PARKED_PIXEL_BUDGET, PeerScope, Pin, Residency,
    StoreSlot, ViewingPin,
};
pub use budget::{MediaBytes, stream_sources, total_bytes};
pub use cache::Media;
use cache::{
    PIXEL_BUDGET, REF_BYTES_BUDGET, RefSlot, Retention, SINGLE_THUMB_MAX_PT, THUMB_MAX_PT, Thumb,
    TileKey, assistant_max_pt, cap_map, decode_thumb, dimensions, display_scale, load_full, scaled_weight,
    slice_max_pt, target_px,
};
pub use drag::{Dragged, draggable};
pub use viewer::{Strip, Viewing, opens, poll, shown, view_image, viewer};

/// Newest message window checked by `transcript_ready` (matches `session_pages::LATEST`).
pub const LATEST: usize = 12;

const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);

/// `outline-photo` (`icons/catalog.ts`), shown inside a failed image tile
/// (`packages/session-ui/src/tools/tool-result-images.tsx:86-93`, `message-content.tsx`).
pub(crate) static OUTLINE_PHOTO: rune::Icon = rune::Icon {
    name: "outline-photo",
    view: 14.0,
    body: r#"<path d="M11.6666 11.6666L8.16663 8.16663L6.99997 9.33332L4.66663 6.99998L2.1583 9.50832M2.04163 2.04165H11.9583V11.9583H2.04163V2.04165ZM9.33332 5.24998C9.33332 5.81377 8.87629 6.27081 8.31244 6.27081C7.74866 6.27081 7.29163 5.81377 7.29163 5.24998C7.29163 4.68619 7.74866 4.22915 8.31244 4.22915C8.87629 4.22915 9.33332 4.68619 9.33332 5.24998Z" stroke="currentColor" stroke-linecap="square"/>"#,
};

/// Decoded image cache, `media:` ref fetcher, and active image lightbox state.
pub struct MediaStore {
    pub(crate) videos: crate::video::Clips,
    pub(crate) audio: crate::media::audio::AudioClips,
    pub(crate) media_ui: crate::media::UiState,
    /// The image open in the viewer (decoded at full resolution on demand).
    pub viewing: Option<Viewing>,
    /// The open image's zoom and pan.
    pub zoom: rune_kit::ImageZoom,
    pub waker: Option<Waker>,
    cache: RefCell<Option<cache::WindowCache>>,
    upgrades: cache::Upgrades,
    /// `media:<hash>` refs: fetched once, decoded to thumbnail size, bounded by LRU budgets.
    pub media: Media,
    /// Pictures for markdown in replies: images and link favicons.
    pub markdown: Rc<markdown::MdStore>,
    /// Weakly registered in the UI-thread cross-store budget coordinator (`budget.rs`).
    slot: Rc<StoreSlot>,
}

impl Default for MediaStore {
    fn default() -> Self {
        let media = Media::default();
        let markdown = Rc::new(markdown::MdStore::default());
        let slot = StoreSlot::new(media.state.clone(), markdown.clone());
        Self { videos: Default::default(), audio: Default::default(), media_ui: Default::default(), viewing: None, zoom: Default::default(), waker: None, cache: RefCell::default(), upgrades: cache::Upgrades::default(), media, markdown, slot }
    }
}

pub(super) struct InlineEntry {
    pub(super) prepared: PreparedImage,
    pub(super) last_used: u64,
    pub(super) last_frame: u64,
}

impl InlineEntry {
    pub(super) fn weight(&self) -> usize {
        self.prepared.weight()
    }
}

/// Evicted decoded pixel handles and encoded blobs batched for off-UI-thread deallocation.
#[derive(Default)]
pub(crate) struct MediaGarbage {
    pub(crate) images: Vec<Image>,
    pub(crate) inlines: Vec<InlineEntry>,
    pub(crate) refs: Vec<RefSlot>,
    pub(crate) fetched: Vec<Fetched>,
}

impl MediaGarbage {
    pub(crate) fn is_empty(&self) -> bool {
        self.images.is_empty() && self.inlines.is_empty() && self.refs.is_empty() && self.fetched.is_empty()
    }
}

pub(super) fn drop_media_garbage(garbage: MediaGarbage) {
    if !garbage.is_empty() { opencode_ui::drop_off_ui(garbage); }
}

/// Header dimensions are available before decode; the same handle crosses from prefetch to view.
#[derive(Clone)]
pub struct PreparedImage {
    bytes: Arc<[u8]>,
    pub image: Image,
    size: Option<[u32; 2]>,
    thumb: Thumb,
}

impl PreparedImage {
    fn with_size(cache: &ImageCache, bytes: Arc<[u8]>, mime: &str, size: Option<[u32; 2]>, max_pt: f32, scale: f32, display: Retention) -> Self {
        let (image, thumb) = decode_thumb(cache, &bytes, mime, size, max_pt, scale, display);
        Self { bytes, image, size, thumb }
    }
    pub fn handle(&self) -> Image { self.image.clone() }
    pub fn weight(&self) -> usize {
        // Decoded RGBA mip chain (or pre-decode scaled estimate); encoded bytes are counted separately.
        self.thumb.weight(&self.image, self.bytes.len())
    }
    pub fn wait(&self) { self.image.wait().ok(); }
}

fn each_attachment_slice_rev(messages: &[Message], mut visit: impl FnMut(&[Attachment], f32)) {
    use opencode_kit::model::{Part, user_files};
    for m in messages.iter().rev() {
        match m {
            Message::User { id, .. } => {
                let files = user_files(id);
                visit(&files, slice_max_pt(&files));
            }
            Message::Assistant(a) => {
                let max_pt = assistant_max_pt(&a.parts);
                for p in a.parts.iter().rev() {
                    if let Part::Tool(t) = p {
                        visit(t.files(), max_pt);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Called only on the page worker. Newest attachments first, decoded at thumbnail scale and
/// bounded so page prefetch never spikes CPU RAM; older history stays demand-loaded.
pub fn prepare_images(messages: &[Message], cache: &ImageCache) -> Vec<PreparedImage> {
    let scale = display_scale();
    let display = cache::WindowCache::page_display(cache);
    let mut prepared = Vec::new();
    let mut weight = 0usize;
    each_attachment_slice_rev(messages, |files, max_pt| {
        let max_px = target_px(max_pt, scale);
        for f in files.iter().rev() {
            if !decodable(&f.mime) || f.media.is_some() || f.bytes.is_empty() || prepared.len() >= cache::PREPARE_MAX_IMAGES {
                continue;
            }
            let size = dimensions(&f.bytes);
            let w = scaled_weight(size, max_px);
            if !prepared.is_empty() && weight + w > cache::PREPARE_PIXEL_BUDGET { continue; }
            weight += w;
            prepared.push(PreparedImage::with_size(cache, f.bytes.clone(), &f.mime, size, max_pt, scale, display));
        }
    });
    prepared
}

/// How many decodable images a page carries inline, and their encoded bytes.
pub fn inline_images(messages: &[Message]) -> (usize, usize) {
    let (mut count, mut bytes) = (0, 0);
    each_attachment_slice_rev(messages, |files, _| {
        for f in files.iter().filter(|f| decodable(&f.mime) && f.media.is_none()) {
            count += 1;
            bytes += f.bytes.len();
        }
    });
    (count, bytes)
}

/// Reads a `media:` ref's bytes (`Server::media` live; a stub in tests).
pub type Fetch = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

/// Result of querying or starting an on-demand full-resolution lightbox load.
pub(crate) enum FullLoad {
    Image(Image),
    Fetching,
    Unavailable,
}

/// Where a ref's bytes are.
#[derive(Clone, Debug, PartialEq)]
pub enum Fetched {
    Loading,
    Ready(Arc<[u8]>),
    Failed(String),
    /// Handed to the image cache, which holds the pixels now.
    Decoded,
}

/// What the cache decodes (the image types Desktop's `<img>` shows, `util/src/artifact.ts`);
/// other types show as a named chip. GIF, WebP and APNG animate.
pub fn decodable(mime: &str) -> bool {
    matches!(mime, "image/png" | "image/apng" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp" | "image/avif" | "image/bmp" | "image/x-icon" | "image/vnd.microsoft.icon" | "image/svg+xml")
}

impl MediaStore {
    /// Advances the render-frame epoch once per view pass so eviction never drops images touched
    /// in the current frame, and restores `Active` residency when a parked server renders again.
    pub fn begin_frame(&self) {
        if let Some(cache) = self.cache.borrow_mut().as_mut() { cache.sync(); }
        self.slot.clock.begin_frame();
        self.markdown.begin_frame();
    }

    /// Parks a swapped-out server store: closes any open full-resolution lightbox, clears frozen
    /// render-frame protection so background frames can yield, and trims to the parked warm floor.
    pub fn park(&mut self) {
        if self.slot.clock.park() {
            self.markdown.set_residency(Residency::Parked);
            self.clear_viewing();
            self.slot.trim_parked(&self.media);
        }
    }

    /// Closes any open lightbox, dropping its full-resolution image off the UI thread.
    pub fn clear_viewing(&mut self) {
        if let Some(viewing) = self.viewing.take() {
            opencode_ui::drop_off_ui(viewing);
        }
    }

    /// Whether tab-switch eviction needs pins for pixels, reload handles or encoded refs.
    pub fn needs_tab_switch_pins(&self) -> bool {
        self.slot.needs_tab_switch_pins(&self.media)
    }

    /// Shared `rune::ImageCache` for this store and the server's page workers so identical
    /// attachment bytes decode once across prefetch and timeline (`MdStore` keeps its own cache
    /// with a version-bumping waker for markdown rows).
    pub fn image_cache(&self) -> Arc<ImageCache> {
        self.cache.borrow_mut()
            .get_or_insert_with(|| cache::WindowCache::new(self.waker.clone().unwrap_or_else(|| Arc::new(|| {}))))
            .images.clone()
    }

    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker.clone());
        *self.cache.borrow_mut() = Some(cache::WindowCache::new(waker.clone()));
        self.markdown.set_waker(waker);
    }

    /// True while any inline timeline video or audio clip is loading, playing, scrubbing, or
    /// awaiting overlay auto-hide (O(1) when no media clips are mounted).
    #[inline]
    pub fn has_active_playback(&self) -> bool {
        self.videos.has_active_work() || self.audio.has_active_work()
    }

    /// Rebuild memoized rows when a ref, Markdown image or larger tile lands.
    pub fn poll(&self) -> bool {
        self.media.landed.swap(false, Ordering::AcqRel) | self.markdown.poll() | self.upgrades.poll(self)
    }

    /// A story controls byte arrival with the replay clock, then uses the real decoder.
    pub fn fixture_media(&self, hash: &str, bytes: Option<Vec<u8>>) {
        let ready = bytes.is_some();
        self.media.state.lock().unwrap_or_else(|e| e.into_inner()).insert(hash.into(), bytes.map_or(Fetched::Loading, |b| Fetched::Ready(b.into())));
        if ready {
            let f = Attachment { mime: "image/png".into(), media: Some(hash.into()), ..Default::default() };
            if let Some(img) = self.image(&f) { img.wait().ok(); }
        }
    }

    /// Start uncached/ref reads in the newest visible window, matching `prepare_images`'s
    /// newest-first cap and pixel budget so excess screenshots stay demand-loaded on mount
    /// instead of hashing on the UI thread or self-evicting `PIXEL_BUDGET` while opening.
    pub fn transcript_ready(&self, t: &Transcript) -> bool {
        let scale = display_scale();
        let (mut ready, mut checked, mut weight) = (true, 0usize, 0usize);
        let window = &t.messages[t.messages.len().saturating_sub(LATEST)..];
        each_attachment_slice_rev(window, |files, max_pt| {
            let max_px = target_px(max_pt, scale);
            for f in files.iter().rev() {
                if !decodable(&f.mime) || (f.media.is_none() && f.bytes.is_empty()) || checked >= cache::PREPARE_MAX_IMAGES {
                    continue;
                }
                let w = scaled_weight(self.natural_size(f), max_px);
                if checked > 0 && weight + w > cache::PREPARE_PIXEL_BUDGET { continue; }
                checked += 1;
                weight += w;
                ready &= self.image_sized(f, max_pt).is_some_and(|i| i.is_ready())
                    || matches!(self.fetched(f), Some(Fetched::Failed(_)));
            }
        });
        ready
    }

    fn viewing_pin(&self) -> ViewingPin<'_> { ViewingPin::from_viewing(self.viewing.as_ref()) }

    /// Enforces active-session LRU budgets (or parked warm floor for parked background servers).
    pub fn trim_active(&self) { self.slot.trim_active(&self.media, self.viewing_pin()); }

    /// Trims decoded pixels + offscreen refetchable encoded bytes down to rest budgets.
    pub fn rest(&self) {
        if self.slot.clock.is_parked() { self.rest_pixels(); return; }
        self.slot.trim_rest(&self.media, self.viewing_pin());
    }

    /// Dehydrates departing-tab pixels on tab switch while pinning `pinned` + incoming tab entries.
    pub fn trim_on_tab_switch(&self, pinned: &[Attachment], ref_hashes: Option<&HashSet<String>>, inline_keys: Option<&HashSet<(usize, usize)>>) {
        let pin = self.viewing_pin().set(pinned, ref_hashes, inline_keys);
        self.slot.trim_on_tab_switch(&self.media, pin);
    }

    /// Quiet 5-minute maintenance: trim cold pixels, off-tab refs and native offscreen Markdown sources.
    pub fn trim_maintenance(&self, pinned: &[Attachment], active_ref_hashes: &HashSet<String>) {
        self.slot.trim_maintenance(&self.media, self.viewing_pin(), pinned, active_ref_hashes);
    }

    /// Drops all decoded CPU pixels across inline, `media:` refs, and markdown pictures.
    pub fn rest_pixels(&self) { self.slot.rest_pixels(&self.media); }

    /// `wasm32` tab-hide reclaim: demotes all decoded CPU thumbnail pixels to `0 B`
    /// (`RefSlot::Decoded -> Held`), retains compressed `ref_bytes` only for the active session
    /// up to `1 MiB`, and releases evicted buffers synchronously.
    #[cfg(target_arch = "wasm32")]
    pub fn rest_hidden(&self, pinned: &[Attachment], active_ref_hashes: &HashSet<String>, keep_active_bytes: bool) {
        self.slot.rest_hidden(&self.media, self.viewing_pin(), pinned, active_ref_hashes, keep_active_bytes);
    }

    /// Transitions `wasm32` media caches from `Hidden -> Visible` on `visibility(true)`, bumping
    /// `media`/`markdown` versions when resuming from hidden so views re-decode cleanly.
    #[cfg(target_arch = "wasm32")]
    pub fn resume_visible(&self) -> bool { self.slot.resume_visible(&self.media) }

    /// Version fingerprint of rendered media content, unaffected by cache trims.
    pub fn content_stamp(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        (self.markdown.version(), self.videos.version(), self.audio.version(), self.media_ui.version(), self.media.version(), self.viewing.as_ref().map(|v| v.id.as_str())).hash(&mut h);
        h.finish()
    }

    pub fn adopt(&self, prepared: &[PreparedImage]) {
        if prepared.is_empty() { return; }
        #[cfg(target_arch = "wasm32")]
        if self.slot.is_hidden() { return; }
        let mut images = self.slot.images.borrow_mut();
        images.retain(|_, e| Arc::strong_count(&e.prepared.bytes) > e.prepared.self_byte_refs());
        let (parked, now) = (self.slot.clock.is_parked(), self.slot.clock.next_tick());
        for p in prepared {
            let mut p = p.clone();
            let key = (p.bytes.as_ptr() as usize, p.bytes.len());
            match images.entry(key) {
                Entry::Occupied(mut e) => {
                    let old = &e.get().prepared;
                    if old.image.id() == p.image.id() && Arc::ptr_eq(&old.bytes, &p.bytes) {
                        p = old.clone();
                    } else {
                        self.upgrades.request(|| TileKey::Inline(key), &mut p.image, &mut p.thumb, &old.image, &old.thumb);
                    }
                    let last_frame = e.get().last_frame;
                    e.insert(InlineEntry { prepared: p, last_used: now, last_frame });
                }
                Entry::Vacant(v) => {
                    v.insert(InlineEntry { prepared: p, last_used: now, last_frame: 0 });
                }
            }
        }
        drop(images);
        self.evict_pixels(if parked { PARKED_PIXEL_BUDGET } else { PIXEL_BUDGET }, Pin::None);
    }

    fn known_size(&self, f: &Attachment, include_decoded: bool) -> Option<[u32; 2]> {
        match &f.media {
            Some(hash) => self.slot.ref_sizes.borrow().get(hash).copied().or_else(|| self.slot.refs.borrow().get(hash).and_then(|s| s.size())),
            None => self.slot.images.borrow().get(&(f.bytes.as_ptr() as usize, f.bytes.len()))
                .and_then(|e| e.prepared.size.or_else(|| include_decoded.then(|| e.prepared.image.size()).flatten()))
                .or_else(|| dimensions(&f.bytes)),
        }
    }

    /// The image's own shape at most 320×240 points (2× pixels). A ref's shape is known once its
    /// bytes land; until then it holds a 160×120 box.
    pub fn thumbnail_size(&self, f: &Attachment) -> (f32, f32) {
        self.known_size(f, true).map_or((160.0, 120.0), |[w, h]| fit(w as f32 / 2.0, h as f32 / 2.0, 320.0, 240.0))
    }

    /// Natural pixel dimensions from the image header, if known, for the lightbox viewer.
    pub(crate) fn natural_size(&self, f: &Attachment) -> Option<[u32; 2]> { self.known_size(f, false) }

    /// Where `media:` refs' bytes come from.
    pub fn set_fetch(&mut self, fetch: Fetch) { self.media.set_fetch(fetch); self.slot.can_refetch.set(true); }

    /// Decoded thumbnail handle for `a` at default gallery scale (`THUMB_MAX_PT`).
    pub fn image(&self, a: &Attachment) -> Option<Image> { self.image_sized(a, THUMB_MAX_PT) }

    /// Decoded thumbnail handle for `a`, scaled to fit `max_pt` logical points at the current
    /// display scale so CPU RAM never holds full 4K/5K RGBA mip chains for small timeline tiles.
    pub fn image_sized(&self, a: &Attachment, max_pt: f32) -> Option<Image> {
        #[cfg(target_arch = "wasm32")]
        if self.slot.is_hidden() { return None; }
        if !decodable(&a.mime) {
            return None;
        }
        let scale = display_scale();
        let wanted_px = target_px(max_pt, scale);
        // Opening polls run outside the view scope. Use this window's last frame tier.
        let display = match crate::style::render_tier() {
            Some(_) => Retention::current(),
            None => self.cache.borrow().as_ref().map_or(Retention::Cpu, |c| c.display),
        };
        let now = self.slot.clock.next_tick();
        let cur_frame = self.slot.clock.protect_frame().unwrap_or(0);

        if let Some(hash) = &a.media {
            let hit = {
                let mut refs = self.slot.refs.borrow_mut();
                refs.get_mut(hash).map(|slot| match slot {
                    RefSlot::Decoded { image, thumb, last_used, last_frame, .. } if thumb.covers(wanted_px, display) => {
                        *last_used = now;
                        *last_frame = cur_frame;
                        (thumb.shown(image), false)
                    }
                    RefSlot::Decoded { bytes, size, .. } | RefSlot::Held { bytes, size, .. } => {
                        let (bytes, size) = (bytes.clone(), *size);
                        let (mut img, mut thumb) = decode_thumb(&self.image_cache(), &bytes, &a.mime, size, max_pt, scale, display);
                        if let RefSlot::Decoded { image, thumb: old, .. } = slot {
                            self.upgrades.request(|| TileKey::Ref(hash.clone()), &mut img, &mut thumb, image, old);
                        }
                        let shown = thumb.shown(&img);
                        *slot = RefSlot::Decoded { image: img, bytes, size, thumb, last_used: now, last_frame: cur_frame };
                        self.media.state.lock().unwrap_or_else(|e| e.into_inner()).insert(hash.clone(), Fetched::Decoded);
                        (shown, true)
                    }
                })
            };
            if let Some((img, decoded)) = hit {
                if decoded { self.evict_pixels(PIXEL_BUDGET, Pin::Ref(hash)); }
                return Some(img);
            }
            let finish_ref = |img: Image, size: Option<[u32; 2]>, bytes: Arc<[u8]>, thumb: Thumb| {
                let shown = thumb.shown(&img);
                self.slot.refs.borrow_mut().insert(hash.to_owned(), RefSlot::Decoded { image: img, bytes, size, thumb, last_used: now, last_frame: cur_frame });
                if let Some(size) = size {
                    let mut sizes = self.slot.ref_sizes.borrow_mut();
                    cap_map(&mut sizes);
                    sizes.insert(hash.to_owned(), size);
                }
                self.media.state.lock().unwrap_or_else(|e| e.into_inner()).insert(hash.to_owned(), Fetched::Decoded);
                self.evict_pixels(PIXEL_BUDGET, Pin::Ref(hash));
                self.evict_ref_bytes(REF_BYTES_BUDGET, Pin::Ref(hash), true);
                Some(shown)
            };
            if let Some(p) = self.inline_copy(hash) {
                // Upgrade composer-sized thumbnails (160 pt) to timeline resolution when adopted.
                let (mut img, mut thumb) = if p.thumb.covers(wanted_px, display) {
                    (p.image.clone(), p.thumb.clone())
                } else {
                    decode_thumb(&self.image_cache(), &p.bytes, &a.mime, p.size, max_pt, scale, display)
                };
                self.upgrades.request(|| TileKey::Ref(hash.clone()), &mut img, &mut thumb, &p.image, &p.thumb);
                return finish_ref(img, p.size, p.bytes, thumb);
            }
            let Fetched::Ready(bytes) = self.media.get(hash, self.waker.as_ref()) else {
                return None;
            };
            #[cfg(not(target_arch = "wasm32"))]
            let size = self.slot.ref_sizes.borrow().get(hash).copied().or_else(|| dimensions(&bytes));
            #[cfg(target_arch = "wasm32")]
            let size = dimensions(&bytes);
            let (img, thumb) = decode_thumb(&self.image_cache(), &bytes, &a.mime, size, max_pt, scale, display);
            return finish_ref(img, size, bytes, thumb);
        }

        if a.bytes.is_empty() {
            return None;
        }
        let key = (a.bytes.as_ptr() as usize, a.bytes.len());
        if let Some(entry) = self.slot.images.borrow_mut().get_mut(&key)
            && entry.prepared.thumb.covers(wanted_px, display)
        {
            entry.last_used = now;
            entry.last_frame = cur_frame;
            return Some(entry.prepared.thumb.shown(&entry.prepared.image));
        }
        let cache = self.image_cache();
        let mut p = PreparedImage::with_size(&cache, a.bytes.clone(), &a.mime, dimensions(&a.bytes), max_pt, scale, display);
        let mut images = self.slot.images.borrow_mut();
        if let Some(old) = images.get(&key).map(|e| &e.prepared) {
            self.upgrades.request(|| TileKey::Inline(key), &mut p.image, &mut p.thumb, &old.image, &old.thumb);
        }
        if images.len() >= 4 {
            images.retain(|_, e| Arc::strong_count(&e.prepared.bytes) > e.prepared.self_byte_refs());
        }
        let img = p.thumb.shown(&p.image);
        images.insert(key, InlineEntry { prepared: p, last_used: now, last_frame: cur_frame });
        drop(images);
        self.evict_pixels(PIXEL_BUDGET, Pin::Inline(key));
        Some(img)
    }

    /// Queries or starts a full-resolution lightbox load without inserting into the thumbnail LRU.
    pub(crate) fn full_load(&self, a: &Attachment) -> FullLoad {
        #[cfg(target_arch = "wasm32")]
        if self.slot.is_hidden() { return FullLoad::Fetching; }
        if !decodable(&a.mime) {
            return FullLoad::Unavailable;
        }
        if let Some(bytes) = self.bytes(a) {
            return FullLoad::Image(load_full(&self.image_cache(), bytes));
        }
        match a.media.as_deref().map(|h| self.media.get(h, self.waker.as_ref())) {
            Some(Fetched::Ready(bytes)) => FullLoad::Image(load_full(&self.image_cache(), bytes)),
            Some(Fetched::Loading) => FullLoad::Fetching,
            _ => FullLoad::Unavailable,
        }
    }

    fn evict_pixels(&self, budget: usize, pin: Pin<'_>) {
        let mut garbage = MediaGarbage::default();
        self.slot.evict_local_and_global_pixels(budget, GLOBAL_PIXEL_BUDGET, pin, true, PeerScope::ParkedThenActive, &mut garbage);
        drop_media_garbage(garbage);
    }

    fn evict_ref_bytes(&self, local_budget: usize, pin: Pin<'_>, protect_frame: bool) {
        let mut garbage = MediaGarbage::default();
        self.slot.evict_local_and_global_ref_bytes(local_budget, GLOBAL_REF_BYTES_BUDGET, pin, protect_frame, &mut garbage);
        drop_media_garbage(garbage);
    }

    fn inline_copy(&self, hash: &str) -> Option<PreparedImage> {
        cache::take_inline_copy(&mut self.slot.images.borrow_mut(), &mut self.slot.shas.borrow_mut(), hash)
    }

    /// An attachment's encoded bytes: inline ones as they are, a ref's once they've landed.
    pub fn bytes(&self, a: &Attachment) -> Option<Arc<[u8]>> {
        match &a.media {
            Some(hash) => self.slot.refs.borrow().get(hash).map(|s| s.bytes().clone()),
            None => (!a.bytes.is_empty()).then(|| a.bytes.clone()),
        }
    }

    /// Forgets a ref's failed fetch, so the next `image` asks for its bytes again (Desktop's
    /// `retry.requested`).
    pub fn retry(&self, a: &Attachment) {
        let Some(hash) = &a.media else { return };
        let removed = {
            let mut state = self.media.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(state.get(hash), Some(Fetched::Failed(_))) {
                state.remove(hash).is_some()
            } else {
                false
            }
        };
        if removed {
            self.media.bump_version();
        }
    }

    /// A ref's fetch, once `image` has asked for it (None for inline files).
    pub fn fetched(&self, a: &Attachment) -> Option<Fetched> {
        let hash = a.media.as_ref()?;
        self.media.state.lock().unwrap_or_else(|e| e.into_inner()).get(hash).cloned()
    }
}

pub fn fit(w: f32, h: f32, max_w: f32, max_h: f32) -> (f32, f32) {
    let k = (max_w / w.max(1.0)).min(max_h / h.max(1.0)).min(1.0);
    ((w * k).max(24.0), (h * k).max(24.0))
}

/// What a reply's markdown in `session` (or `s`'s open session when empty) needs to show its pictures.
pub fn md_media<S: TimelineHost>(s: &S, session: &str) -> markdown::MdMedia {
    let store = s.media_store();
    markdown::MdMedia {
        store: store.markdown.clone(),
        directory: (!session.is_empty()).then_some(session).or_else(|| s.active_session_id()).and_then(|id| s.session_directory(id)).map(std::rc::Rc::from),
        viewing: store.viewing.as_ref().map(|v| v.id.clone()),
        flight: viewer::flight(s),
        message: None,
        scope: None,
    }
}

/// `md` showing its images and link favicons from `m`, an image opening the viewer on a press
/// as Desktop's markdown images do (`image-preview.tsx`): a button named by its alt text that
/// flies into the viewer and back. Unreadable local images keep their inline alt text without
/// appending an error line below the reply (`markdown-image.ts:81-86`).
pub fn markdown_pictures<S: TimelineHost>(p: &Pal, md: rune_kit::Markdown, m: markdown::MdMedia) -> rune_kit::Markdown {
    let pal = *p;
    let (images, favicons) = (m.clone(), m.store.clone());
    let seen = RefCell::new(HashMap::<String, usize>::new());
    md.images(move |src| images.store.read_image(images.directory.as_deref(), src).ok().flatten())
        .link_favicon_key(favicons.favicon_key())
        .link_favicon(move |url| favicons.favicon(url))
        .image_frame(move |img, f| {
            let place = format!("{}:{}:{}", m.scope.as_deref().or(m.message.as_deref()).unwrap_or(""), f.src, f.alt);
            let nth = {
                let mut seen = seen.borrow_mut();
                let n = seen.entry(place.clone()).or_insert(0);
                *n += 1;
                *n - 1
            };
            let id = format!("md-image:{place}:{nth}");
            let dir = m.directory.as_deref().map(str::to_owned);
            let src = f.src.to_owned();
            let img = match m.store.natural_size(dir.as_deref(), &src) {
                Some([natural_w, _]) if natural_w > 0 => img.max_w(natural_w as f32),
                _ => img,
            };
            if m.viewing.as_deref() == Some(id.as_str()) {
                return el().w_full().child(img.key(viewer::HELD).opacity(0.0));
            }
            let name = if f.alt.is_empty() { opencode_i18n::t!("ui.imagePreview.alt").to_owned() } else { f.alt.to_owned() };
            let (fallback, retain) = (f.image.clone(), m.store.retain_pin(dir.as_deref(), &src));
            let dragged = Dragged::Markdown { directory: dir.clone(), src: src.clone() };
            let img = menu::on_image::<S>(draggable::<S>(img, dragged.clone()), dragged, m.message.as_deref());
            el().w_full().child(
                img.key("img")
                    .matched(id.clone())
                    .token_motion(m.flight)
                    .role("button")
                    .label(name.clone())
                    .focusable(true)
                    .focus_default(&pal)
                    .cursor(rune::Cursor::ZoomIn)
                    .on_press(move |s: &mut S, tx: &mut rune::Tx| {
                        let _ = &retain;
                        viewer::open_markdown_image(s, &id, &name, dir.as_deref(), &src, fallback.clone(), None, tx);
                    }),
            )
        })
}

/// Whether `gallery` shows anything for `files`, without loading them.
pub fn shows(files: &[Attachment]) -> bool {
    files.iter().any(|f| f.is_image() || f.unavailable().is_some())
}

pub(crate) fn tile_ring(name: &'static str, color: Color) -> El {
    el().key(name).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).radius(bento::RADIUS).box_shadow(Pal::ring_in(color)).inert().a11y_hidden()
}

pub(crate) enum TileState {
    Ready(Image),
    Loading,
    Failed,
    Unavailable,
}

pub(crate) fn classify_tile(store: &MediaStore, f: &Attachment, max_pt: f32) -> TileState {
    match store.image_sized(f, max_pt) {
        Some(img) if img.error().is_none() => TileState::Ready(img),
        None if store.fetched(f) == Some(Fetched::Loading) => TileState::Loading,
        _ if f.is_image() && f.unavailable().is_none() => TileState::Failed,
        _ => TileState::Unavailable,
    }
}

pub(crate) fn failed_tile_label() -> String {
    opencode_i18n::t!("ui.fileMedia.state.error", kind = opencode_i18n::t!("ui.fileMedia.kind.image"))
}

pub(crate) fn failed_tile_icon(p: &Pal) -> El {
    rune::icon(&OUTLINE_PHOTO, 20.0).color(p.icon_faint)
}

pub(crate) fn unavailable_chip(p: &Pal, key: String, f: &Attachment) -> El {
    let label = f.unavailable().map_or_else(|| f.name.clone(), str::to_owned);
    row().key(key).h(32.0).px(10.0).center_y().radius(8.0).fill(p.layer2).child(text(label).font(SMALL).color(p.muted))
}

/// Images in the transcript, right-aligned for a user: one at its own shape (at most 320×240
/// points, 2× pixels), several in a bento block (`bento`) as wide as the timeline's column less
/// `inset`, the room the caller indents it by. A ref still on its way holds a tile;
/// one whose bytes are gone shows the server's placeholder as a chip.
///
/// `key` names the gallery, and must be unique in the window: each image's shared-element id
/// is its place in it ([`gallery_id`]), which a refreshed page keeps.
///
/// `message`: the message the images belong to, whose items follow theirs in a right-click menu.
pub fn gallery<S: TimelineHost>(s: &S, p: &Pal, key: &str, files: &[Attachment], end: bool, inset: f32, message: Option<&str>) -> Option<El> {
    let images: Vec<&Attachment> = files.iter().filter(|f| shows(std::slice::from_ref(f))).collect();
    if images.is_empty() {
        return None;
    }
    let strip: Arc<[Attachment]> = images.iter().map(|&f| f.clone()).collect();
    let store = s.media_store();
    // Pictures (ready, loading, or failed) intentionally render in the bento block (differs on
    // purpose from official's 88 px strip); server-unavailable placeholders show as named chips
    // (`tool-result-images.tsx:78-94`, `message-part.css:821`).
    let mut shown = Vec::new();
    let mut chips = Vec::new();
    let cap = if images.len() == 1 { SINGLE_THUMB_MAX_PT } else { THUMB_MAX_PT };
    for (i, f) in images.into_iter().enumerate() {
        if f.unavailable().is_some() {
            chips.push(unavailable_chip(p, format!("img-{i}"), f));
        } else {
            shown.push((i, f));
        }
    }
    // The web path still decodes before layout at its original fixed target.
    #[cfg(target_arch = "wasm32")]
    let states: Vec<_> = shown.iter().map(|(_, f)| classify_tile(store, f, cap)).collect();
    #[cfg(target_arch = "wasm32")]
    let sizes: Vec<_> = shown.iter().zip(&states)
        .map(|((_, f), st)| if matches!(st, TileState::Ready(_)) { store.thumbnail_size(f) } else { (160.0, 120.0) })
        .collect();
    #[cfg(not(target_arch = "wasm32"))]
    let sizes: Vec<_> = shown.iter().map(|(_, f)| store.gallery_size(f)).collect();
    let bento_w = if sizes.len() > 1 { crate::genui::width(s) - inset } else { 0.0 };
    let ((bw, bh), tiles) = bento::tiles(&sizes, bento_w);
    #[cfg(not(target_arch = "wasm32"))]
    let states = tiles.iter().zip(&sizes).zip(&shown).map(|((tile, size), (_, f))| {
        classify_tile(store, f, cache::tile_target(*tile, *size, cap))
    });
    let mut block = el().key(key).size(bw, bh);
    // Inset shadows paint beneath `pixels_fit`, so mirror official's `&::after` hairline overlay
    // (`packages/session-ui/src/components/message-part.css:801-815`): 0.5 pt `border-base` at rest,
    // fading to `border-strong` on hover (`transition: box-shadow 0.15s ease`).
    let bordered = |e: El, interactive: bool| {
        if interactive {
            e.hover_group()
                .hover_motion(crate::style::HOVER_FADE, crate::style::HOVER_FADE)
                .child(tile_ring("border", p.border).group_opacity(1.0, 0.0))
                .child(tile_ring("hover-border", p.q.border_strong).group_opacity(0.0, 1.0))
        } else {
            e.child(tile_ring("border", p.border))
        }
    };
    for ((&(i, f), st), &[x, y, w, h]) in shown.iter().zip(states).zip(&tiles) {
        let suffix = match st { TileState::Ready(_) => "", TileState::Loading => "-loading", _ => "-failed" };
        let k = format!("img-{i}{suffix}");
        let tile = el().key(k.clone()).label(f.name.clone()).size(w, h).radius(bento::RADIUS).fill(p.layer2);
        block = block.child(match st {
            TileState::Ready(img) => {
                let held = el().key(format!("{k}-held")).size(w, h).absolute(x, y);
                // The tile crops to its slot rather than letterboxing inside it.
                let thumb = bordered(tile.pixels_fit(img.pixels(), SurfaceFit::Fill).absolute(x, y), true);
                // `[data-slot="tool-result-image"] { cursor: zoom-in }` (`message-part.css:772,799`).
                opens(s, thumb, held, Strip::new(key, strip.clone(), i), img, message).cursor(rune::Cursor::ZoomIn)
            }
            TileState::Loading => bordered(tile.absolute(x, y), false),
            TileState::Failed | TileState::Unavailable => {
                let err_label = failed_tile_label();
                let failed = tile.center().absolute(x, y).child(failed_tile_icon(p));
                if f.media.is_some() {
                    let retry = f.clone();
                    // `[data-slot="tool-result-image"][data-retry] { cursor: pointer }` (`message-part.css:821`).
                    bordered(failed, true)
                        .role("button")
                        .label(err_label)
                        .cursor(rune::Cursor::Pointer)
                        .on_press(move |s: &mut S, tx: &mut rune::Tx| {
                            tx.instant();
                            s.media_store().retry(&retry);
                        })
                } else {
                    bordered(failed, false).role("img").label(err_label)
                }
            }
        });
    }
    let mut out = col().w_full().pb(8.0).gap(8.0);
    if bh > 0.0 { out = out.child(if end { row().w_full().justify_end().child(block) } else { block }); }
    if !chips.is_empty() {
        let r = row().key(format!("{key}-chips")).w_full().gap(8.0).flex_wrap().children(chips);
        out = out.child(if end { r.justify_end() } else { r });
    }
    Some(out)
}

/// The shared-element id of the `index`th image in the gallery keyed `key`: its place, not its
/// bytes' address, which changes when a page is read again while the viewer shows it.
pub fn gallery_id(key: &str, index: usize) -> String { format!("{key}:{index}") }

/// One attachment's bytes (or, for a ref, the attachment itself): a composer chip's id.
pub fn identity(f: &Attachment) -> String {
    match &f.media {
        Some(hash) => format!("{:x}:{hash}", std::ptr::from_ref(f) as usize),
        None => format!("{:x}:{}", f.bytes.as_ptr() as usize, f.bytes.len()),
    }
}
