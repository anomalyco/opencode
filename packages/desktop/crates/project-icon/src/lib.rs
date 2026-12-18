//! Project icons beside a project's name, for any Rune app on OpenCode: the server's image for
//! the project (Desktop's `icon.override` or `icon.url`, PNG, JPEG or SVG), else (unless
//! `set_repo_icons(false)`) the app's own icon found in its directory, else a quiet procedural
//! mark seeded by the project's name.
//!
//! ```ignore
//! let icons = project_icon::Icons::new(waker); // keep it in app state
//! row().child(icons.view(&palette, &project, 16.0)).child(text(&project.name))
//! ```
//!
//! Finding and decoding run on one worker thread, once per directory and source file's mtime,
//! and are checked again every two minutes. Repo icons are shrunk to 64 px in linear light with
//! premultiplied alpha, so 16 pt at 2× uses an exact mip; SVGs and marks are drawn at the size
//! they show at.

#![forbid(unsafe_code)]

mod bytes;
mod find;
mod finish;
mod funky;
mod keycap;
mod retro;
mod sprites;
mod pixels;
mod styles;
mod unread;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use rune::task::Queue;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};
use rune::time::Instant;

use rune::{Color, El, Image, ImageCache, SurfaceFit, TextStyle, Waker, el, text};

use find::{Data, Key};
#[cfg(not(target_arch = "wasm32"))]
use pixels::Buf;
use pixels::RgbaImage;
pub use finish::Finish;
pub use keycap::shortcut;
pub use styles::{Family, Look, Style};

/// The theme colours icons are built from.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    /// System high-contrast / forced-colors theme active (`Pal::forced`).
    pub forced: bool,
    /// Background and border of Desktop's avatar colours, in its order: orange, yellow, cyan,
    /// green, red, pink, blue, purple, gray (`avatar-bg-*`, `avatar-border-*`).
    pub avatars: [(Color, Color); 9],
    /// Letters and ink on an avatar colour (`avatar-fg`).
    pub fg: Color,
    /// High-contrast primary ink (`p.text`) for neutral tiles under `forced`.
    pub ink: Color,
    /// Solid base fill (`p.bg_base`) for high-contrast keycaps under `forced`.
    pub bg: Color,
    /// The neutral tile behind a transparent logo.
    pub tile: Color,
    /// The hairline around an image.
    pub ring: Color,
}

/// What an icon is looked up by.
#[derive(Clone, Copy, Debug, Default)]
pub struct Project<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub directory: &'a str,
    /// The server's image for it, as Desktop picks it (`ProjectIcon::source`).
    pub image: Option<&'a str>,
    /// A chosen avatar colour (`orange`, …), or empty.
    pub color: &'a str,
}

impl<'a> Project<'a> {
    /// Just a name: no image is looked up, so it always gets a mark.
    pub fn named(name: &'a str) -> Project<'a> {
        Project { name, ..Project::default() }
    }
}

impl<'a> From<&'a opencode_kit::model::Project> for Project<'a> {
    fn from(p: &'a opencode_kit::model::Project) -> Project<'a> {
        Project { id: &p.id, name: &p.name, directory: &p.directory, image: p.icon.source(&p.id), color: &p.icon.color }
    }
}

/// How long a found icon (or its absence) stands before the directory is looked at again.
const RECHECK: Duration = Duration::from_secs(120);
/// Repo icons' pixels per side: 16 pt at 2× is the 32 px mip; the full level covers 32 pt.
const PX: u32 = 64;
/// Caps on previously unbounded per-`Icons` render and lookup caches.
pub(crate) const MAX_MARKS: usize = 256;
/// Hard decoded-pixel byte budget for [`Icons::marks`] (`2 MiB`), enforced alongside [`MAX_MARKS`].
pub(crate) const MAX_MARKS_BYTES: usize = 2 * 1024 * 1024;
const MAX_ADAPTED: usize = 64;
const MAX_VECTORS: usize = 128;
const MAX_FOUND: usize = 256;

fn cached_or<K: Eq + std::hash::Hash, V: Clone>(cell: &RefCell<HashMap<K, V>>, cap: usize, key: K, build: impl FnOnce() -> V) -> V {
    let existing = cell.borrow().get(&key).cloned();
    if let Some(v) = existing {
        return v;
    }
    let val = build();
    let mut map = cell.borrow_mut();
    if map.len() >= cap && !map.contains_key(&key) {
        map.clear();
        map.shrink_to(cap / 4);
    }
    map.insert(key, val.clone());
    val
}

fn lock_found(found: &Mutex<HashMap<String, Found>>) -> std::sync::MutexGuard<'_, HashMap<String, Found>> {
    found.lock().unwrap_or_else(PoisonError::into_inner)
}

