//! Images plugins draw: the ones a plugin hands over or loads (`Images`, `ui.image`). Each is
//! decoded by the window's Rune image cache on its own threads; a loaded one's bytes are read
//! first on the store's worker. Every image runs the [`load::Load`] machine; the host's poll
//! steps it, so a render only reads it.

pub mod load;
mod trim;

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune::{Image, ImageCache, Pixels};

use load::{Load, LoadEffect, LoadEvent, Source};
use trim::SourceTrimPin;

/// Maximum concurrent plugin image fetch+decode tasks.
const MAX_READERS: usize = 4;
/// Maximum source-keyed plugin images kept across rest (favicons, web/data URLs).
const MAX_SOURCE_ENTRIES: usize = 128;
/// Maximum decoded pixel bytes kept for source-keyed plugin images while active (64 MiB).
const MAX_ACTIVE_SOURCE_PIXELS: usize = 64 << 20;
/// Maximum decoded pixel bytes kept for source-keyed plugin images across rest (16 MiB).
pub const MAX_REST_SOURCE_PIXELS: usize = 16 << 20;
/// Maximum width or height of a plugin RGBA surface (matches Rune's atlas limit).
const MAX_SURFACE_SIDE: u32 = 8192;
/// Maximum width or height for direct un-mipped `Pixels::set` streaming; larger surfaces fall back
/// to `ImageCache::rgba_into` so 4096-limit GPUs can still downscale via mips.
const MAX_DIRECT_SURFACE_SIDE: u32 = 4096;
/// Maximum downscale side for `Images:Load` / `Images:LoadWorkspace` `maxSize` option.
const MAX_SCALED_SIDE: u32 = 4096;
/// Maximum byte size of a single RGBA surface (64 MiB: fits 4K DCI 33.75 MiB, 5K Studio 56.25 MiB, and 4096² direct).
const MAX_SURFACE_BYTES: usize = 64 << 20;
/// Maximum live RGBA surfaces held concurrently by one plugin.
const MAX_PLUGIN_SURFACES: usize = 64;
/// Maximum combined RGBA surface bytes held concurrently by one plugin (64 MiB: one 5K Studio or two 4K UHD frames).
const MAX_PLUGIN_SURFACE_BYTES: usize = 64 << 20;
/// Maximum VM-scoped encoded images (e.g. `Embeds:CaptureAsync` screenshots) kept per plugin.
const MAX_PLUGIN_VM_IMAGES: usize = 32;
/// Maximum combined encoded/decoded bytes for VM-scoped images per plugin (64 MiB: fits 5K captures, -50% from 128 MiB).
const MAX_PLUGIN_VM_IMAGE_BYTES: usize = 64 << 20;
/// Maximum decoded/encoded bytes kept per plugin for idle non-visible VM-scoped images across quiet maintenance (2 MiB).
const MAX_REST_VM_IMAGE_BYTES: usize = 2 << 20;
/// Idle age after which unpinned non-visible VM-scoped decoded images become eligible for maintenance eviction (5 min).
const IDLE_VM_IMAGE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

type ReadPool = Arc<Mutex<(VecDeque<(u32, Source, Option<u32>)>, usize)>>;

/// Explicit lifecycle state of the plugin image store.
#[derive(Default)]
enum StoreState {
    #[default]
    Unstarted,
    Started {
        cache: Arc<ImageCache>,
        waker: rune::Waker,
        pool: ReadPool,
    },
}

/// Whether a live surface upgraded from a non-surface image or changed dimensions since the last
/// [`Images::poll`], so `Dep::Image` subscribers rebuild once.
#[derive(Default, PartialEq, Eq)]
enum SurfaceNotify {
    #[default]
    Clean,
    Changed,
}

