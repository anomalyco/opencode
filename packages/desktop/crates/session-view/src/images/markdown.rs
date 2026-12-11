//! Pictures for markdown in replies, as Desktop reads them: an image's file through the server
//! (`readLocalImage`: a relative path in the session's directory, an absolute one in its own, a
//! machine's file, `lnx:/home/kit/a.png`, by its machine path with no directory),
//! a web image and an external link's favicon (`markdown.tsx`'s `markExternalLinkFavicons`)
//! from the web. Each is fetched once on a worker thread and decoded by Rune's image cache.

#[cfg(target_arch = "wasm32")]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune::{Image, ImageCache, Pixels, Waker};

use crate::media::parse::{favicon_host, has_image_suffix, percent_decode_path, percent_encode};

use super::FullLoad;
#[cfg(target_arch = "wasm32")]
use super::budget::{VisibilityEffect, VisibilityEvent, VisibilityMode, step_visibility};
use super::budget::{self, GLOBAL_MD_BYTES_BUDGET, GLOBAL_MD_PIXEL_BUDGET, GLOBAL_MD_REST_BYTES_BUDGET, GLOBAL_MD_REST_PIXEL_BUDGET, MD_BYTES_BUDGET, MD_MAX_FAILED_ENTRIES, MD_PIXEL_BUDGET, MD_REST_BYTES_BUDGET, MD_REST_PIXEL_BUDGET, PeerScope, Residency, ResidencyClock, TrimOutcome};
use super::cache::{FAVICON_MAX_PT, MD_MAX_PT, Retention, Thumb, cap_matching, decode_thumb, dimensions, display_scale, evict_lru_while, is_recent_frame, load_full, md_effective_pt, shrink_map};
/// Maximum simultaneous markdown image fetch+decode worker tasks (bounds peak RAM).
const MAX_READERS: usize = 4;

/// Reads a file through the server: `(directory, path)` to its bytes.
pub type FileFetch = Arc<dyn Fn(&str, &str) -> Result<Vec<u8>, String> + Send + Sync>;
/// Fetches a URL from the web.
pub type WebFetch = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

/// What a source is fetched from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Source {
    File { directory: String, path: String },
    Web(String),
}

fn source_mime(source: &Source) -> &'static str {
    let name = match source {
        Source::File { path, .. } => path.as_str(),
        Source::Web(url) => url.split(['?', '#']).next().unwrap_or(""),
    };
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("apng") => "image/apng",
        Some("svg") => "image/svg+xml",
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => "image/png",
    }
}

/// Where a source's picture is.
enum Slot {
    Fetching,
    /// The decoding/decoded scaled picture and its encoded bytes (kept intact so lightbox/copy/drag
    /// always work; current-frame and mounted-element `live` tokens protect against eviction).
    Decoding { image: Image, bytes: Arc<[u8]>, size: Option<[u32; 2]>, thumb: Thumb, last_used: u64, last_frame: u64, live: Arc<()> },
    /// Its encoded bytes only: let go of its decoded CPU pixels (`rest` / LRU).
    /// The next ask decodes them again, with no fetch.
    Held { bytes: Arc<[u8]>, size: Option<[u32; 2]>, last_used: u64, live: Arc<()> },
    Failed(String),
}

impl Slot {
    fn reload_charge(&self) -> usize {
        let Self::Decoding { thumb, bytes, .. } = self else { return 0 };
        thumb.reload_charge(bytes.len())
    }

    fn demote(&mut self) -> Option<(bool, usize)> {
        let Slot::Decoding { image, bytes, size, thumb, last_used, live, .. } = self else { return None };
        let cancelled = !image.is_ready();
        let freed = thumb.weight(image, bytes.len());
        let sz = (*size).or_else(|| image.size());
        *self = Slot::Held { bytes: bytes.clone(), size: sz, last_used: *last_used, live: live.clone() };
        Some((cancelled, freed))
    }
}

/// Where a site's favicon stands (`site-icon.tsx`'s `loading | loaded | failed`).
pub enum SiteIcon {
    Loading,
    Loaded(Pixels),
    Failed,
}

/// Where pictures are fetched from: the live server's file reads and the web.
#[derive(Clone)]
struct Fetches {
    files: FileFetch,
    web: WebFetch,
}

/// Whether markdown can fetch pictures yet. A window draws a restored session from its saved
/// copy before it connects, so images wait for the host's waker and fetches; the worker starts
/// with the first image asked for, and a new fetch (a reconnect, another server) or waker
/// starts a new one, the old one finishing what it was asked first.
type ReadWork = (Source, f32, f32, Retention);
type ReadPool = Arc<Mutex<(VecDeque<ReadWork>, usize)>>;

enum Enqueue {
    /// Fetcher has no waker or fetch callback yet; leave slot absent so it retries once wired.
    Unready,
    Queued,
    Failed,
}