fn trim_map<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>, target: usize) {
    if map.len() > target {
        let mut keep = target;
        map.retain(|_, _| { let ok = keep > 0; keep = keep.saturating_sub(1); ok });
    }
    if map.is_empty() { map.shrink_to_fit(); } else if map.capacity() > map.len().saturating_mul(2).saturating_add(target.min(16)) { map.shrink_to(map.len()); }
}

fn trim_found(found: &mut HashMap<String, Found>, incoming: &str) {
    if found.len() >= MAX_FOUND && !found.contains_key(incoming) { trim_found_to(found, MAX_FOUND * 3 / 4); }
}

static FOUND_TICK: AtomicU64 = AtomicU64::new(1);
fn next_found_tick() -> u64 { FOUND_TICK.fetch_add(1, Ordering::Relaxed) }

fn trim_found_to(found: &mut HashMap<String, Found>, target: usize) {
    if found.len() > target {
        let mut settled: Vec<(u64, String)> = found.iter().filter_map(|(k, v)| match v {
            Found::Settled { last_used, .. } => Some((*last_used, k.clone())),
            Found::Unchecked | Found::Checking { .. } => None,
        }).collect();
        settled.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, k) in settled {
            if found.len() <= target { break; }
            found.remove(&k);
        }
    }
    if found.is_empty() { found.shrink_to_fit(); } else if found.capacity() > found.len().saturating_mul(2).saturating_add(16) { found.shrink_to(found.len().max(16)); }
}

use styles::{MarkKey, MarkSeedRef, Marks, desktop_palette_hash, procedural_palette_hash};

/// Content-addressed identity for theme-adapted monochrome icons (`Image::id()` BLAKE3 digest for
/// rasters, precomputed byte digest for SVGs) so frames never hash pixel buffers.
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum AdaptedKey {
    Raster([u8; 32]),
    Vector(u64),
}

#[derive(Default)]
pub struct Icons {
    waker: Option<Waker>,
    sync: bool,
    no_repo: bool,
    scale: Cell<f32>,
    look: Cell<Look>,
    finish: Cell<Finish>,
    inner: RefCell<Option<Inner>>,
    marks: RefCell<Marks>,
    adapted: RefCell<HashMap<(AdaptedKey, bool), Option<Image>>>,
    vectors: RefCell<HashMap<(u64, u32), Image>>,
    unread: RefCell<unread::Tiles>,
}

struct Inner {
    cache: Arc<ImageCache>,
    /// The worker that finds and decodes projects' icons, started by the first job (`Inner::jobs`).
    jobs: std::cell::OnceCell<Queue<Job>>,
    found: Arc<Mutex<HashMap<String, Found>>>,
    /// The worker changed what a tile shows since the app last asked (`Icons::take_found`).
    changed: Arc<AtomicBool>,
    wake: Waker,
}

impl Inner {
    /// The icon worker's queue: its thread starts with the first job, so a window that draws only
    /// letter tiles (repository icons off, no server images) starts none, and the first frame
    /// that draws a tile doesn't start a thread.
    fn jobs(&self) -> &Queue<Job> {
        self.jobs.get_or_init(|| {
            let (c, fd, changed, wake) = (self.cache.clone(), self.found.clone(), self.changed.clone(), self.wake.clone());
            rune::task::queue("project-icons", move |job: Job| {
                    // Once the tile's entry says what it shows, and only if that moved: the app's
                    // poll then redraws what reads the icons (the image cache's own wake can come
                    // before the entry is settled).
                    if settle(&fd, &job.entry, run(&c, &job)) {
                        changed.store(true, Ordering::Release);
                        wake();
                    }
                    std::ops::ControlFlow::Continue(())
                })
        })
    }
}

/// Cached source identity and decoded image (`icon` never exists without its `Key`).
type CachedIcon = (Key, Option<Shown>);

/// Lookup lifecycle for one project-icon cache entry (`found`).
#[derive(Default)]
enum Found {
    #[default]
    Unchecked,
    /// Worker lookup is in flight for `server`, keeping any prior `cached` icon visible.
    Checking { server: (usize, u64), cached: Option<CachedIcon> },
    /// Last lookup completed at `checked` for `server`, with monotonic LRU tick `last_used`.
    Settled { checked: Instant, last_used: u64, server: (usize, u64), cached: Option<CachedIcon> },
}

