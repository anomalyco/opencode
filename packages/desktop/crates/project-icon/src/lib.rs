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
mod tint;
mod unread;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use rune::task::Queue;
use std::sync::atomic::{AtomicBool, Ordering};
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
const MAX_MARKS: usize = 256;
const MAX_LIGHTS: usize = 64;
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

fn trim_found(found: &mut HashMap<String, Found>, incoming: &str) {
    if found.len() < MAX_FOUND || found.contains_key(incoming) {
        return;
    }
    let target = MAX_FOUND * 3 / 4;
    let mut settled: Vec<(Instant, String)> = found
        .iter()
        .filter_map(|(k, v)| match v {
            Found::Settled { checked, .. } => Some((*checked, k.clone())),
            Found::Unchecked | Found::Checking { .. } => None,
        })
        .collect();
    settled.sort_unstable_by_key(|(t, _)| *t);
    for (_, k) in settled {
        if found.len() < target {
            break;
        }
        found.remove(&k);
    }
    if found.capacity() > found.len().saturating_mul(2).saturating_add(32) {
        found.shrink_to(found.len().max(32));
    }
}

/// Seed (empty for Desktop), dark, colour, pixels, look, finish, and whether its ring is left off.
type MarkKey = (String, bool, usize, u32, (Style, i32, i32), Finish, bool);