enum Fetcher {
    Unset { waker: Option<Waker>, fetch: Option<Fetches> },
    Ready { waker: Waker, fetch: Fetches },
    Running { waker: Waker, fetch: Fetches, pool: ReadPool },
}

impl Default for Fetcher {
    fn default() -> Self {
        Fetcher::Unset { waker: None, fetch: None }
    }
}

enum FetcherEvent {
    Waker(Waker),
    Fetch(Fetches),
    /// An image asked for a fetch.
    Start(ReadPool),
}

fn step(state: Fetcher, event: FetcherEvent) -> Fetcher {
    use Fetcher::{Ready, Running, Unset};
    let ready = |waker: Option<Waker>, fetch: Option<Fetches>| match (waker, fetch) {
        (Some(waker), Some(fetch)) => Ready { waker, fetch },
        (waker, fetch) => Unset { waker, fetch },
    };
    match (state, event) {
        (Unset { fetch, .. }, FetcherEvent::Waker(waker)) => ready(Some(waker), fetch),
        (Ready { fetch, .. } | Running { fetch, .. }, FetcherEvent::Waker(waker)) => Ready { waker, fetch },
        (Unset { waker, .. }, FetcherEvent::Fetch(fetch)) => ready(waker, Some(fetch)),
        (Ready { waker, .. } | Running { waker, .. }, FetcherEvent::Fetch(fetch)) => Ready { waker, fetch },
        (Ready { waker, fetch }, FetcherEvent::Start(pool)) => Running { waker, fetch, pool },
        (state, FetcherEvent::Start(_)) => state,
    }
}

struct Landed {
    image: Image,
    bytes: Arc<[u8]>,
    size: Option<[u32; 2]>,
    thumb: Thumb,
}

type FetchedEntry = (Source, Result<Landed, String>);

/// The pictures markdown in replies shows, shared by every reply's view (`Rc`, so a view's
/// closures can hold it).
pub struct MdStore {
    id: u64,
    clock: ResidencyClock,
    #[cfg(target_arch = "wasm32")]
    visibility: Cell<VisibilityMode>,
    #[cfg(target_arch = "wasm32")]
    worker_visibility: Arc<Mutex<VisibilityMode>>,
    fetcher: RefCell<Fetcher>,
    cache: RefCell<Option<Arc<ImageCache>>>,
    slots: RefCell<HashMap<Source, Slot>>,
    /// What the readers fetched, already decoding (or a failure), waiting for the view.
    fetched: Arc<Mutex<Vec<FetchedEntry>>>,
    /// A fetch or decode finished since the host last polled: the view must run again.
    landed: Arc<AtomicBool>,
    /// Counts fetches and decodes that finished, for the rows that draw pictures to rebuild.
    version: Arc<AtomicU64>,
}

impl Default for MdStore {
    fn default() -> Self {
        Self {
            id: budget::next_store_id(),
            clock: ResidencyClock::default(),
            #[cfg(target_arch = "wasm32")]
            visibility: Cell::new(VisibilityMode::Visible),
            #[cfg(target_arch = "wasm32")]
            worker_visibility: Arc::new(Mutex::new(VisibilityMode::Visible)),
            fetcher: RefCell::default(),
            cache: RefCell::default(),
            slots: RefCell::default(),
            fetched: Arc::default(),
            landed: Arc::default(),
            version: Arc::default(),
        }
    }
}

fn notify_landed(version: &AtomicU64, landed: &AtomicBool, waker: Option<&Waker>) {
    version.fetch_add(1, Ordering::AcqRel);
    landed.store(true, Ordering::Release);
    if let Some(w) = waker {
        w();
    }
}

impl MdStore {
    pub fn set_waker(&self, waker: Waker) {
        self.send(FetcherEvent::Waker(waker));
        self.changed();
    }

    /// Where files and web pictures come from (the live server, the web); without them every
    /// image shows its alt text and every link its globe. Pictures that failed are asked for
    /// again, as the new server may have them.
    pub fn set_fetch(&self, files: FileFetch, web: WebFetch) {
        self.send(FetcherEvent::Fetch(Fetches { files, web }));
        self.slots.borrow_mut().retain(|_, slot| !matches!(slot, Slot::Failed(_)));
        self.changed();
    }

    /// Rows that showed alt text while pictures couldn't be fetched build again.
    fn changed(&self) {
        notify_landed(&self.version, &self.landed, None);
    }

    fn send(&self, event: FetcherEvent) {
        let mut fetcher = self.fetcher.borrow_mut();
        *fetcher = step(std::mem::take(&mut *fetcher), event);
    }

    /// Changes whenever a picture lands or decodes: a memoized row that draws pictures keys on it.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// Whether a picture landed since the last call; the host's `poll` returns it.
    pub fn poll(&self) -> bool {
        self.landed.swap(false, Ordering::AcqRel)
    }