enum FoundEvent {
    Check { stamp: (usize, u64), now: Instant },
    Settled { done: Option<(Key, Option<Shown>)>, now: Instant },
}

enum FoundEffect {
    None,
    Run { previous: Option<Key> },
    Settled { changed: bool },
}

impl Found {
    fn icon(&self) -> Option<&Shown> {
        match self {
            Self::Unchecked => None,
            Self::Checking { cached, .. } | Self::Settled { cached, .. } => {
                cached.as_ref().and_then(|(_, icon)| icon.as_ref())
            }
        }
    }

    fn is_fresh(&self, stamp: (usize, u64), now: Instant) -> bool {
        match self {
            Self::Checking { .. } => true,
            Self::Settled { checked, server, .. } => *server == stamp && now.saturating_duration_since(*checked) <= RECHECK,
            Self::Unchecked => false,
        }
    }

    fn touch(&mut self) {
        if let Self::Settled { last_used, .. } = self { *last_used = next_found_tick(); }
    }

    fn step(&mut self, event: FoundEvent) -> FoundEffect {
        match (std::mem::take(self), event) {
            (Self::Unchecked, FoundEvent::Check { stamp, .. }) => {
                *self = Self::Checking { server: stamp, cached: None };
                FoundEffect::Run { previous: None }
            }
            (prev @ Self::Checking { .. }, FoundEvent::Check { .. }) => {
                *self = prev;
                FoundEffect::None
            }
            (Self::Settled { checked, server, cached, .. }, FoundEvent::Check { stamp, now }) => {
                if now.saturating_duration_since(checked) > RECHECK || server != stamp {
                    let previous = cached.as_ref().map(|(k, _)| k.clone());
                    *self = Self::Checking { server: stamp, cached };
                    FoundEffect::Run { previous }
                } else {
                    *self = Self::Settled { checked, last_used: next_found_tick(), server, cached };
                    FoundEffect::None
                }
            }
            (prev, FoundEvent::Settled { done, now }) => {
                let (server, cached) = match prev {
                    Self::Unchecked => ((0, 0), None),
                    Self::Checking { server, cached } | Self::Settled { server, cached, .. } => (server, cached),
                };
                let (next_cached, changed) = match done {
                    // The same source as before: keep its pixels.
                    Some((key, None)) if cached.as_ref().is_some_and(|(k, _)| *k == key) => (cached, false),
                    Some((key, shown)) => {
                        let changed = shown.is_some() || cached.as_ref().is_some_and(|(_, i)| i.is_some());
                        (Some((key, shown)), changed)
                    }
                    None => (None, cached.is_some_and(|(_, i)| i.is_some())),
                };
                *self = Self::Settled { checked: now, last_used: next_found_tick(), server, cached: next_cached };
                FoundEffect::Settled { changed }
            }
        }
    }
}

#[derive(Clone)]
enum Shown {
    /// A full tile.
    Tile(Image, Arc<RgbaImage>),
    /// A transparent mark (a logo), drawn small on a neutral tile.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Mark(Image, Arc<RgbaImage>),
    /// An SVG, rasterized at each size it shows at, over the avatar colour as Desktop draws it.
    Vector(Arc<[u8]>, u64, Arc<RgbaImage>),
}

struct Job {
    /// The entry in `found` it settles.
    entry: String,
    #[cfg(not(target_arch = "wasm32"))]
    dir: String,
    #[cfg(not(target_arch = "wasm32"))]
    name: String,
    server: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    repo: bool,
    previous: Option<Key>,
}

impl Icons {
    pub fn new(waker: Waker) -> Icons {
        let mut icons = Icons::default();
        icons.set_waker(waker);
        icons
    }

    /// Whether the worker changed what a tile shows (an image found, or gone) since the last call:
    /// what draws the icons must be built again. Call from the app's poll.
    pub fn take_found(&self) -> bool {
        self.inner.borrow().as_ref().is_some_and(|inner| inner.changed.swap(false, Ordering::AcqRel))
    }