#[derive(Default)]
pub struct Images {
    state: StoreState,
    tick: Cell<u64>,
    /// Monotonic visibility frame generation synced from the host's root view (`sync_frame`).
    frame_gen: Cell<u64>,
    /// Id → the plugin it belongs to and where it stands.
    map: HashMap<u32, Entry>,
    /// A plugin's loads by `(plugin, source_key, max_size)`, so the same source is the same image.
    by_source: HashMap<(String, String, Option<u32>), u32>,
    next: u32,
    next_surface_gen: u64,
    /// What the readers read, already decoding, waiting for the poll.
    fetched: Arc<Mutex<Vec<Fetched>>>,
    /// Lock-free hint set under `fetched` mutex on push and cleared under it when drained empty.
    fetched_pending: Arc<AtomicBool>,
    /// Number of `map` entries currently in `Load::Decoding`, avoiding idle full-map scans.
    decoding_count: usize,
    /// Drained once by `poll()` when `update_rgba` upgrades or resizes a surface.
    surface_notify: SurfaceNotify,
}

/// An image's id and what a reader read for it: its picture, decoding, and its bytes.
type Fetched = (u32, Result<(Image, Arc<[u8]>), String>);

/// How an entry's `bytes` are decoded by `ImageCache` (governs whether quiet maintenance may
/// dehydrate decoded pixels and transparently re-decode on demand).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ByteEncoding {
    /// Encoded image bytes (PNG/JPEG/WebP/GIF/ICO/AVIF/SVG); safe to dehydrate and re-decode.
    Encoded { max_size: Option<u32> },
    /// Raw uncompressed RGBA8 pixel bytes or live GPU surface; never dehydrated.
    RawOrSurface,
}

struct Entry {
    plugin: String,
    vm: Option<u64>,
    load: Load,
    encoding: ByteEncoding,
    source_key: Option<(String, Option<u32>)>,
    last_used: Cell<u64>,
    last_used_gen: Cell<u64>,
    last_used_at: Cell<rune::time::Instant>,
}

impl Images {
    fn next_tick(&self) -> u64 {
        let t = self.tick.get().wrapping_add(1);
        self.tick.set(t);
        t
    }

    /// Synchronizes the visibility frame generation to a monotonic host frame counter (idempotent within a frame).
    pub fn sync_frame(&self, frame: u64) {
        if frame > self.frame_gen.get() {
            self.frame_gen.set(frame);
        }
    }

    /// Current visibility frame generation (`0` before the first frame sync).
    pub fn frame_gen(&self) -> u64 {
        self.frame_gen.get()
    }

    /// Marks `(plugin, id)` as visibly pinned for the current frame generation.
    pub fn pin(&self, plugin: &str, id: u32) {
        if let Some(entry) = self.map.get(&id).filter(|e| e.plugin == plugin) {
            self.touch(entry);
        }
    }

    /// Records an LRU tick and, at most once per frame generation, stamps visibility and idle clock.
    #[inline]
    fn touch(&self, entry: &Entry) {
        entry.last_used.set(self.next_tick());
        let frame = self.frame_gen.get();
        if frame > 0 && entry.last_used_gen.get() != frame {
            entry.last_used_gen.set(frame);
            entry.last_used_at.set(rune::time::Instant::now());
        }
    }

    #[inline]
    fn is_pinned(&self, entry: &Entry) -> bool {
        let cur = self.frame_gen.get();
        cur == 0 || {
            let seen = entry.last_used_gen.get();
            seen > 0 && seen.saturating_add(1) >= cur
        }
    }

    fn cache(&self) -> Option<&Arc<ImageCache>> {
        match &self.state {
            StoreState::Started { cache, .. } => Some(cache),
            StoreState::Unstarted => None,
        }
    }

    /// Starts the cache once the window's waker exists; a decoded image wakes it.
    pub fn start(&mut self, waker: rune::Waker) {
        if matches!(self.state, StoreState::Unstarted) {
            self.state = StoreState::Started {
                cache: Arc::new(ImageCache::new(waker.clone())),
                waker,
                pool: Arc::new(Mutex::new((VecDeque::new(), 0))),
            };
        }
    }

    /// Plugin `plugin`'s image from `bytes`: encoded when `width` is 0, else RGBA8. 0 when refused.
    pub fn add(&mut self, plugin: &str, bytes: &[u8], width: u32, height: u32) -> u32 {
        self.add_with_vm(plugin, None, bytes, width, height)
    }