    pub(super) fn id(&self) -> u64 { self.id }

    /// Memo key for [`Self::favicon`]: identifies this store, its revision, and display scale.
    pub(crate) fn favicon_key(&self) -> (u64, u64, u32) {
        (self.id, self.version(), display_scale().to_bits())
    }

    pub(super) fn last_active(&self) -> u64 { self.clock.last_active() }

    pub(super) fn set_residency(&self, residency: Residency) {
        self.clock.set_residency(residency);
    }

    pub(super) fn begin_frame(&self) {
        self.clock.begin_frame();
    }

    /// The picture for markdown image `src` in a reply of a session in `directory`, once it is
    /// fetching or decoding; `None` when there is none to show (an unknown type, a failed read).
    pub fn image(&self, directory: Option<&str>, src: &str) -> Option<Image> {
        self.get(image_source(directory, src)?, MD_MAX_PT)
    }

    fn load_from_slot(&self, source: &Source) -> Option<FullLoad> {
        let bytes = match self.slots.borrow().get(source)? {
            Slot::Fetching => return Some(FullLoad::Fetching),
            Slot::Failed(_) => return Some(FullLoad::Unavailable),
            Slot::Decoding { bytes, .. } | Slot::Held { bytes, .. } => bytes.clone(),
        };
        Some(self.cache().map_or(FullLoad::Unavailable, |c| FullLoad::Image(load_full(&c, bytes))))
    }

    #[cfg(target_arch = "wasm32")]
    fn is_hidden(&self) -> bool { self.visibility.get() == VisibilityMode::Hidden }

    /// Queries or starts a full-resolution lightbox load without inserting into the thumbnail LRU.
    /// Drains already-completed background reads first and kicks off a refetch if bytes were evicted.
    pub(crate) fn full_load(&self, directory: Option<&str>, src: &str) -> FullLoad {
        #[cfg(target_arch = "wasm32")]
        if self.is_hidden() { return FullLoad::Fetching; }
        let _ = self.land_no_trim();
        let Some(source) = image_source(directory, src) else { return FullLoad::Unavailable };
        if let Some(hit) = self.load_from_slot(&source) {
            return hit;
        }
        let _ = self.get(source.clone(), MD_MAX_PT);
        self.load_from_slot(&source).unwrap_or(FullLoad::Unavailable)
    }

    fn with_loaded_slot<R>(
        &self,
        directory: Option<&str>,
        src: &str,
        f: impl FnOnce(&Arc<[u8]>, Option<[u32; 2]>, &Arc<()>) -> R,
    ) -> Option<R> {
        match self.slots.borrow().get(&image_source(directory, src)?)? {
            Slot::Decoding { bytes, size, live, .. } | Slot::Held { bytes, size, live, .. } => {
                Some(f(bytes, *size, live))
            }
            Slot::Fetching | Slot::Failed(_) => None,
        }
    }

    /// Header natural dimensions of markdown image `src`, if known.
    pub(crate) fn natural_size(&self, directory: Option<&str>, src: &str) -> Option<[u32; 2]> {
        self.with_loaded_slot(directory, src, |_, size, _| size).flatten()
    }

    fn failure(&self, source: &Source) -> Option<String> {
        match self.slots.borrow().get(source)? {
            Slot::Failed(reason) => Some(reason.clone()),
            Slot::Decoding { image, .. } => image.error().map(|e| e.to_string()),
            _ => None,
        }
    }

    pub(crate) fn accepts_image(&self, d: Option<&str>, s: &str) -> bool { image_source(d, s).is_some() }
    pub(crate) fn read_image(&self, directory: Option<&str>, src: &str) -> Result<Option<Image>, String> {
        let Some(source) = image_source(directory, src) else { return Ok(None) };
        let image = self.get(source.clone(), MD_MAX_PT);
        match self.failure(&source) {
            Some(reason) => Err(reason),
            None => Ok(image),
        }
    }

    /// Returns a retention token cloned into a rendered/memoized image element so active rest
    /// never drops encoded Copy/Save/Reveal/drag bytes while that row stays mounted.
    pub(crate) fn retain_pin(&self, directory: Option<&str>, src: &str) -> Option<Arc<()>> {
        self.with_loaded_slot(directory, src, |_, _, live| live.clone())
    }

    /// Markdown image `src`'s encoded bytes, once they've landed.
    pub fn bytes(&self, directory: Option<&str>, src: &str) -> Option<Arc<[u8]>> {
        self.with_loaded_slot(directory, src, |bytes, _, _| bytes.clone())
    }

    /// The favicon to draw before a link to `url`, once it has decoded: Google's favicon
    /// service for a public host, as Desktop asks; `None` for GitHub (its mark), private and
    /// local hosts, and until it loads.
    pub fn favicon(&self, url: &str) -> Option<Pixels> {
        let host = favicon_host(url)?;
        let image = self.get(Source::Web(format!("https://www.google.com/s2/favicons?domain={}&sz=32", percent_encode(&host))), FAVICON_MAX_PT)?;
        (image.is_ready() && image.error().is_none() && image.size().is_some_and(|[w, _]| w > 0)).then(|| image.pixels().clone())
    }