    /// Call from `AppSpec::setup`, before the first view.
    pub fn set_waker(&mut self, waker: Waker) { self.waker = Some(waker); }
    /// Resolve and decode in the view, so a headless snapshot's first frame shows icons.
    pub fn set_sync(&mut self, sync: bool) { self.sync = sync; }
    /// Whether to look for an icon file in the project's directory when the server has none
    /// (default on). OpenCode Desktop never does: it shows the server's image or the letter.
    pub fn set_repo_icons(&mut self, on: bool) { self.no_repo = !on; }
    /// Device pixels per point that marks and SVGs rasterize for (default 2).
    pub fn set_scale(&self, scale: f32) { self.scale.set(scale); }
    /// The mark for projects without an image (default: Gradient).
    pub fn set_look(&self, look: Look) { self.look.set(look); }
    pub fn look(&self) -> Look { self.look.get() }
    /// How images and letter tiles catch the light (default: Soft candy dome).
    pub fn set_finish(&self, finish: Finish) { self.finish.set(finish); }
    pub fn finish(&self) -> Finish { self.finish.get() }

    /// Trims cold rasterized mark tiles, adapted/vector caches, and oldest settled icon lookups
    /// down to a compact warm working set and shrinks excess table capacity at rest.
    pub fn trim_unused(&self) {
        if let Ok(mut marks) = self.marks.try_borrow_mut() { marks.trim(MAX_MARKS / 4, MAX_MARKS_BYTES / 4); }
        if let Ok(mut adapted) = self.adapted.try_borrow_mut() { trim_map(&mut adapted, MAX_ADAPTED / 4); }
        if let Ok(mut vectors) = self.vectors.try_borrow_mut() { trim_map(&mut vectors, MAX_VECTORS / 4); }
        if let Ok(inner_opt) = self.inner.try_borrow()
            && let Some(inner) = inner_opt.as_ref()
        {
            let lock = inner.found.try_lock();
            if let Ok(mut found) = lock { trim_found_to(&mut found, MAX_FOUND / 4); }
        }
    }

    fn scale(&self) -> f32 {
        let s = self.scale.get();
        if s > 0.0 { s } else { 2.0 }
    }

    fn pixel_size(&self, size_pt: f32) -> u32 {
        (size_pt * self.scale()).ceil().clamp(1.0, 1024.0) as u32
    }

    fn wait_sync(&self, img: Image) -> Image {
        if self.sync { img.wait().ok(); }
        img
    }

    fn rgba_image(&self, w: u32, h: u32, rgba: Vec<u8>) -> Image {
        let img = self.with(|inner| inner.cache.rgba(w, h, rgba));
        self.wait_sync(img)
    }

    fn with<R>(&self, f: impl FnOnce(&Inner) -> R) -> R {
        let mut inner = self.inner.borrow_mut();
        let inner = inner.get_or_insert_with(|| {
            let wake = self.waker.clone().unwrap_or_else(|| Arc::new(|| {}));
            let changed = Arc::new(AtomicBool::new(false));
            #[cfg(target_arch = "wasm32")]
            let cache_wake: Waker = {
                let (changed, wake) = (changed.clone(), wake.clone());
                Arc::new(move || {
                    changed.store(true, Ordering::Release);
                    wake();
                })
            };
            #[cfg(not(target_arch = "wasm32"))]
            let cache_wake = wake.clone();
            let cache = Arc::new(ImageCache::new(cache_wake));
            Inner { cache, jobs: std::cell::OnceCell::new(), found: Default::default(), changed, wake }
        });
        f(inner)
    }

    /// The project's real icon once it's found and decoded.
    fn found(&self, p: &Project) -> Option<Shown> {
        let server = p.image.filter(|u| find::is_data_image(u));
        if server.is_none() && (p.directory.is_empty() || self.no_repo) {
            return None;
        }
        #[cfg(target_arch = "wasm32")]
        if server.is_none() {
            return None;
        }
        let stamp = server.map_or((0, 0), stamp);
        let now = Instant::now();
        self.with(|inner| {
            if server.is_none() && !p.directory.is_empty() {
                let mut found = lock_found(&inner.found);
                if let Some(entry) = found.get_mut(p.directory)
                    && entry.is_fresh(stamp, now)
                {
                    entry.touch();
                    return ready_icon(entry);
                }
            }
            let dir = if p.directory.is_empty() { format!("id:{}", p.id) } else { p.directory.to_owned() };
            // Two servers can hold the same folder with different images: each image is its own entry.
            let entry = if server.is_some() { format!("{dir}\n{stamp:?}") } else { dir.clone() };
            let mut result = None;
            let job = {
                let mut found = lock_found(&inner.found);
                trim_found(&mut found, &entry);
                let f = found.entry(entry.clone()).or_default();
                match f.step(FoundEvent::Check { stamp, now }) {
                    FoundEffect::Run { previous } => Some(Job {
                        entry: entry.clone(),
                        #[cfg(not(target_arch = "wasm32"))]
                        dir,
                        #[cfg(not(target_arch = "wasm32"))]
                        name: p.name.to_owned(),
                        server: server.map(str::to_owned),
                        #[cfg(not(target_arch = "wasm32"))]
                        repo: !self.no_repo,
                        previous,
                    }),
                    FoundEffect::None | FoundEffect::Settled { .. } => {
                        result = ready_icon(f);
                        None
                    }
                }
            };
            if let Some(job) = job {
                if self.sync {
                    let done = run(&inner.cache, &job);
                    if let Some((_, Some(Shown::Tile(i, _) | Shown::Mark(i, _)))) = &done { i.wait().ok(); }
                    settle(&inner.found, &entry, done);
                } else {
                    inner.jobs().send(job).ok();
                }
                let found = lock_found(&inner.found);
                return found.get(&entry).and_then(ready_icon);
            }
            result
        })
    }