    /// Inserts encoded or RGBA image bytes tagged with `vm` so hot reloads reclaim them automatically.
    /// Enforces a per-plugin entry and byte budget (evicting least-recently-used VM-scoped images).
    pub fn add_with_vm(&mut self, plugin: &str, vm: Option<u64>, bytes: &[u8], width: u32, height: u32) -> u32 {
        let Some(cache) = self.cache().cloned() else { return 0 };
        if bytes.is_empty() {
            return 0;
        }
        if width > 0 {
            let expected = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4));
            if expected != Some(bytes.len()) || width > MAX_SURFACE_SIDE || height > MAX_SURFACE_SIDE {
                return 0;
            }
        }
        if vm.is_some() {
            self.evict_vm_images(plugin, bytes.len());
        }
        let encoding = if width == 0 {
            ByteEncoding::Encoded { max_size: None }
        } else {
            ByteEncoding::RawOrSurface
        };
        let bytes: Arc<[u8]> = bytes.into();
        let image = if width == 0 { cache.load(bytes.clone()) } else { cache.rgba(width, height, bytes.clone()) };
        self.insert(plugin, vm, Load::Decoding { image, bytes, size: None }, encoding, None)
    }

    fn evict_vm_images(&mut self, plugin: &str, incoming_bytes: usize) {
        let mut owned: Vec<(u32, u64, usize)> = self
            .map
            .iter()
            .filter(|(_, e)| e.plugin == plugin && e.vm.is_some() && e.source_key.is_none() && !matches!(e.load, Load::Surface { .. }))
            .map(|(&id, e)| {
                let sz = match &e.load {
                    Load::Loaded { size: [w, h], bytes, .. } => {
                        (*w as usize).saturating_mul(*h as usize).saturating_mul(4).max(bytes.len())
                    }
                    Load::Decoding { bytes, .. } | Load::Dehydrated { bytes, .. } => bytes.len(),
                    _ => 0,
                };
                (id, e.last_used.get(), sz)
            })
            .collect();
        let mut total_bytes: usize = owned.iter().map(|(_, _, sz)| *sz).sum();
        let mut count = owned.len();
        if count < MAX_PLUGIN_VM_IMAGES && total_bytes.saturating_add(incoming_bytes) <= MAX_PLUGIN_VM_IMAGE_BYTES {
            return;
        }
        owned.sort_by_key(|(_, tick, _)| *tick);
        for (id, _, sz) in owned {
            if count < MAX_PLUGIN_VM_IMAGES && total_bytes.saturating_add(incoming_bytes) <= MAX_PLUGIN_VM_IMAGE_BYTES {
                break;
            }
            if let Some(removed) = self.map.remove(&id)
                && matches!(removed.load, Load::Decoding { .. })
            {
                self.decoding_count = self.decoding_count.saturating_sub(1);
            }
            count = count.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(sz);
        }
    }

    /// Plugin `plugin`'s SVG image, rasterized at twice its own size.
    pub fn add_svg(&mut self, plugin: &str, svg: &str) -> u32 {
        self.add_svg_with_vm(plugin, None, svg)
    }

    /// Inserts an SVG image tagged with `vm` so hot reload and error recovery reap orphaned handles.
    pub fn add_svg_with_vm(&mut self, plugin: &str, vm: Option<u64>, svg: &str) -> u32 {
        let Some(cache) = self.cache().cloned() else { return 0 };
        if svg.is_empty() {
            return 0;
        }
        let bytes: Arc<[u8]> = svg.as_bytes().into();
        if vm.is_some() {
            self.evict_vm_images(plugin, bytes.len());
        }
        let image = cache.load(bytes.clone());
        self.insert(plugin, vm, Load::Decoding { image, bytes, size: None }, ByteEncoding::Encoded { max_size: None }, None)
    }

    /// Clones handles of currently decoding images so a non-realtime headless snapshot run can
    /// wait for them to finish without holding the image-store borrow across any yield.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn pending_decodes(&self) -> Vec<Image> {
        if self.decoding_count == 0 {
            return Vec::new();
        }
        self.map
            .values()
            .filter_map(|e| match &e.load {
                Load::Decoding { image, .. } if !image.is_ready() => Some(image.clone()),
                _ => None,
            })
            .collect()
    }

    /// Clones the decoding handle for `id` when it is still decoding (used strictly by
    /// non-realtime headless `--snap` runs to avoid missing a final-frame SVG raster).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn pending_decode(&self, id: u32) -> Option<Image> {
        match &self.map.get(&id)?.load {
            Load::Decoding { image, .. } if !image.is_ready() => Some(image.clone()),
            _ => None,
        }
    }

    /// Transitions a single ready decoding handle `id` to loaded/failed without touching other
    /// images or `surface_notify`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn settle_decoded(&mut self, id: u32) {
        if matches!(self.map.get(&id).map(|e| &e.load), Some(Load::Decoding { image, .. }) if image.is_ready()) {
            let _ = self.step(id, LoadEvent::Decoded);
        }
    }

    fn valid_surface_bytes(width: u32, height: u32) -> Option<usize> {
        if width == 0 || height == 0 || width > MAX_SURFACE_SIDE || height > MAX_SURFACE_SIDE {
            return None;
        }
        let bytes = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        (bytes <= MAX_SURFACE_BYTES).then_some(bytes)
    }

    fn plugin_surface_usage(&self, plugin: &str, exclude: Option<u32>) -> (usize, usize) {
        let mut count = 0usize;
        let mut bytes = 0usize;
        for (&id, entry) in &self.map {
            if entry.plugin == plugin && exclude != Some(id)
                && let Load::Surface { size: [w, h], .. } = &entry.load
            {
                count += 1;
                bytes = bytes.saturating_add((*w as usize).saturating_mul(*h as usize).saturating_mul(4));
            }
        }
        (count, bytes)
    }

    /// Allocates an updatable RGBA8 GPU frame surface for `plugin` (`Images:CreateSurface`),
    /// tied to `vm` so hot reloads automatically reclaim old surfaces.
    /// Returns 0 when the window hasn't started, dimensions are invalid, or per-plugin caps are reached.
    pub fn create_surface(&mut self, plugin: &str, vm: Option<u64>, width: u32, height: u32) -> u32 {
        if self.cache().is_none() {
            return 0;
        }
        let Some(needed) = Self::valid_surface_bytes(width, height) else { return 0 };
        let (count, used) = self.plugin_surface_usage(plugin, None);
        if count >= MAX_PLUGIN_SURFACES || used.saturating_add(needed) > MAX_PLUGIN_SURFACE_BYTES {
            return 0;
        }
        self.next_surface_gen = self.next_surface_gen.wrapping_add(1).max(1);
        let handle_gen = self.next_surface_gen;
        self.insert(
            plugin,
            vm,
            Load::Surface { pixels: Pixels::new(), size: [width, height], handle_gen },
            ByteEncoding::RawOrSurface,
            None,
        )
    }

    /// Updates an existing RGBA image or surface in place (`Images:UpdateRgba`) without allocating
    /// a new ID or copying the frame buffer a second time. Frames up to `4096` px per side stream
    /// through Rune's `Pixels::set` path (straight-alpha sRGB RGBA8, reusing the backing buffer in
    /// place when unshared, with no off-thread mip chain; notifies displayed windows directly and
    /// wakes the host on the next tick for upgrades, resizes, or background callers). Larger frames
    /// (up to `8192` px) fall back to `ImageCache::rgba_into` so 4096-limit GPUs downscale via mips.
    pub fn update_rgba(&mut self, plugin: &str, vm: Option<u64>, id: u32, bytes: Vec<u8>, width: u32, height: u32) -> bool {
        let StoreState::Started { cache, .. } = &self.state else { return false };
        let Some(needed) = Self::valid_surface_bytes(width, height) else { return false };
        if bytes.len() != needed {
            return false;
        }
        let Some(entry) = self.map.get(&id).filter(|e| e.plugin == plugin && e.source_key.is_none()) else {
            return false;
        };
        let is_surface = matches!(entry.load, Load::Surface { .. });
        let (count, used) = self.plugin_surface_usage(plugin, Some(id));
        if (!is_surface && count >= MAX_PLUGIN_SURFACES) || used.saturating_add(needed) > MAX_PLUGIN_SURFACE_BYTES {
            return false;
        }
        let oversized = width > MAX_DIRECT_SURFACE_SIDE || height > MAX_DIRECT_SURFACE_SIDE;
        let cache = oversized.then(|| cache.clone());
        let now = self.next_tick();
        let frame = self.frame_gen.get();
        let Some(entry) = self.map.get_mut(&id) else { return false };
        entry.last_used.set(now);
        if frame > 0 && entry.last_used_gen.get() != frame {
            entry.last_used_gen.set(frame);
            entry.last_used_at.set(rune::time::Instant::now());
        }
        let structural = match &mut entry.load {
            Load::Surface { pixels, size, .. } => {
                let resized = *size != [width, height];
                *size = [width, height];
                match cache {
                    Some(cache) => cache.rgba_into(pixels, width, height, bytes),
                    None => pixels.set(width, height, bytes),
                }
                resized
            }
            _ => {
                let pixels = match cache {
                    Some(cache) => {
                        let pixels = Pixels::new();
                        cache.rgba_into(&pixels, width, height, bytes);
                        pixels
                    }
                    None => Pixels::from_rgba(width, height, bytes),
                };
                if matches!(entry.load, Load::Decoding { .. }) {
                    self.decoding_count = self.decoding_count.saturating_sub(1);
                }
                self.next_surface_gen = self.next_surface_gen.wrapping_add(1).max(1);
                entry.vm = vm;
                entry.encoding = ByteEncoding::RawOrSurface;
                entry.load = Load::Surface { pixels, size: [width, height], handle_gen: self.next_surface_gen };
                true
            }
        };
        if structural {
            self.surface_notify = SurfaceNotify::Changed;
            if let StoreState::Started { waker, .. } = &self.state {
                waker();
            }
        }
        true
    }

    /// Pure read-only dependency stamp for `Dep::Image`: changes on status, dimension, or
    /// handle-type transitions (same-size `UpdateRgba` frames stream straight to the GPU via
    /// `Pixels::signature` without rebuilding the plugin view tree). Does not stamp visibility so
    /// off-screen region/settings hash passes never falsely pin hidden images.
    pub fn dep_stamp(&self, plugin: &str, id: u32) -> (&'static str, Option<[u32; 2]>, u64) {
        match self.map.get(&id).filter(|e| e.plugin == plugin) {
            Some(entry) => (entry.load.status(), entry.load.size(), entry.load.handle_gen()),
            None => ("missing", None, 0),
        }
    }

    /// Plugin `plugin`'s image from `source`, known by `key`: the image it loaded from there
    /// before (loading, loaded or failed), else a new one its bounded worker pool starts reading.
    pub fn load(&mut self, plugin: &str, key: String, source: impl FnOnce() -> Option<Source>) -> u32 {
        self.load_scaled(plugin, key, None, source)
    }

    /// Like [`Self::load`], with an optional `max_size` (clamped to `16..=4096` px) that downscales
    /// large raster images off the UI thread via Rune's `ImageCache::load_scaled`.
    pub fn load_scaled(
        &mut self,
        plugin: &str,
        key: String,
        max_size: Option<u32>,
        source: impl FnOnce() -> Option<Source>,
    ) -> u32 {
        let max_size = max_size.map(|m| m.clamp(16, MAX_SCALED_SIDE));
        let full_key = (plugin.to_owned(), key.clone(), max_size);
        if let Some(&id) = self.by_source.get(&full_key) {
            self.rehydrate_if_needed(id);
            if let Some(entry) = self.map.get(&id) {
                self.touch(entry);
            }
            return id;
        }
        let id = self.insert(
            plugin,
            None,
            Load::Fetching,
            ByteEncoding::Encoded { max_size },
            Some((key, max_size)),
        );
        self.by_source.insert(full_key, id);
        let sent = match source() {
            Some(source) => {
                if self.enqueue(id, source, max_size) {
                    Ok(())
                } else {
                    Err("this window loads no images")
                }
            }
            None => Err("no such image source"),
        };
        if let Err(why) = sent {
            self.step(id, LoadEvent::Fetched(Err(why.into())));
        }
        let _ = self.trim_sources(MAX_SOURCE_ENTRIES * 2, MAX_ACTIVE_SOURCE_PIXELS, SourceTrimPin::Single(id));
        id
    }

    fn insert(
        &mut self,
        plugin: &str,
        vm: Option<u64>,
        load: Load,
        encoding: ByteEncoding,
        source_key: Option<(String, Option<u32>)>,
    ) -> u32 {
        if matches!(load, Load::Decoding { .. }) {
            self.decoding_count += 1;
        }
        let now = self.next_tick();
        self.next += 1;
        self.map.insert(self.next, Entry {
            plugin: plugin.to_owned(),
            vm,
            load,
            encoding,
            source_key,
            last_used: Cell::new(now),
            last_used_gen: Cell::new(self.frame_gen.get()),
            last_used_at: Cell::new(rune::time::Instant::now()),
        });
        self.next
    }

    fn rehydrate_if_needed(&mut self, id: u32) {
        let Some((bytes, max_size)) = self.map.get(&id).and_then(|e| match (&e.load, e.encoding) {
            (Load::Dehydrated { bytes, .. }, ByteEncoding::Encoded { max_size }) if !bytes.is_empty() => {
                Some((bytes.clone(), max_size))
            }
            _ => None,
        }) else {
            return;
        };
        let Some(cache) = self.cache().cloned() else { return };
        let image = match max_size {
            Some(max_px) if load::mime(&bytes) != "image/svg+xml" => {
                cache.load_scaled(bytes, max_px as f32, 1.0)
            }
            _ => cache.load(bytes),
        };
        let ready = image.is_ready();
        let _ = self.step(id, LoadEvent::Rehydrate(image));
        if ready {
            let _ = self.step(id, LoadEvent::Decoded);
        }
    }

    fn enqueue(&mut self, id: u32, source: Source, max_size: Option<u32>) -> bool {
        struct ActiveGuard { pool: ReadPool, armed: bool }
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                if self.armed {
                    let mut g = self.pool.lock().unwrap_or_else(|e| e.into_inner());
                    g.1 = g.1.saturating_sub(1);
                }
            }
        }
        let StoreState::Started { cache, waker, pool } = &self.state else { return false };
        let (cache, waker, pool) = (cache.clone(), waker.clone(), pool.clone());
        let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
        guard.0.push_back((id, source, max_size));
        if guard.1 >= MAX_READERS {
            return true;
        }
        guard.1 += 1;
        drop(guard);
        let fetched = self.fetched.clone();
        let fetched_pending = self.fetched_pending.clone();
        let pool_w = pool.clone();
        if rune::task::spawn("plugin-images-read", move || {
            let mut active = ActiveGuard { pool: pool_w.clone(), armed: true };
            loop {
                let next = {
                    let mut g = pool_w.lock().unwrap_or_else(|e| e.into_inner());
                    match g.0.pop_front() {
                        Some(item) => item,
                        None => {
                            g.1 = g.1.saturating_sub(1);
                            active.armed = false;
                            return;
                        }
                    }
                };
                let (id, source, max_size) = next;
                let read = source.read().map(|bytes| {
                    let bytes: Arc<[u8]> = bytes.into();
                    let img = match max_size {
                        Some(max_px) if load::mime(&bytes) != "image/svg+xml" => {
                            cache.load_scaled(bytes.clone(), max_px as f32, 1.0)
                        }
                        _ => cache.load(bytes.clone()),
                    };
                    (img, bytes)
                });
                {
                    let mut q = fetched.lock().unwrap_or_else(|e| e.into_inner());
                    q.push((id, read));
                    fetched_pending.store(true, Ordering::Release);
                }
                waker();
            }
        })
        .is_ok()
        {
            return true;
        }
        let mut g = pool.lock().unwrap_or_else(|e| e.into_inner());
        g.1 = g.1.saturating_sub(1);
        if g.1 == 0 {
            if let Some(pos) = g.0.iter().rposition(|(queued, _, _)| *queued == id) {
                g.0.remove(pos);
            }
            return false;
        }
        true
    }


    /// Steps every image whose bytes landed or whose decode settled; true when what a render
    /// reads moved. At rest it does nothing.
    pub fn poll(&mut self) -> bool {
        self.poll_checking_only("").0
    }

    /// Polls pending fetches and decodes. Returns `(any_changed, all_changed_owned_by_plugin)`.
    /// When `plugin` is empty or `surface_notify` fired, the second boolean is `false`.
    pub fn poll_checking_only(&mut self, plugin: &str) -> (bool, bool) {
        let has_fetched = self.fetched_pending.load(Ordering::Acquire);
        let surface_changed = std::mem::take(&mut self.surface_notify) == SurfaceNotify::Changed;
        if !has_fetched && !surface_changed && self.decoding_count == 0 {
            return (false, false);
        }
        let fetched = if has_fetched {
            let mut q = self.fetched.lock().unwrap_or_else(|e| e.into_inner());
            let items = std::mem::take(&mut *q);
            self.fetched_pending.store(false, Ordering::Release);
            items
        } else {
            Vec::new()
        };
        let mut changed = surface_changed;
        let mut only_plugin = !plugin.is_empty() && !surface_changed;
        for (id, read) in fetched {
            let owned = !plugin.is_empty() && self.map.get(&id).is_some_and(|e| e.plugin == plugin);
            if self.step(id, LoadEvent::Fetched(read)) {
                changed = true;
                only_plugin &= owned;
            }
        }
        if self.decoding_count > 0 {
            let settled: Vec<u32> = self
                .map
                .iter()
                .filter(|(_, e)| matches!(&e.load, Load::Decoding { image, .. } if image.is_ready()))
                .map(|(id, _)| *id)
                .collect();
            for id in settled {
                let owned = !plugin.is_empty() && self.map.get(&id).is_some_and(|e| e.plugin == plugin);
                if self.step(id, LoadEvent::Decoded) {
                    changed = true;
                    only_plugin &= owned;
                }
            }
        }
        (changed, changed && only_plugin)
    }

    pub(super) fn step(&mut self, id: u32, event: LoadEvent) -> bool {
        let Some(entry) = self.map.get_mut(&id) else { return false };
        let was_decoding = matches!(entry.load, Load::Decoding { .. });
        let (next, effect) = std::mem::replace(&mut entry.load, Load::Fetching).step(event);
        match (was_decoding, matches!(next, Load::Decoding { .. })) {
            (false, true) => self.decoding_count += 1,
            (true, false) => self.decoding_count = self.decoding_count.saturating_sub(1),
            _ => {}
        }
        entry.load = next;
        effect == Some(LoadEffect::Changed)
    }

    /// Plugin `plugin`'s image `id`, if it has one by that id. Transparently re-hydrates
    /// [`Load::Dehydrated`] entries on demand so live `ImageId` handles never break.
    pub fn get(&mut self, plugin: &str, id: u32) -> Option<&Load> {
        if !self.map.get(&id).is_some_and(|e| e.plugin == plugin) {
            return None;
        }
        self.rehydrate_if_needed(id);
        let entry = self.map.get(&id)?;
        self.touch(entry);
        Some(&entry.load)
    }

    pub fn remove(&mut self, plugin: &str, id: u32) {
        if self.map.get(&id).is_some_and(|e| e.plugin == plugin) {
            if let Some(removed) = self.map.remove(&id)
                && matches!(removed.load, Load::Decoding { .. })
            {
                self.decoding_count = self.decoding_count.saturating_sub(1);
            }
            self.by_source.retain(|_, v| *v != id);
        }
    }

    /// Releases live RGBA surfaces created by older VMs of `plugin` (hot reload cleanup).
    pub fn reap_vm(&mut self, plugin: &str, keep_vm: Option<u64>) {
        let decoding = &mut self.decoding_count;
        self.map.retain(|_, e| {
            let keep = !(e.plugin == plugin && e.vm.is_some() && e.vm != keep_vm);
            if !keep && matches!(e.load, Load::Decoding { .. }) {
                *decoding = decoding.saturating_sub(1);
            }
            keep
        });
    }

    /// Approximate CPU-heap bytes owned by plugin image metadata and encoded `Arc<[u8]>` buffers (deduped via `seen_bytes`).
    pub fn estimated_bytes(&self, seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
        let mut total = self.map.capacity().saturating_mul(size_of::<u32>() + size_of::<Entry>() + 1)
            .saturating_add(self.by_source.capacity().saturating_mul(size_of::<(String, String, Option<u32>)>() + size_of::<u32>() + 1));
        for e in self.map.values() {
            total = total
                .saturating_add(e.plugin.capacity())
                .saturating_add(e.source_key.as_ref().map_or(0, |(k, _)| k.capacity()));
            match &e.load {
                Load::Decoding { bytes, .. }
                | Load::Loaded { bytes, .. }
                | Load::Dehydrated { bytes, .. } => {
                    if !bytes.is_empty() && seen_bytes.insert(Arc::as_ptr(bytes).cast::<()>() as usize) {
                        total = total.saturating_add(bytes.len());
                    }
                }
                Load::Failed(msg) => total = total.saturating_add(msg.capacity()),
                Load::Fetching | Load::Surface { .. } => {}
            }
        }
        for (p, s, _) in self.by_source.keys() {
            total = total.saturating_add(p.capacity()).saturating_add(s.capacity());
        }
        if let Ok(q) = self.fetched.try_lock() {
            total = total.saturating_add(q.capacity().saturating_mul(size_of::<Fetched>()));
            for (_, res) in q.iter() {
                match res {
                    Ok((_, bytes)) if !bytes.is_empty() && seen_bytes.insert(Arc::as_ptr(bytes).cast::<()>() as usize) => {
                        total = total.saturating_add(bytes.len());
                    }
                    Err(msg) => total = total.saturating_add(msg.capacity()),
                    _ => {}
                }
            }
        }
        total
    }

    /// Approximate decoded CPU pixel bytes held across loaded plugin images and live RGBA surfaces
    /// (deduplicated by `rune::ImageId`, strictly disjoint from encoded `estimated_bytes`).
    pub fn decoded_pixel_bytes(&self) -> usize {
        let mut seen: std::collections::HashSet<rune::ImageId> = std::collections::HashSet::new();
        let mut total = 0usize;
        for e in self.map.values() {
            match &e.load {
                Load::Loaded { image, .. } | Load::Decoding { image, .. } => {
                    if seen.insert(image.id()) {
                        total = total.saturating_add(image.decoded_bytes());
                    }
                }
                Load::Surface { size: [w, h], .. } => {
                    total = total.saturating_add((*w as usize).saturating_mul(*h as usize).saturating_mul(4));
                }
                Load::Fetching | Load::Dehydrated { .. } | Load::Failed(_) => {}
            }
        }
        total
    }

    /// Forgets everything plugin `plugin` handed over or loaded (it stopped).
    pub fn forget(&mut self, plugin: &str) {
        let decoding = &mut self.decoding_count;
        self.map.retain(|_, e| {
            let keep = e.plugin != plugin;
            if !keep && matches!(e.load, Load::Decoding { .. }) {
                *decoding = decoding.saturating_sub(1);
            }
            keep
        });
        self.by_source.retain(|(p, _, _), _| p != plugin);
    }
}

/// An image handle for the viewer, with the bytes its menu saves.
pub fn shown(load: &Load) -> Option<(Image, Arc<[u8]>)> {
    Some((load.image()?.clone(), load.bytes()?.clone()))
}