    /// Site `host`'s own favicon, as the Sources experiment's site icons ask the site for it
    /// (`site-icon.tsx`: `https://<host>/favicon.ico`), and where it stands. A favicon that failed
    /// stays failed until the fetches change, so later tiles of its host show the letter at once.
    pub fn site_icon(&self, host: &str) -> SiteIcon {
        let source = Source::Web(format!("https://{host}/favicon.ico"));
        let image = self.get(source.clone(), FAVICON_MAX_PT);
        if matches!(self.slots.borrow().get(&source), Some(Slot::Failed(_))) {
            return SiteIcon::Failed;
        }
        match image {
            Some(image) if image.is_ready() => match (image.error(), image.size()) {
                // As Desktop checks `naturalWidth > 0`.
                (None, Some([w, h])) if w > 0 && h > 0 => SiteIcon::Loaded(image.pixels().clone()),
                _ => SiteIcon::Failed,
            },
            _ => SiteIcon::Loading,
        }
    }

    fn get(&self, source: Source, max_pt: f32) -> Option<Image> {
        #[cfg(target_arch = "wasm32")]
        if self.is_hidden() { return None; }
        self.land();
        let now = self.clock.next_tick();
        let cur_frame = self.clock.protect_frame().unwrap_or(0);
        let display = Retention::current();
        let held = match self.slots.borrow_mut().get_mut(&source) {
            Some(Slot::Decoding { image, thumb, last_used, last_frame, .. }) if thumb.supports(display) => {
                *last_used = now;
                *last_frame = cur_frame;
                return Some(image.clone());
            }
            Some(Slot::Fetching | Slot::Failed(_)) => return None,
            Some(Slot::Held { bytes, size, live, .. } | Slot::Decoding { bytes, size, live, .. }) => Some((bytes.clone(), *size, live.clone())),
            None => None,
        };
        if let Some((bytes, size, live)) = held {
            let scale = display_scale();
            let eff_pt = md_effective_pt(size, max_pt);
            let cache = self.cache()?;
            let (image, thumb) = decode_thumb(&cache, &bytes, source_mime(&source), size, eff_pt, scale, display);
            self.slots.borrow_mut().insert(source.clone(), Slot::Decoding { image: image.clone(), bytes, size, thumb, last_used: now, last_frame: cur_frame, live });
            self.trim_with_global(MD_PIXEL_BUDGET, MD_BYTES_BUDGET, Some(&source), GLOBAL_MD_PIXEL_BUDGET, GLOBAL_MD_BYTES_BUDGET, true, PeerScope::ParkedThenActive, false);
            return Some(image);
        }
        let scale = display_scale();
        match self.enqueue(source.clone(), max_pt, scale, display) {
            Enqueue::Unready => {}
            Enqueue::Queued => { self.slots.borrow_mut().insert(source, Slot::Fetching); }
            Enqueue::Failed => { self.slots.borrow_mut().insert(source, Slot::Failed("Image reader stopped".into())); }
        }
        None
    }

    /// Drops all decoded CPU pixels, keeping encoded bytes within `MD_REST_BYTES_BUDGET`.
    pub fn rest(&self) {
        let _ = self.land_no_trim();
        let mut demoted = false;
        for slot in self.slots.borrow_mut().values_mut() {
            demoted |= slot.demote().is_some();
        }
        let bumped = self.trim_with_global(0, MD_REST_BYTES_BUDGET, None, GLOBAL_MD_REST_PIXEL_BUDGET, GLOBAL_MD_REST_BYTES_BUDGET, false, PeerScope::ParkedOnly, true);
        if demoted && !bumped { self.version.fetch_add(1, Ordering::AcqRel); }
        shrink_map(&mut self.slots.borrow_mut(), 0);
    }

    #[cfg(target_arch = "wasm32")]
    fn step_vis(&self, ev: VisibilityEvent) -> VisibilityEffect {
        let mut vis = self.visibility.get();
        let eff = step_visibility(&mut vis, ev);
        self.visibility.set(vis);
        *self.worker_visibility.lock().unwrap_or_else(|e| e.into_inner()) = vis;
        eff
    }