    fn vector(&self, bytes: &Arc<[u8]>, hash: u64, size_pt: f32) -> Image {
        let px = (size_pt * self.scale()).ceil() as u32;
        cached_or(&self.vectors, MAX_VECTORS, (hash, px), || {
            let img = self.with(|inner| inner.cache.svg(bytes.clone(), size_pt, self.scale()));
            self.wait_sync(img)
        })
    }

    /// The project's icon at `size_pt` square: its image, else a mark in the current look.
    pub fn view<'a>(&self, pal: &Palette, project: impl Into<Project<'a>>, size_pt: f32) -> El {
        self.view_with_label(pal, project, size_pt, None, false)
    }

    /// [`Self::view`] with an optional shortcut label (`project-avatar.tsx` `label`,
    /// `tab-nav.css` #63089): when `show_label` is true, the tile snaps immediately to its
    /// `1..=9` keycap and back on release.
    pub fn view_with_label<'a>(
        &self,
        pal: &Palette,
        project: impl Into<Project<'a>>,
        size_pt: f32,
        label: Option<&str>,
        show_label: bool,
    ) -> El {
        let project = project.into();
        let held = label.filter(|_| show_label);
        self.found_view(pal, &project, size_pt, held)
            .unwrap_or_else(|| self.mark_with_label(pal, project, size_pt, self.look(), held))
    }

    /// The project's real icon at `size_pt` square, or None while there's none (no mark).
    pub fn image<'a>(&self, pal: &Palette, project: impl Into<Project<'a>>, size_pt: f32) -> Option<El> {
        self.found_view(pal, &project.into(), size_pt, None)
    }

    fn adapted_image(&self, id: AdaptedKey, src: &RgbaImage, dark: bool) -> Option<Image> {
        cached_or(&self.adapted, MAX_ADAPTED, (id, dark), || {
            keycap::adapt_monochrome(src, dark).map(|rgba| self.rgba_image(src.width(), src.height(), rgba))
        })
    }

    fn source_image(&self, shown: Shown, size_pt: f32, dark: bool) -> (Image, bool) {
        let mark = matches!(shown, Shown::Mark(..));
        let image = match shown {
            Shown::Tile(img, src) | Shown::Mark(img, src) =>
                self.adapted_image(AdaptedKey::Raster(img.id()), &src, dark).unwrap_or(img),
            Shown::Vector(bytes, hash, src) => self.adapted_image(AdaptedKey::Vector(hash), &src, dark)
                .unwrap_or_else(|| self.vector(&bytes, hash, size_pt)),
        };
        (image, mark)
    }

    fn found_view(&self, pal: &Palette, project: &Project, size_pt: f32, held: Option<&str>) -> Option<El> {
        let shown = self.found(project)?;
        if let Some(num) = held {
            return Some(keycap::shortcut(pal, num, size_pt));
        }
        let vector = matches!(shown, Shown::Vector(..));
        let (image, mark) = self.source_image(shown, size_pt, pal.dark);
        if vector {
            // Vector pictograms already have transparent surroundings. Keep their ink
            // directly on the surface instead of adding a rounded tile behind it.
            return Some(
                el().size(size_pt, size_pt)
                    .child(el().key("image").pixels_fit(image.pixels(), SurfaceFit::Fit).size(size_pt, size_pt))
                    .a11y_hidden(),
            );
        }
        let el = el().key("image").pixels_fit(image.pixels(), if mark { SurfaceFit::Fit } else { SurfaceFit::Fill });
        Some(keycap::tile(pal, if mark { keycap::Body::Mark(el) } else { keycap::Body::Full(el) }, size_pt))
    }

    /// Single-quad pre-baked `Style::Desktop` monogram tile cached in [`Self::marks`].
    ///
    /// Collapses the 5-6 live primitives (surface rect + glyph + 2-segment radial dome + gradient
    /// ring + light-mode drop shadow) into one device-pixel-aligned `Kind::Image` leaf so shrunk
    /// unread tabs hit Rune's `InlineCutout` fast path and `image_fast` / 1:1 nearest promotion.
    /// Returns `None` for forced-colors themes, invalid sizes, or while an off-thread decode is
    /// still pending, falling back cleanly to [`keycap::tile`].
    fn desktop_monogram(&self, pal: &Palette, ch: char, chosen: Option<usize>, size_pt: f32) -> Option<El> {
        if pal.forced || !size_pt.is_finite() || size_pt <= 0.0 {
            return None;
        }
        let scale = self.scale();
        let px = (size_pt * scale).round().clamp(1.0, 1024.0) as u32;
        let pad_px = keycap::desktop_pad_px(pal.dark, size_pt, scale);
        let canvas = px.checked_add(pad_px.checked_mul(2)?)?;
        let variant = chosen.unwrap_or(8);
        let key = MarkKey {
            seed: MarkSeedRef::Initial(ch),
            dark: pal.dark,
            variant,
            px,
            pad_px,
            pt_bits: size_pt.to_bits(),
            look: (Style::Desktop, 0, 0),
            palette_hash: desktop_palette_hash(pal, chosen),
        };
        let img = if let Some(hit) = self.marks.borrow_mut().touch(&key) {
            hit
        } else {
            let rgba = keycap::desktop_rgba(pal, ch, chosen, size_pt, px, pad_px)?;
            let img = self.rgba_image(canvas, canvas, rgba);
            self.marks.borrow_mut().insert(key.into_owned(), img.clone(), canvas);
            img
        };
        if !img.is_ready() {
            return None;
        }
        if pad_px == 0 {
            // `desktop_rgba` already 4x4-supersamples the rounded squircle into alpha; omit GPU
            // `.radius()` so corners are never double-antialiased.
            // Use `Stretch` (`object-fit: fill`), not `Fill` (`cover`): at fractional zoom/DPI a square
            // box can snap to e.g. 18×17 px, and `Fill` crops texel row 0 (the top bevel rim).
            return Some(el().size(size_pt, size_pt).pixels_fit(img.pixels(), SurfaceFit::Stretch).a11y_hidden());
        }
        // Light mode bakes the soft `lift` drop shadow into a symmetric `pad_px` apron centred in
        // the `size_pt × size_pt` box so layout stays exact without fractional-scale drift while
        // emitting one `Kind::Image` leaf (`InlineCutout` + 1:1 texel alignment).
        let canvas_pt = canvas as f32 / scale;
        let offset_pt = (size_pt - canvas_pt) * 0.5;
        Some(
            el().size(size_pt, size_pt)
                .a11y_hidden()
                .child(
                    el().key("tile")
                        .absolute(offset_pt, offset_pt)
                        .size(canvas_pt, canvas_pt)
                        .pixels_fit(img.pixels(), SurfaceFit::Stretch),
                ),
        )
    }

    /// A procedural mark's tile before its letter: one image per seed, look, colour and size
    /// (the flat avatar colour until it's ready).
    fn face(&self, pal: &Palette, seed: &str, variant: usize, look: Look, size_pt: f32) -> El {
        let px = self.pixel_size(size_pt);
        let pt_bits = if size_pt == 0.0 { 0 } else { size_pt.to_bits() };
        let key = MarkKey {
            seed: MarkSeedRef::Seed(seed),
            dark: pal.dark,
            variant,
            px,
            pad_px: 0,
            pt_bits,
            look: look.key(),
            palette_hash: procedural_palette_hash(pal, seed, variant),
        };
        let img = if let Some(hit) = self.marks.borrow_mut().touch(&key) {
            hit
        } else {
            let img = self.rgba_image(px, px, styles::draw(pal, seed, variant, &look, size_pt, px));
            self.marks.borrow_mut().insert(key.into_owned(), img.clone(), px);
            img
        };
        let radius = size_pt * styles::RADIUS;
        if img.is_ready() {
            return el().size(size_pt, size_pt).radius(radius).pixels_fit(img.pixels(), SurfaceFit::Stretch);
        }
        let (bg, border) = pal.avatars[variant];
        el().size(size_pt, size_pt).radius(radius).fill(bg).box_shadow(ring(border))
    }

    /// The procedural mark alone, in `look`.
    pub fn mark<'a>(&self, pal: &Palette, project: impl Into<Project<'a>>, size_pt: f32, look: Look) -> El {
        self.mark_with_label(pal, project, size_pt, look, None)
    }

    fn mark_with_label<'a>(&self, pal: &Palette, project: impl Into<Project<'a>>, size_pt: f32, look: Look, held: Option<&str>) -> El {
        let project = project.into();
        let seed = if project.name.is_empty() { project.id } else { project.name };
        let chosen = chosen_color(project.color);
        if look.style == Style::Desktop {
            if let Some(num) = held {
                return keycap::shortcut(pal, num, size_pt);
            }
            let first = desktop_first_char(&project, seed);
            let chosen_idx = chosen.filter(|&v| v < 8);
            if let Some(ch) = keycap::desktop_monogram_char(first)
                && let Some(baked) = self.desktop_monogram(pal, ch, chosen_idx, size_pt)
            {
                return baked;
            }
            return keycap::tile(pal, keycap::Body::Letter(initial_letter(first).as_str(), chosen_idx), size_pt);
        }
        let variant = chosen.unwrap_or((styles::hash(seed) % 8) as usize);
        let tile = self.face(pal, seed, variant, look, size_pt);
        let mut content = Vec::new();
        if look.style.lettered() {
            let letter = initial_letter(seed.chars().find(|c| c.is_alphanumeric()));
            content.push(text(letter.as_str()).key("avatar-initial").font(TextStyle::new(size_pt * 11.0 / 16.0, 530.0).lh(size_pt)).color(pal.fg));
        }
        if look.style == Style::Pop {
            let letter = initial_letter(seed.chars().find(|c| c.is_alphanumeric()));
            let font = TextStyle::new(size_pt * 0.74, 860.0).lh(size_pt);
            let (ink, shadow) = funky::pop_ink();
            let off = (size_pt * 0.07).max(1.0);
            let layer = |dx: f32, color: Color| {
                el().absolute(dx, dx).size(size_pt, size_pt).center().child(text(letter.as_str()).font(font).color(color))
            };
            content.extend([layer(off * 0.5, shadow), layer(-off * 0.5, ink)]);
        }
        // Art drawn into the tile itself stays put, so the number brings the avatar colour over it.
        let label_bg = (!look.style.lettered()).then(|| pal.avatars[variant].0);
        swap(pal, tile, content, held, label_bg, size_pt)
    }
}