/// Content-addressed identity for theme-adapted monochrome icons and icon hues (`Image::id()`
/// BLAKE3 digest for rasters, precomputed byte digest for SVGs) so frames never hash pixel buffers.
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
    marks: RefCell<HashMap<MarkKey, Image>>,
    lights: RefCell<HashMap<(Finish, bool, u32, u32), Image>>,
    adapted: RefCell<HashMap<(AdaptedKey, bool), Option<Image>>>,
    hues: RefCell<HashMap<AdaptedKey, Option<f32>>>,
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
    /// Last lookup completed at `checked` for `server`.
    Settled { checked: Instant, server: (usize, u64), cached: Option<CachedIcon> },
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
            (Self::Settled { checked, server, cached }, FoundEvent::Check { stamp, now }) => {
                if now.saturating_duration_since(checked) > RECHECK || server != stamp {
                    let previous = cached.as_ref().map(|(k, _)| k.clone());
                    *self = Self::Checking { server: stamp, cached };
                    FoundEffect::Run { previous }
                } else {
                    *self = Self::Settled { checked, server, cached };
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
                *self = Self::Settled { checked: now, server, cached: next_cached };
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
        let dir = if p.directory.is_empty() { format!("id:{}", p.id) } else { p.directory.to_owned() };
        // Two servers can hold the same folder with different images: each image is its own entry.
        let entry = if server.is_some() { format!("{dir}\n{stamp:?}") } else { dir.clone() };
        self.with(|inner| {
            let job = {
                let mut found = lock_found(&inner.found);
                trim_found(&mut found, &entry);
                let f = found.entry(entry.clone()).or_default();
                match f.step(FoundEvent::Check { stamp, now: Instant::now() }) {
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
                    FoundEffect::None | FoundEffect::Settled { .. } => None,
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
            }
            lock_found(&inner.found).get(&entry)?.icon().cloned().filter(|s| match s {
                Shown::Tile(i, _) | Shown::Mark(i, _) => i.is_ready() && i.error().is_none(),
                Shown::Vector(..) => true,
            })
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

    /// What lies over a tile in the current finish: Desktop's inset ring in `ring`, or the light,
    /// which draws its own edge.
    fn top(&self, size_pt: f32, image: bool, ring_color: Color) -> El {
        let finish = self.finish();
        let radius = size_pt * styles::RADIUS;
        let mut top = el().key("ring").absolute(0.0, 0.0).size(size_pt, size_pt).radius(radius);
        if finish.ringed() && ring_color.a > 0.0 {
            top = top.box_shadow(ring(ring_color));
        }
        if !finish.lit() {
            return top;
        }
        let px = self.pixel_size(size_pt);
        let key = (finish, image, px, (size_pt * 4.0).round() as u32);
        let img = cached_or(&self.lights, MAX_LIGHTS, key, || {
            self.rgba_image(px, px, finish::light(finish, image, size_pt, px))
        });
        let light = el().key("light").absolute(0.0, 0.0).size(size_pt, size_pt).radius(radius).pixels_fit(img.pixels(), SurfaceFit::Fill);
        top.child(light)
    }

    /// A finished tile: soft candy dome casts a light-mode shadow; lit finishes cast theirs.
    fn lift(&self, pal: &Palette, tile: El, size_pt: f32) -> El {
        match self.finish() {
            Finish::Dome => keycap::lift(pal, tile, size_pt),
            finish if finish.lit() => finish::shadows(finish, tile, size_pt, pal.dark),
            _ => tile,
        }
    }

    /// The project's real icon at `size_pt` square, or None while there's none (no mark).
    pub fn image<'a>(&self, pal: &Palette, project: impl Into<Project<'a>>, size_pt: f32) -> Option<El> {
        self.found_view(pal, &project.into(), size_pt, None)
    }

    fn adapted_image(&self, id: AdaptedKey, src: &RgbaImage, dark: bool) -> Option<Image> {
        cached_or(&self.adapted, MAX_LIGHTS, (id, dark), || {
            keycap::adapt_monochrome(src, dark).map(|rgba| self.rgba_image(src.width(), src.height(), rgba))
        })
    }

    fn found_view(&self, pal: &Palette, project: &Project, size_pt: f32, held: Option<&str>) -> Option<El> {
        let shown = self.found(project)?;
        if self.finish() == Finish::Dome {
            if let Some(num) = held {
                return Some(keycap::shortcut(pal, num, size_pt));
            }
            let img_el = |img: Image, fit: SurfaceFit| el().key("image").pixels_fit(img.pixels(), fit);
            let body = match shown {
                Shown::Tile(img, src) => keycap::Body::Full(img_el(self.adapted_image(AdaptedKey::Raster(img.id()), &src, pal.dark).unwrap_or(img), SurfaceFit::Fill)),
                Shown::Mark(img, src) => keycap::Body::Mark(img_el(self.adapted_image(AdaptedKey::Raster(img.id()), &src, pal.dark).unwrap_or(img), SurfaceFit::Fit)),
                Shown::Vector(bytes, hash, src) => {
                    let use_img = self.adapted_image(AdaptedKey::Vector(hash), &src, pal.dark).unwrap_or_else(|| self.vector(&bytes, hash, size_pt));
                    keycap::Body::Full(img_el(use_img, SurfaceFit::Fill))
                }
            };
            return Some(keycap::tile(pal, body, size_pt));
        }
        let radius = size_pt * styles::RADIUS;
        let variant = chosen_color(project.color).unwrap_or(8);
        Some(match shown {
            Shown::Tile(img, _) => self.picture(pal, &img, variant, size_pt, held),
            Shown::Mark(img, _) => {
                let inner = el().key("image").size(size_pt * 0.75, size_pt * 0.75).pixels_fit(img.pixels(), SurfaceFit::Fit);
                let surface = el().size(size_pt, size_pt).radius(radius).fill(pal.tile);
                // The neutral tile can be near white in light mode: the number brings its avatar
                // colour, so it never sits white on white.
                self.framed(pal, surface, inner, pal.ring, size_pt, held, Some(pal.avatars[variant].0))
            }
            Shown::Vector(bytes, hash, _) => self.picture(pal, &self.vector(&bytes, hash, size_pt), variant, size_pt, held),
        })
    }

    /// An image on the letter tile's own surface (`project-avatar.css`): the avatar colour, gray
    /// unless one is chosen, with its sheen, so a transparent logo sits on the same squircle as
    /// a letter, and the ring drawn once, over the image, so every icon keeps its edge.
    fn picture(&self, pal: &Palette, img: &Image, variant: usize, size_pt: f32, held: Option<&str>) -> El {
        let radius = size_pt * styles::RADIUS;
        let pic = el().key("image").size(size_pt, size_pt).radius(radius).pixels_fit(img.pixels(), SurfaceFit::Fill);
        let surface = self.face(pal, "", variant, Look::style(Style::Desktop), size_pt, true);
        self.framed(pal, surface, pic, pal.avatars[variant].1, size_pt, held, None)
    }

    /// `content` on `surface`, snapping to `held` when Mod is held (on `label_bg`), and the
    /// finish (ring or light, and its shadow) over both.
    #[allow(clippy::too_many_arguments)]
    fn framed(&self, pal: &Palette, surface: El, content: El, border: Color, size_pt: f32, held: Option<&str>, label_bg: Option<Color>) -> El {
        let tile = swap(pal, surface, vec![content], held, label_bg, size_pt);
        self.lift(pal, tile.child(self.top(size_pt, true, border)), size_pt)
    }

    /// A mark's tile before its letter: one image per look, colour, size and finish, shared by
    /// every project that draws the same (the flat avatar colour until it's ready). `ringless`
    /// leaves Desktop's ring off, for a tile whose ring is drawn over what it holds.
    fn face(&self, pal: &Palette, seed: &str, variant: usize, look: Look, size_pt: f32, ringless: bool) -> El {
        let finish = self.finish();
        let desktop = look.style == Style::Desktop;
        let ringless = ringless && desktop;
        // Desktop's letter tile under a light that draws its own edge gets a ringless body.
        let lit_body = desktop && !finish.ringed();
        let px = self.pixel_size(size_pt);
        // Desktop's tile is its colour, size and finish alone (the letter is text over it): every
        // project of a colour shares one image, so a list of projects draws one tile, not one each.
        let named = if desktop { String::new() } else { seed.to_owned() };
        let key = (named, pal.dark, variant, px, look.key(), if desktop { finish } else { Finish::Flat }, ringless && !lit_body);
        let img = cached_or(&self.marks, MAX_MARKS, key, || {
            let rgba = if lit_body {
                finish::body(pal, variant, finish, px)
            } else if ringless {
                styles::desktop_body(pal, variant, size_pt, px)
            } else {
                styles::draw(pal, seed, variant, &look, size_pt, px)
            };
            self.rgba_image(px, px, rgba)
        });
        let radius = size_pt * styles::RADIUS;
        if img.is_ready() {
            return el().size(size_pt, size_pt).radius(radius).pixels_fit(img.pixels(), SurfaceFit::Fill);
        }
        let (bg, border) = pal.avatars[variant];
        let tile = el().size(size_pt, size_pt).radius(radius).fill(bg);
        // A lifted tile keeps the drop shadows it has once its image is ready, in their places,
        // so they don't morph from the placeholder's ring when it arrives.
        if (desktop && finish.lit()) || ringless { tile } else { tile.box_shadow(ring(border)) }
    }

    /// The procedural mark alone, in `look`.
    pub fn mark<'a>(&self, pal: &Palette, project: impl Into<Project<'a>>, size_pt: f32, look: Look) -> El {
        self.mark_with_label(pal, project, size_pt, look, None)
    }

    fn mark_with_label<'a>(&self, pal: &Palette, project: impl Into<Project<'a>>, size_pt: f32, look: Look, held: Option<&str>) -> El {
        let project = project.into();
        let seed = if project.name.is_empty() { project.id } else { project.name };
        let chosen = chosen_color(project.color);
        if look.style == Style::Desktop && self.finish() == Finish::Dome {
            if let Some(num) = held {
                return keycap::shortcut(pal, num, size_pt);
            }
            return keycap::tile(pal, keycap::Body::Letter(desktop_initial(&project, seed), chosen.filter(|&v| v < 8)), size_pt);
        }
        // Desktop shows gray unless a colour is chosen; the others pick one from the name.
        let variant = match look.style {
            Style::Desktop => chosen.unwrap_or(8),
            _ => chosen.unwrap_or((styles::hash(seed) % 8) as usize),
        };
        let tile = self.face(pal, seed, variant, look, size_pt, false);
        let lifted = look.style == Style::Desktop && self.finish().lit();
        let mut content = Vec::new();
        if look.style.lettered() {
            // Desktop: the first character of the name (an unnamed project's folder), upper-cased;
            // the others skip punctuation.
            let letter = if look.style == Style::Desktop { desktop_initial(&project, seed) } else { initial_letter(seed.chars().find(|c| c.is_alphanumeric())) };
            // Desktop's 11 px semibold letter in a 16 px tile.
            content.push(text(letter).key("avatar-initial").font(TextStyle::new(size_pt * 11.0 / 16.0, 530.0).lh(size_pt)).color(pal.fg));
        }
        if look.style == Style::Pop {
            let letter = initial_letter(seed.chars().find(|c| c.is_alphanumeric()));
            let font = TextStyle::new(size_pt * 0.74, 860.0).lh(size_pt);
            let (ink, shadow) = funky::pop_ink();
            let off = (size_pt * 0.07).max(1.0);
            let layer = |dx: f32, color: Color| {
                el().absolute(dx, dx).size(size_pt, size_pt).center().child(text(letter.clone()).font(font).color(color))
            };
            content.extend([layer(off * 0.5, shadow), layer(-off * 0.5, ink)]);
        }
        // Art drawn into the tile itself stays put, so the number brings the avatar colour over it.
        let label_bg = (!look.style.lettered()).then(|| pal.avatars[variant].0);
        let mut tile = swap(pal, tile, content, held, label_bg, size_pt);
        if lifted {
            // The light goes over the letter, as iOS's does.
            tile = tile.child(self.top(size_pt, false, Color::TRANSPARENT));
            return self.lift(pal, tile, size_pt);
        }
        tile
    }
}

/// `content` centred on `tile`, or `held` (`1..=9`) swapped immediately into its place while Mod is held.
fn swap(pal: &Palette, tile: El, content: Vec<El>, held: Option<&str>, label_bg: Option<Color>, size_pt: f32) -> El {
    let Some(num) = held else {
        return content.into_iter().fold(tile.center(), |t, c| t.child(c));
    };
    let font = TextStyle::new(size_pt * 11.0 / 16.0, 600.0).lh(size_pt).features("\"tnum\"");
    let mut layer = el().key("avatar-label").absolute(0.0, 0.0).size(size_pt, size_pt).center().a11y_hidden();
    if let Some(bg) = label_bg {
        layer = layer.fill(bg).radius(size_pt * styles::RADIUS);
    }
    tile.child(layer.child(text(num).font(font).color(pal.fg)))
}
fn initial_letter(first: Option<char>) -> String { first.map_or_else(|| "?".to_owned(), |c| c.to_uppercase().to_string()) }

fn desktop_initial(project: &Project, seed: &str) -> String {
    let source = if project.name.is_empty() { opencode_kit::path::basename(project.directory) } else { project.name };
    initial_letter(source.chars().next().or_else(|| seed.chars().next()))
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

fn stamp(url: &str) -> (usize, u64) {
    let b = url.as_bytes();
    let ends = [&b[..b.len().min(256)], &b[b.len().saturating_sub(256)..]].concat();
    (b.len(), styles::fnv(&ends))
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
                    // set small on a plate as a found repo icon is. Pre-crop/downscale before `Buf`
                    // (16 B/px f32) so a 4K server icon never spikes hundreds of megabytes for a 64 px tile.
                    if let Ok(mut reader) = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format() {
                        let mut limits = image::Limits::default();
                        limits.max_image_width = Some(4096);
                        limits.max_image_height = Some(4096);
                        limits.max_alloc = Some(64 * 1024 * 1024);
                        reader.limits(limits);
                        if let Ok(icon) = reader.decode() {
                            let rgba = if icon.width().max(icon.height()) > PX * 4 {
                                icon.resize_to_fill(PX * 2, PX * 2, image::imageops::FilterType::Triangle).into_rgba8()
                            } else {
                                icon.into_rgba8()
                            };
                            let buf = Buf::from_rgba8(&rgba).cover();
                            return Some((key, Some(raster(cache, buf, false))));
                        }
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