    /// `wasm32` tab-hide reclaim: suspends fetches/decodes, demotes pixels to `0 B`, caps bytes.
    #[cfg(target_arch = "wasm32")]
    pub(super) fn rest_hidden(&self, bytes_budget: usize, pin: Option<(Option<&str>, &str)>) {
        let _ = self.step_vis(VisibilityEvent::Hide);
        self.landed.store(false, Ordering::Release);
        let pool = match &*self.fetcher.borrow() { Fetcher::Running { pool, .. } => Some(pool.clone()), _ => None };
        if let Some(pool) = pool { pool.lock().unwrap_or_else(|e| e.into_inner()).0.clear(); }
        let _ = self.land_no_trim();
        let mut demoted = false;
        { let mut slots = self.slots.borrow_mut(); slots.retain(|_, s| !matches!(s, Slot::Fetching)); for slot in slots.values_mut() { demoted |= slot.demote().is_some(); } }
        let pin_src = pin.and_then(|(d, s)| image_source(d, s));
        let bumped = self.trim_with_global(0, bytes_budget, pin_src.as_ref(), 0, budget::HIDDEN_MD_BYTES_BUDGET, false, PeerScope::ParkedOnly, true);
        if demoted && !bumped { self.version.fetch_add(1, Ordering::AcqRel); }
        shrink_map(&mut self.slots.borrow_mut(), 0);
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn resume_visible(&self) -> bool {
        if self.step_vis(VisibilityEvent::Show) != VisibilityEffect::Resumed { return false; }
        self.slots.borrow_mut().retain(|_, s| !matches!(s, Slot::Fetching));
        self.version.fetch_add(1, Ordering::AcqRel);
        true
    }

    /// Trims decoded pixels and offscreen encoded bytes down to rest ceilings while preserving
    /// recent-frame entries, mounted memoized rows (`live`), and any open lightbox image (`pin`).
    pub(super) fn trim_rest(&self, pin: Option<(Option<&str>, &str)>) {
        self.trim_with_global(MD_REST_PIXEL_BUDGET, MD_REST_BYTES_BUDGET, pin.and_then(|(d, s)| image_source(d, s)).as_ref(), GLOBAL_MD_REST_PIXEL_BUDGET, GLOBAL_MD_REST_BYTES_BUDGET, true, PeerScope::ParkedOnly, true);
    }

    pub(super) fn trim(&self, pixel_budget: usize, bytes_budget: usize, global_pixel_budget: usize, pin: Option<(Option<&str>, &str)>, pixel_scope: PeerScope) {
        self.trim_with_global(pixel_budget, bytes_budget, pin.and_then(|(d, s)| image_source(d, s)).as_ref(), global_pixel_budget, GLOBAL_MD_BYTES_BUDGET, true, pixel_scope, false);
    }

    /// Five-minute maintenance: on native, apply rest byte ceilings as well as
    /// pixel limits. Source keys are pinned by recent frames, mounted rows and the viewer.
    pub(super) fn trim_pixels(&self, pixel_budget: usize, global_px: usize, pin: Option<(Option<&str>, &str)>, protect_frame: bool, pixel_scope: PeerScope) {
        let native = !cfg!(target_arch = "wasm32");
        let (local, global) = if native { (MD_REST_BYTES_BUDGET, GLOBAL_MD_REST_BYTES_BUDGET) } else { (usize::MAX, usize::MAX) };
        self.trim_with_global(pixel_budget, local, pin.and_then(|(dir, src)| image_source(dir, src)).as_ref(), global_px, global, protect_frame, pixel_scope, native);
    }

    pub(super) fn export_bytes(&self) -> (usize, usize) {
        self.slots.try_borrow().map_or((0, 0), |slots| slot_totals(&slots, true))
    }

    pub(super) fn drain_and_measure(&self) -> (usize, usize) {
        let _ = self.land_no_trim();
        self.slots.try_borrow().map_or((0, 0), |slots| slot_totals(&slots, false))
    }

    /// Evicts up to `px_excess` pixels and (only when `Parked`) `byte_excess` encoded bytes.
    pub(super) fn evict_as_peer(&self, px_excess: usize, byte_excess: usize) -> (usize, usize) {
        let Ok(mut slots) = self.slots.try_borrow_mut() else { return (0, 0) };
        let parked = self.clock.is_parked();
        let (before_px, before_bytes) = slot_totals(&slots, false);
        // Never drop encoded bytes from an Active peer (memoized TurnText rows skip `get()`).
        let bytes_target = if parked { before_bytes.saturating_sub(byte_excess) } else { usize::MAX };
        let (after_px, after_bytes, trim) = trim_slots(&mut slots, before_px.saturating_sub(px_excess), bytes_target, None, self.clock.protect_frame(), if parked { 0 } else { 16 });
        if trim.should_bump(parked) { self.version.fetch_add(1, Ordering::AcqRel); }
        (before_px.saturating_sub(after_px), before_bytes.saturating_sub(after_bytes))
    }

    #[allow(clippy::too_many_arguments)]
    fn trim_with_global(&self, pixel_budget: usize, bytes_budget: usize, pin: Option<&Source>, global_px: usize, global_bytes: usize, protect_frame: bool, pixel_scope: PeerScope, is_rest: bool) -> bool {
        let _ = self.land_no_trim();
        let parked = self.clock.is_parked();
        let cur_frame = protect_frame.then(|| self.clock.protect_frame()).flatten();
        let floor = if parked { 0 } else { 16 };
        let (self_px, self_bytes, mut trim) = trim_slots(&mut self.slots.borrow_mut(), pixel_budget, bytes_budget, pin, cur_frame, floor);
        let (px_ex, byte_ex) = budget::markdown_excess(self.id, self_px, self_bytes, global_px, global_bytes, pixel_scope);
        if px_ex > 0 || byte_ex > 0 {
            if parked {
                // Parked caller yields its own warm entries first, then only other Parked peers.
                let (ap, ab, t2) = trim_slots(&mut self.slots.borrow_mut(), self_px.saturating_sub(px_ex), self_bytes.saturating_sub(byte_ex), pin, cur_frame, 0);
                trim = trim.merge(t2);
                let (rp, rb) = (px_ex.saturating_sub(self_px.saturating_sub(ap)), byte_ex.saturating_sub(self_bytes.saturating_sub(ab)));
                if rp > 0 || rb > 0 { let _ = budget::trim_peer_markdown(self.id, rp, rb, PeerScope::ParkedOnly); }
            } else {
                let (rp, rb) = budget::trim_peer_markdown(self.id, px_ex, byte_ex, pixel_scope);
                if rp > 0 || rb > 0 {
                    let (_, _, t2) = trim_slots(&mut self.slots.borrow_mut(), self_px.saturating_sub(rp), self_bytes.saturating_sub(rb), pin, cur_frame, floor);
                    trim = trim.merge(t2);
                }
            }
        }
        let bump = trim.should_bump(parked || is_rest);
        if bump { self.version.fetch_add(1, Ordering::AcqRel); }
        bump
    }

    /// Drains finished reader entries into `slots` without running LRU eviction.
    fn land_no_trim(&self) -> Option<Source> {
        #[cfg(target_arch = "wasm32")]
        if self.is_hidden() {
            let dropped = std::mem::take(&mut *self.fetched.lock().unwrap_or_else(|e| e.into_inner()));
            drop(dropped);
            return None;
        }
        let mut slots = self.slots.try_borrow_mut().ok()?;
        let fetched = std::mem::take(&mut *self.fetched.lock().unwrap_or_else(|e| e.into_inner()));
        if fetched.is_empty() { return None; }
        let now = self.clock.next_tick();
        let cur_frame = self.clock.protect_frame().unwrap_or(0);
        let mut last = None;
        for (source, read) in fetched {
            let slot = match read {
                Ok(l) => Slot::Decoding { image: l.image, bytes: l.bytes, size: l.size, thumb: l.thumb, last_used: now, last_frame: cur_frame, live: Arc::new(()) },
                Err(reason) => Slot::Failed(reason),
            };
            last = Some(source.clone());
            slots.insert(source, slot);
        }
        last
    }

    /// Takes what the readers fetched: each picture already decoding.
    fn land(&self) {
        let Some(last) = self.land_no_trim() else { return };
        self.trim_with_global(MD_PIXEL_BUDGET, MD_BYTES_BUDGET, Some(&last), GLOBAL_MD_PIXEL_BUDGET, GLOBAL_MD_BYTES_BUDGET, true, PeerScope::ParkedThenActive, false);
    }

    fn cache(&self) -> Option<Arc<ImageCache>> {
        if self.cache.borrow().is_none() {
            let waker = match &*self.fetcher.borrow() {
                Fetcher::Unset { waker, .. } => waker.clone()?,
                Fetcher::Ready { waker, .. } | Fetcher::Running { waker, .. } => waker.clone(),
            };
            let (landed, version) = (self.landed.clone(), self.version.clone());
            #[cfg(target_arch = "wasm32")]
            let worker_vis = self.worker_visibility.clone();
            *self.cache.borrow_mut() = Some(Arc::new(ImageCache::new(Arc::new(move || {
                #[cfg(target_arch = "wasm32")]
                if *worker_vis.lock().unwrap_or_else(|e| e.into_inner()) == VisibilityMode::Hidden { return; }
                notify_landed(&version, &landed, Some(&waker));
            }))));
        }
        self.cache.borrow().clone()
    }

    /// Queues `source` into a bounded worker pool (`MAX_READERS` concurrent fetches/decodes) so
    /// replies with dozens of markdown images never spike RAM with unbounded parallel reads.
    fn enqueue(&self, source: Source, max_pt: f32, scale: f32, display: Retention) -> Enqueue {
        let state = match &*self.fetcher.borrow() {
            Fetcher::Running { fetch, waker, pool } => Some((fetch.clone(), waker.clone(), Some(pool.clone()))),
            Fetcher::Ready { fetch, waker } => Some((fetch.clone(), waker.clone(), None)),
            Fetcher::Unset { .. } => None,
        };
        let Some((fetch, waker, existing)) = state else { return Enqueue::Unready };
        let pool = match existing {
            Some(pool) => pool,
            None => {
                let pool = Arc::new(Mutex::new((VecDeque::new(), 0usize)));
                self.send(FetcherEvent::Start(pool.clone()));
                pool
            }
        };
        struct ActiveGuard { pool: ReadPool, armed: bool }
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                if self.armed {
                    let mut g = self.pool.lock().unwrap_or_else(|e| e.into_inner());
                    g.1 = g.1.saturating_sub(1);
                }
            }
        }
        let Some(cache) = self.cache() else { return Enqueue::Unready };
        let key_for_rollback = source.clone();
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        p.0.push_back((source, max_pt, scale, display));
        if p.1 >= MAX_READERS {
            return Enqueue::Queued;
        }
        p.1 += 1;
        drop(p);
        let (fetched, landed, version) = (self.fetched.clone(), self.landed.clone(), self.version.clone());
        #[cfg(target_arch = "wasm32")]
        let worker_vis = self.worker_visibility.clone();
        let pool_w = pool.clone();
        if rune::task::spawn("markdown-media-read", move || {
            let mut active = ActiveGuard { pool: pool_w.clone(), armed: true };
            loop {
                let next = {
                    let mut guard = pool_w.lock().unwrap_or_else(|e| e.into_inner());
                    match guard.0.pop_front() {
                        Some(item) => item,
                        None => {
                            guard.1 = guard.1.saturating_sub(1);
                            active.armed = false;
                            return;
                        }
                    }
                };
                let (source, max_pt, scale, display) = next;
                #[cfg(target_arch = "wasm32")]
                if *worker_vis.lock().unwrap_or_else(|e| e.into_inner()) == VisibilityMode::Hidden { continue; }
                let bytes = match &source {
                    Source::File { directory, path } => (fetch.files)(directory, path),
                    Source::Web(url) => (fetch.web)(url),
                };
                #[cfg(target_arch = "wasm32")]
                if *worker_vis.lock().unwrap_or_else(|e| e.into_inner()) == VisibilityMode::Hidden { drop(bytes); continue; }
                let read = bytes.map(|bytes| {
                    let bytes: Arc<[u8]> = bytes.into();
                    let size = dimensions(&bytes);
                    let eff_pt = md_effective_pt(size, max_pt);
                    let (image, thumb) = decode_thumb(&cache, &bytes, source_mime(&source), size, eff_pt, scale, display);
                    Landed { image, bytes, size, thumb }
                });
                fetched.lock().unwrap_or_else(|e| e.into_inner()).push((source, read));
                notify_landed(&version, &landed, Some(&waker));
            }
        })
        .is_ok()
        {
            return Enqueue::Queued;
        }
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        p.1 = p.1.saturating_sub(1);
        if p.1 == 0 {
            if let Some(pos) = p.0.iter().rposition(|(s, ..)| *s == key_for_rollback) {
                p.0.remove(pos);
            }
            Enqueue::Failed
        } else {
            Enqueue::Queued
        }
    }
}