/// `content` centred on `tile`, or `held` (`1..=9`) swapped immediately into its place while Mod is held.
fn swap(pal: &Palette, tile: El, content: Vec<El>, held: Option<&str>, label_bg: Option<Color>, size_pt: f32) -> El {
    let Some(num) = held else {
        return content.into_iter().fold(tile.center(), |t, c| t.child(c)).a11y_hidden();
    };
    let font = TextStyle::new(size_pt * 11.0 / 16.0, 600.0).lh(size_pt).features("\"tnum\"");
    let mut layer = el().key("avatar-label").absolute(0.0, 0.0).size(size_pt, size_pt).center().a11y_hidden();
    if let Some(bg) = label_bg {
        layer = layer.fill(bg).radius(size_pt * styles::RADIUS);
    }
    tile.child(layer.child(text(num).font(font).color(pal.fg))).a11y_hidden()
}
fn initial_letter(first: Option<char>) -> keycap::InitialLetter { keycap::InitialLetter::from_opt(first) }

fn desktop_first_char(project: &Project, seed: &str) -> Option<char> {
    let source = if project.name.is_empty() { opencode_kit::path::basename(project.directory) } else { project.name };
    source.chars().next().or_else(|| seed.chars().next())
}

/// Records what the lookup found for `dir`; true when what its tile shows changed.
fn settle(found: &Mutex<HashMap<String, Found>>, dir: &str, done: Option<(Key, Option<Shown>)>) -> bool {
    let mut found = lock_found(found);
    let f = found.entry(dir.to_owned()).or_default();
    matches!(f.step(FoundEvent::Settled { done, now: Instant::now() }), FoundEffect::Settled { changed: true })
}