fn slot_totals(slots: &HashMap<Source, Slot>, export: bool) -> (usize, usize) {
    let (mut pixels, mut bytes_total) = (0usize, 0usize);
    for s in slots.values() {
        match s {
            Slot::Decoding { image, bytes, thumb, .. } => {
                pixels = pixels.saturating_add(thumb.weight(image, bytes.len()));
                // Only export excludes Rune's stream lease. LRU budgets still charge every source.
                if !export || !thumb.owns_stream(image) { bytes_total = bytes_total.saturating_add(bytes.len()); }
            }
            Slot::Held { bytes, .. } => bytes_total = bytes_total.saturating_add(bytes.len()),
            Slot::Fetching | Slot::Failed(_) => {}
        }
    }
    (pixels, bytes_total)
}

fn trim_slots(
    slots: &mut HashMap<Source, Slot>,
    pixel_budget: usize,
    bytes_budget: usize,
    pin: Option<&Source>,
    cur_frame: Option<u64>,
    shrink_floor: usize,
) -> (usize, usize, TrimOutcome) {
    let (mut pixels, mut bytes_total) = slot_totals(slots, false);
    let mut out = TrimOutcome::default();
    let mut reload = if cfg!(target_arch = "wasm32") { 0 } else {
        slots.values().map(Slot::reload_charge).fold(0usize, usize::saturating_add)
    };
    let reload_limit = if pixel_budget == 0 { 0 } else { budget::RELOAD_BYTES };
    while pixels > pixel_budget || reload > reload_limit {
        let victim = slots.iter().filter_map(|(k, s)| match s {
            Slot::Decoding { last_used, last_frame, image, .. }
                if pin != Some(k) && !is_recent_frame(*last_frame, cur_frame)
                    && (reload > reload_limit && s.reload_charge() > 0
                        || pixels > pixel_budget && (s.reload_charge() == 0 || !image.is_ready() || image.decoded_bytes() > 0)) => Some((k, *last_used)),
            _ => None,
        }).min_by_key(|(_, used)| *used).map(|(k, _)| k.clone());
        let Some(slot) = victim.and_then(|k| slots.get_mut(&k)) else { break };
        reload = reload.saturating_sub(slot.reload_charge());
        let Some((cancelled, freed)) = slot.demote() else { break };
        out.cancelled_decode |= cancelled;
        pixels = pixels.saturating_sub(freed);
    }
    let protect_live = cur_frame.is_some();
    evict_lru_while(
        slots,
        &mut bytes_total,
        bytes_budget,
        |k, s| match s {
            Slot::Held { last_used, live, .. }
                if pin != Some(k) && !(protect_live && Arc::strong_count(live) > 1) =>
            {
                Some((false, *last_used))
            }
            Slot::Decoding { last_used, last_frame, live, .. }
                if pin != Some(k)
                    && !is_recent_frame(*last_frame, cur_frame)
                    && !(protect_live && Arc::strong_count(live) > 1) =>
            {
                Some((true, *last_used))
            }
            _ => None,
        },
        |map, k| match map.remove(&k) {
            Some(Slot::Decoding { image, bytes, thumb, .. }) => {
                out.cancelled_decode |= !image.is_ready();
                pixels = pixels.saturating_sub(thumb.weight(&image, bytes.len()));
                out.dropped = true;
                bytes.len()
            }
            Some(Slot::Held { bytes, .. }) => {
                out.dropped = true;
                bytes.len()
            }
            _ => 0,
        },
    );
    out.cleared_failed |= cap_matching(slots, MD_MAX_FAILED_ENTRIES, |s| matches!(s, Slot::Failed(_)));
    shrink_map(slots, shrink_floor);
    (pixels, bytes_total, out)
}

/// What image `src` reads: a public web URL as is; a verified local path (or `file:` URL)
/// through the server, in its own directory when absolute, else in the session's. Refuses raw
/// UNC/device paths and non-public web URLs before enqueuing any zero-click fetch.
fn image_source(directory: Option<&str>, src: &str) -> Option<Source> {
    let raw = src.trim();
    if raw.is_empty() || browser_policy::is_raw_unc_href(raw) {
        return None;
    }
    // A machine's file (`lnx:/home/kit/a.png`) reads through the server's machine route.
    if let Some(path) = percent_decode_path(raw).and_then(|p| opencode_kit::machine_path::canonical(&p)) {
        return has_image_suffix(&path).then(|| Source::File { directory: String::new(), path });
    }
    let value = raw.replace(['\\'], "/").replace("%5C", "/").replace("%5c", "/");
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return browser_policy::is_public_http_url(raw).then(|| Source::Web(raw.to_owned()));
    }
    if value.is_empty() || value.starts_with("//") || value.chars().any(char::is_control) {
        return None;
    }
    let path = match lower.strip_prefix("file://") {
        Some(_) => {
            let rest = &value[7..];
            let (host, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                return None;
            }
            let path = format!("/{path}");
            // `file:///C:/x` names a drive.
            if path.len() > 3 && path.as_bytes()[2] == b':' { path[1..].to_owned() } else { path }
        }
        None => value,
    };
    let path = percent_decode_path(&path)?;
    if browser_policy::is_raw_unc_href(&path) || browser_policy::is_unc_or_device_path(&path) {
        return None;
    }
    let drive = path.len() > 2 && path.as_bytes()[1] == b':' && path.as_bytes()[0].is_ascii_alphabetic() && matches!(path.as_bytes()[2], b'/' | b'\\');
    if !drive && path.split_once(':').is_some_and(|(scheme, _)| !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))) {
        return None;
    }
    if !has_image_suffix(&path) {
        return None;
    }
    if drive || path.starts_with('/') {
        let (dir, name) = path.rsplit_once('/')?;
        let dir = if dir.is_empty() || dir.ends_with(':') { format!("{dir}/") } else { dir.to_owned() };
        return Some(Source::File { directory: dir, path: name.to_owned() });
    }
    Some(Source::File { directory: directory?.to_owned(), path })
}

/// What a reply's markdown needs to show pictures: the store and the session's directory.
#[derive(Clone)]
pub struct MdMedia {
    pub store: Rc<MdStore>,
    pub directory: Option<Rc<str>>,
    /// The image the viewer shows now (its matched id), so its place in the reply holds empty
    /// while it flies.
    pub viewing: Option<String>,
    pub flight: rune::Spring,
    /// The message the markdown is, whose items follow an image's in its right-click menu.
    pub message: Option<Rc<str>>,
    /// Where the markdown shows (its row's key), which scopes its images' shared-element ids.
    pub scope: Option<Rc<str>>,
}