/// Desktop's `box-shadow: inset 0 0 0 0.5px` (`project-avatar.css`): a ring just inside the tile,
/// at its fractional width.
fn ring(c: Color) -> rune::Shadow { rune::Shadow { spread: 0.5, color: c, inset: true, ..rune::Shadow::default() } }

/// Desktop's avatar colour names, as indices into `Palette::avatars`.
fn chosen_color(name: &str) -> Option<usize> {
    let name = match name { "mint" => "cyan", "lime" => "green", n => n };
    ["orange", "yellow", "cyan", "green", "red", "pink", "blue", "purple", "gray"].iter().position(|n| *n == name)
}

fn ready_icon(found: &Found) -> Option<Shown> {
    found.icon().cloned().filter(|s| match s {
        Shown::Tile(i, _) | Shown::Mark(i, _) => i.is_ready() && i.error().is_none(),
        Shown::Vector(..) => true,
    })
}

fn stamp(url: &str) -> (usize, u64) {
    let b = url.as_bytes();
    let head = &b[..b.len().min(256)];
    let tail = &b[b.len().saturating_sub(256)..];
    (b.len(), styles::fnv_pair(head, tail))
}

/// Resolves a job: its source and, when that changed, the decoded icon. None when there is no
/// icon at all.
fn run(cache: &ImageCache, job: &Job) -> Option<(Key, Option<Shown>)> {
    if let Some(url) = &job.server {
        let key = Key(format!("server:{:?}", stamp(url)), SystemTime::UNIX_EPOCH);
        if job.previous.as_ref() == Some(&key) {
            return Some((key, None));
        }
        match find::data_url(url) {
            Some(Data::Svg(bytes)) => {
                let hash = styles::fnv(&bytes);
                #[cfg(not(target_arch = "wasm32"))]
                let miniature = unread::svg_miniature(&bytes)?;
                #[cfg(target_arch = "wasm32")]
                let miniature = unread::svg_miniature(&bytes).unwrap_or_else(RgbaImage::empty);
                return Some((key, Some(Shown::Vector(bytes.into(), hash, Arc::new(miniature)))));
            }
            Some(Data::Raster(bytes)) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    // Desktop's `<img>` fills the tile as it is (`object-fit: cover`), never trimmed or
                    // set small on a plate as a found repo icon is. Decode and cover-crop directly to
                    // `PX` through Rune's bounded raster pipeline so a 4K server icon never allocates
                    // a full-size 16 B/px f32 `Buf`.
                    let limits = rune::ImageLimits::new()
                        .with_max_source_side(4096)
                        .with_max_source_alloc(64 * 1024 * 1024)
                        .with_max_side(4096)
                        .with_max_alloc(64 * 1024 * 1024);
                    if let Ok(rgba) = rune::raster_rgba_cover(&bytes, PX, limits) {
                        let image = cache.rgba(PX, PX, rgba.as_slice());
                        let src = Arc::new(RgbaImage::from_raw(PX, PX, rgba).unwrap_or_else(|| RgbaImage::new(PX, PX)));
                        return Some((key, Some(Shown::Tile(image, src))));
                    }
                }
                #[cfg(target_arch = "wasm32")]
                {
                    // Browser builds omit pure-Rust image codecs and decode server rasters natively
                    // through `ImageCache::load_scaled` (`createImageBitmap`), capped at `PX` (64 px)
                    // to match native's tile budget. Leave CPU pixel mirror empty so monochrome
                    // adaptation, hue extraction, and unread-notch fallback stay clean.
                    let image = cache.load_scaled(Arc::<[u8]>::from(bytes), (PX / 2) as f32, 2.0);
                    let src = Arc::new(RgbaImage::empty());
                    return Some((key, Some(Shown::Tile(image, src))));
                }
            }
            None => {}
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !job.repo || job.dir.is_empty() || job.dir.starts_with("id:") {
            return None;
        }
        let mut cands = find::candidates(Path::new(&job.dir), &job.name);
        cands.sort_by_key(|c| c.rank());
        for c in cands {
            let Some(key) = c.key() else { continue };
            if job.previous.as_ref() == Some(&key) {
                return Some((key, None));
            }
            if let Some((buf, trim)) = find::decode(&c) {
                return Some((key, Some(finish(cache, buf, trim))));
            }
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn finish(cache: &ImageCache, buf: Buf, trim: bool) -> Shown {
    let buf = if trim { buf.trim() } else { buf };
    let mark = buf.coverage() < 0.6;
    raster(cache, buf, mark)
}

#[cfg(not(target_arch = "wasm32"))]
fn raster(cache: &ImageCache, buf: Buf, mark: bool) -> Shown {
    let rgba = buf.resize(PX, PX).to_rgba8();
    let image = cache.rgba(PX, PX, rgba.as_slice());
    let src = Arc::new(RgbaImage::from_raw(PX, PX, rgba).unwrap_or_else(|| RgbaImage::new(PX, PX)));
    if mark { Shown::Mark(image, src) } else { Shown::Tile(image, src) }
}
