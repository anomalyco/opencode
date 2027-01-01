//! Lazy WebAssembly code-splitting hook table, unloaded placeholders, and readiness bridge for
//! attachment media (`MediaStore`, `PreparedImage::weight`, `Media::version`, `gallery`,
//! `prepare_images`, `inline_images`, `stream_sources`, `total_bytes`, and `SharedMediaBudget`
//! eviction helpers).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. All `#[doc(hidden)]`
//! entrypoints live on [`DetailsSplitBridge`] with the `attachment_media_` prefix so concurrent
//! splits cannot collide and `session-view/src/lib.rs` stays untouched.

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::hash::BuildHasher;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use opencode_kit::model::{self, Attachment, Message, Part, Transcript};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Image, ImageCache, Tracked, Tx, col, el, row};

use super::budget::{
    GLOBAL_MD_PIXEL_BUDGET, GLOBAL_MD_REST_PIXEL_BUDGET, HIDDEN_MD_BYTES_BUDGET, MD_BYTES_BUDGET,
    MD_PARKED_BYTES_BUDGET, MD_PARKED_PIXEL_BUDGET, MD_PIXEL_BUDGET, MD_REST_PIXEL_BUDGET,
    MediaBytes, PeerScope, Pin, VisibilityMode, markdown_total_bytes, stream_sources_impl,
    total_bytes_impl,
};
use super::budgets::{inline_images_impl, prepare_images_impl};
use super::cache::Media;
use super::{
    Fetched, FullLoad, LATEST, MediaStore, PreparedImage, bento, decodable, failed_tile_icon,
    failed_tile_label, gallery_inner, shows, tile_ring, unavailable_chip,
};
use crate::TimelineHost;
use crate::diagram::DetailsSplitBridge;
use crate::palette::Pal;

type MdPin<'a> = Option<(Option<&'a str>, &'a str)>;
type FixtureMediaFn = fn(&MediaStore, &str, Option<Vec<u8>>);
type ThumbnailSizeFn = fn(&MediaStore, &Attachment) -> (f32, f32);
type NaturalSizeFn = fn(&MediaStore, &Attachment) -> Option<[u32; 2]>;
type ImageSizedFn = fn(&MediaStore, &Attachment, f32) -> Option<Image>;
type RetainPinFn = fn(&MediaStore, &Attachment) -> Option<Arc<()>>;
type AttachmentBytesFn = fn(&MediaStore, &Attachment) -> Option<Arc<[u8]>>;
type FetchedFn = fn(&MediaStore, &Attachment) -> Option<Fetched>;
type GalleryFn = fn(&dyn Any, &Pal, GalleryArgs<'_>) -> Option<El>;
type PrepareImagesFn = fn(&[Message], &ImageCache) -> Vec<PreparedImage>;
type InlineImagesFn = fn(&[Message]) -> (usize, usize);
type TrimTabSwitchFn = fn(&MediaStore, Pin<'_>, MdPin<'_>);
type TrimMaintenanceFn = fn(&MediaStore, Pin<'_>, Pin<'_>, MdPin<'_>);
type RestHiddenFn = fn(&MediaStore, Pin<'_>, Option<Pin<'_>>, MdPin<'_>, bool);
type OverheadBytesFn = fn(&MediaStore, &mut HashSet<usize>) -> usize;
type TrimUnpinnedFn = fn(&MediaStore, Option<Pin<'_>>, bool);

/// Upper bound on tracked inline attachment identities while unloaded to prevent unbounded growth
/// or retry loops if a large inline-image list renders while the chunk download is failing.
const MAX_SEEN_INLINE: usize = 64;

/// Load state for the lazy `attachment_media` Wasm split chunk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AttachmentMediaLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

pub(super) struct GalleryArgs<'a> {
    pub(super) key: &'a str,
    pub(super) files: &'a [Attachment],
    pub(super) end: bool,
    pub(super) inset: f32,
    pub(super) message: Option<&'a str>,
}

#[derive(Clone, Copy)]
struct AttachmentMediaHooks {
    host: TypeId,
    prepared_weight: fn(&PreparedImage) -> usize,
    clear_loading: fn(&Media),
    poll_upgrades: fn(&MediaStore) -> bool,
    fixture_media: FixtureMediaFn,
    transcript_ready: fn(&MediaStore, &Transcript) -> bool,
    adopt: fn(&MediaStore, &[PreparedImage]),
    thumbnail_size: ThumbnailSizeFn,
    natural_size: NaturalSizeFn,
    image_sized: ImageSizedFn,
    full_load: fn(&MediaStore, &Attachment) -> FullLoad,
    retain_pin: RetainPinFn,
    bytes: AttachmentBytesFn,
    retry: fn(&MediaStore, &Attachment),
    fetched: FetchedFn,
    gallery: GalleryFn,
    prepare_images: PrepareImagesFn,
    inline_images: InlineImagesFn,
    trim_parked: fn(&MediaStore),
    needs_tab_switch_pins: fn(&MediaStore) -> bool,
    trim_active: fn(&MediaStore),
    rest: fn(&MediaStore),
    trim_on_tab_switch: TrimTabSwitchFn,
    trim_maintenance: TrimMaintenanceFn,
    rest_pixels: fn(&MediaStore),
    rest_hidden: RestHiddenFn,
    resume_visible: fn(&MediaStore) -> bool,
    overhead_bytes: OverheadBytesFn,
    ref_bytes: fn(&MediaStore) -> usize,
    exceeds_active_ref_ceiling: fn(&MediaStore) -> bool,
    trim_active_ref_bytes: fn(&MediaStore, Pin<'_>),
    trim_unpinned_ref_bytes: TrimUnpinnedFn,
    stream_sources: fn() -> HashSet<usize>,
    total_bytes: fn(&mut HashSet<usize>) -> MediaBytes,
}

thread_local! {
    static HOOKS: Cell<Option<AttachmentMediaHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<AttachmentMediaLoadState> = const { Cell::new(AttachmentMediaLoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static VERSION_BUMP: Cell<u64> = const { Cell::new(0) };
    static SEEN_INLINE: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
}

fn poll_upgrades_hook(s: &MediaStore) -> bool { s.upgrades.poll(s) }
fn trim_parked_hook(s: &MediaStore) { s.slot.trim_parked(&s.media); }
fn needs_tab_switch_pins_hook(s: &MediaStore) -> bool { s.slot.needs_tab_switch_pins(&s.media) }
fn trim_active_hook(s: &MediaStore) { s.slot.trim_active(&s.media, s.viewing_pin()); }
fn trim_on_tab_switch_hook(s: &MediaStore, pin: Pin<'_>, md_pin: MdPin<'_>) { s.slot.trim_on_tab_switch(&s.media, pin, md_pin); }
fn trim_maintenance_hook(s: &MediaStore, px: Pin<'_>, refs: Pin<'_>, md_pin: MdPin<'_>) { s.slot.trim_maintenance_in(&s.media, (px, refs), md_pin); }
fn rest_pixels_hook(s: &MediaStore) { s.slot.rest_pixels(&s.media); }
fn resume_visible_hook(s: &MediaStore) -> bool { s.slot.resume_visible(&s.media) }
fn rest_hidden_hook(s: &MediaStore, hard: Pin<'_>, active: Option<Pin<'_>>, md_pin: MdPin<'_>, keep: bool) {
    s.slot.rest_hidden_in(&s.media, hard, active, md_pin, keep);
}
fn gallery_hook<S: TimelineHost>(host: &dyn Any, p: &Pal, a: GalleryArgs<'_>) -> Option<El> {
    host.downcast_ref::<S>().and_then(|s| gallery_inner(s, p, a.key, a.files, a.end, a.inset, a.message))
}

fn set_load_state(next: AttachmentMediaLoadState) {
    let prev = LOAD_STATE.replace(next);
    if prev == next { return; }
    MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
    READY_GEN.with(Tracked::touch);
    if DEFERRED_RENDERED.get()
        && (matches!(prev, AttachmentMediaLoadState::Failed { .. })
            || matches!(next, AttachmentMediaLoadState::Failed { .. }))
    {
        VERSION_BUMP.set(VERSION_BUMP.get().wrapping_add(1));
    }
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

#[inline]
fn record_deferred() {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
}

fn request_load() {
    if LOAD_STATE.get() == AttachmentMediaLoadState::Idle
        && !LOAD_REQ.replace(true)
        && let Some(wake) = HOST_WAKE.get()
    {
        wake();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), AttachmentMediaLoadState::Failed { stale: false }) { return; }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(AttachmentMediaLoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn request_reload() {
    if let Some(reload) = HOST_RELOAD.get() { reload(); }
}

fn defer_load() {
    record_deferred();
    request_load();
}

/// View-safe retry or stale-build notice trigger (avoids `Tracked::touch` inside `view()`).
/// `media_split::poll` drives `slot.retry` for transient failures or re-shows the stale-build
/// reload toast without silently reloading over an unsent draft.
fn queue_retry_or_stale_notice(stale: bool) {
    if !stale { LOAD_REQ.set(true); }
    if !RETRY_REQ.replace(true) && let Some(wake) = HOST_WAKE.get() { wake(); }
}

/// Records an inline attachment's `(ptr, len)` key (matching [`super::identity`]) up to
/// [`MAX_SEEN_INLINE`], returning `true` only when newly seen so freshly attached/re-attached
/// composer images retry after a failure without spin-looping on steady-state re-renders.
fn note_inline_seen(a: &Attachment) -> bool {
    if a.media.is_some() || a.bytes.is_empty() { return false; }
    let key = (a.bytes.as_ptr().addr(), a.bytes.len());
    SEEN_INLINE.with(|cell| {
        let mut seen = cell.borrow_mut();
        if seen.contains(&key) || seen.len() >= MAX_SEEN_INLINE { return false; }
        seen.push(key);
        true
    })
}

fn clear_seen_inline() {
    SEEN_INLINE.with(|cell| {
        let mut seen = cell.borrow_mut();
        seen.clear();
        seen.shrink_to_fit();
    });
}

fn visit_attachment_slices(messages: &[Message], mut visit: impl FnMut(&[Attachment]) -> bool) -> bool {
    let check_user = model::has_user_files();
    for m in messages.iter().rev() {
        match m {
            Message::User { id, .. } if check_user => {
                if visit(&model::user_files(id)) { return true; }
            }
            Message::Assistant(a) => {
                for p in a.parts.iter().rev() {
                    if let Part::Tool(t) = p && visit(&super::shown_tool_files(&t.name, &t.payload, t.files())) { return true; }
                }
            }
            _ => {}
        }
    }
    false
}

fn scan_decodable_attachments(messages: &[Message], inline_only: bool) -> bool {
    let mut found = false;
    let _done = visit_attachment_slices(messages, |files| {
        for f in files {
            let has_payload = if inline_only {
                f.media.is_none() && !f.bytes.is_empty()
            } else {
                f.media.is_some() || !f.bytes.is_empty()
            };
            if decodable(&f.mime) && has_payload {
                found = true;
                let _new = note_inline_seen(f);
            }
        }
        false
    });
    found
}

fn trim_parked_markdown(store: &MediaStore) {
    store.markdown.trim(MD_PARKED_PIXEL_BUDGET, MD_PARKED_BYTES_BUDGET, GLOBAL_MD_PIXEL_BUDGET, None, PeerScope::ParkedOnly);
}

impl DetailsSplitBridge {
    #[doc(hidden)] pub fn attachment_media_register_wake(wake: fn()) { HOST_WAKE.set(Some(wake)); }
    #[doc(hidden)] pub fn attachment_media_register_reload(reload: fn()) { HOST_RELOAD.set(Some(reload)); }
    #[doc(hidden)] pub fn attachment_media_set_state(next: AttachmentMediaLoadState) { set_load_state(next); }
    #[doc(hidden)] pub fn attachment_media_has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
    #[doc(hidden)] pub fn attachment_media_take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
    #[doc(hidden)] pub fn attachment_media_has_deferred() -> bool { DEFERRED_RENDERED.get() }
    #[doc(hidden)] pub fn attachment_media_bump_version() { VERSION_BUMP.set(VERSION_BUMP.get().wrapping_add(1)); }

    #[doc(hidden)]
    pub fn attachment_media_install<S: TimelineHost>() -> bool {
        HOOKS.set(Some(AttachmentMediaHooks {
            host: TypeId::of::<S>(),
            prepared_weight: PreparedImage::weight_impl,
            clear_loading: Media::clear_loading,
            poll_upgrades: poll_upgrades_hook,
            fixture_media: MediaStore::fixture_media_impl,
            transcript_ready: MediaStore::transcript_ready_impl,
            adopt: MediaStore::adopt_impl,
            thumbnail_size: MediaStore::thumbnail_size_impl,
            natural_size: MediaStore::natural_size_impl,
            image_sized: MediaStore::image_sized_impl,
            full_load: MediaStore::full_load_impl,
            retain_pin: MediaStore::retain_pin_impl,
            bytes: MediaStore::bytes_impl,
            retry: MediaStore::retry_impl,
            fetched: MediaStore::fetched_impl,
            gallery: gallery_hook::<S>,
            prepare_images: prepare_images_impl,
            inline_images: inline_images_impl,
            trim_parked: trim_parked_hook,
            needs_tab_switch_pins: needs_tab_switch_pins_hook,
            trim_active: trim_active_hook,
            rest: MediaStore::rest_impl,
            trim_on_tab_switch: trim_on_tab_switch_hook,
            trim_maintenance: trim_maintenance_hook,
            rest_pixels: rest_pixels_hook,
            rest_hidden: rest_hidden_hook,
            resume_visible: resume_visible_hook,
            overhead_bytes: MediaStore::overhead_bytes_impl,
            ref_bytes: MediaStore::ref_bytes_impl,
            exceeds_active_ref_ceiling: MediaStore::exceeds_active_ref_ceiling_impl,
            trim_active_ref_bytes: MediaStore::trim_active_ref_bytes_in,
            trim_unpinned_ref_bytes: MediaStore::trim_unpinned_ref_bytes_in,
            stream_sources: stream_sources_impl,
            total_bytes: total_bytes_impl,
        }));
        clear_seen_inline();
        DEFERRED_RENDERED.replace(false)
    }
}

#[inline]
pub(super) fn clear_loading(media: &Media) {
    if let Some(h) = HOOKS.get() { (h.clear_loading)(media); return; }
    // Allow inline composer attachments to retry on the next render after a server reconnect.
    if matches!(LOAD_STATE.get(), AttachmentMediaLoadState::Failed { stale: false }) {
        clear_seen_inline();
    }
}

#[inline]
pub(super) fn poll_upgrades(store: &MediaStore) -> bool {
    HOOKS.get().is_some_and(|h| (h.poll_upgrades)(store))
}

#[inline]
pub(super) fn trim_parked(store: &MediaStore) {
    if let Some(h) = HOOKS.get() { (h.trim_parked)(store); return; }
    trim_parked_markdown(store);
}

#[inline]
pub(super) fn prepare_images(messages: &[Message], cache: &ImageCache) -> Vec<PreparedImage> {
    if let Some(h) = HOOKS.get() { return (h.prepare_images)(messages, cache); }
    if !matches!(LOAD_STATE.get(), AttachmentMediaLoadState::Failed { .. })
        && scan_decodable_attachments(messages, true)
    {
        defer_load();
    }
    Vec::new()
}

#[inline]
pub(super) fn inline_images(messages: &[Message]) -> (usize, usize) {
    if let Some(h) = HOOKS.get() { return (h.inline_images)(messages); }
    let (mut count, mut bytes) = (0, 0);
    let _done = visit_attachment_slices(messages, |files| {
        for f in files.iter().filter(|f| decodable(&f.mime) && f.media.is_none()) {
            count += 1;
            bytes += f.bytes.len();
        }
        false
    });
    (count, bytes)
}

#[inline]
pub(super) fn stream_sources() -> HashSet<usize> {
    HOOKS.get().map_or_else(HashSet::new, |h| (h.stream_sources)())
}

#[inline]
pub(super) fn total_bytes(seen_bytes: &mut HashSet<usize>) -> MediaBytes {
    if let Some(h) = HOOKS.get() { return (h.total_bytes)(seen_bytes); }
    markdown_total_bytes()
}

pub(super) fn gallery<S: TimelineHost>(s: &S, p: &Pal, args: GalleryArgs<'_>) -> Option<El> {
    if let Some(h) = HOOKS.get() && h.host == TypeId::of::<S>() {
        return (h.gallery)(s, p, args);
    }
    if !shows(args.files) { return None; }
    let (mut shown, mut chips) = (Vec::new(), Vec::new());
    for (i, f) in args.files.iter().filter(|f| shows(std::slice::from_ref(f))).enumerate() {
        if f.unavailable().is_some() {
            chips.push(unavailable_chip(p, format!("img-{i}"), f));
        } else {
            shown.push((i, f));
        }
    }
    let mut out = col().w_full().pb(8.0).gap(8.0);
    if !shown.is_empty() {
        let failed = match LOAD_STATE.get() {
            AttachmentMediaLoadState::Failed { stale } => { record_deferred(); Some(stale) }
            AttachmentMediaLoadState::Idle
            | AttachmentMediaLoadState::Loading
            | AttachmentMediaLoadState::Ready => {
                if s.media_store().slot.is_hidden() {
                    record_deferred();
                } else {
                    for (_, f) in &shown { let _new = note_inline_seen(f); }
                    defer_load();
                }
                None
            }
        };
        let mut strip = row().key(args.key).gap(bento::GAP).flex_wrap();
        if args.end { strip = strip.w_full().justify_end(); }
        for (i, f) in shown {
            let suffix = if failed.is_some() { "-failed" } else { "-loading" };
            let tile = el()
                .key(format!("img-{i}{suffix}"))
                .label(f.name.clone())
                .size(160.0, 120.0)
                .radius(bento::RADIUS)
                .fill(p.layer2)
                .child(tile_ring("border", p.border));
            let tile = match failed {
                Some(stale) => tile
                    .center()
                    .role("button")
                    .label(failed_tile_label())
                    .on_press(move |_: &mut S, tx: &mut Tx| {
                        tx.instant();
                        if stale { request_reload(); } else { request_retry(); }
                    })
                    .child(failed_tile_icon(p)),
                None => tile,
            };
            strip = strip.child(tile);
        }
        out = out.child(strip);
    }
    if !chips.is_empty() {
        let r = with_prefixed_key(args.key, "-chips", |k| row().key(k)).w_full().gap(8.0).flex_wrap().children(chips);
        out = out.child(if args.end { r.justify_end() } else { r });
    }
    Some(out)
}

impl PreparedImage {
    /// Decoded RGBA8 mip-chain weight (`0` while the `attachment_media` split chunk is unloaded).
    #[inline]
    pub fn weight(&self) -> usize { HOOKS.get().map_or(0, |h| (h.prepared_weight)(self)) }
}

impl Media {
    /// Monotonic revision bumped whenever a `media:` ref fetch lands, retries, demotes/evicts, or
    /// the lazy `attachment_media` split chunk transitions load state.
    #[inline]
    pub fn version(&self) -> u64 { self.version.load(Ordering::Acquire).wrapping_add(VERSION_BUMP.get()) }
}

impl MediaStore {
    /// A story controls byte arrival with the replay clock, then uses the real decoder.
    pub fn fixture_media(&self, hash: &str, bytes: Option<Vec<u8>>) {
        if let Some(h) = HOOKS.get() { (h.fixture_media)(self, hash, bytes); return; }
        let ready = bytes.is_some();
        self.media.state.lock().unwrap_or_else(PoisonError::into_inner)
            .insert(hash.into(), bytes.map_or(Fetched::Loading, |b| Fetched::Ready(b.into())));
        if ready {
            self.media.bump_version();
            if !matches!(LOAD_STATE.get(), AttachmentMediaLoadState::Failed { .. }) { defer_load(); }
        }
    }

    /// Returns `true` immediately when the newest visible window holds zero decodable image attachments.
    #[inline]
    pub fn transcript_ready(&self, t: &Transcript) -> bool {
        if let Some(h) = HOOKS.get() { return (h.transcript_ready)(self, t); }
        if matches!(LOAD_STATE.get(), AttachmentMediaLoadState::Failed { .. }) {
            return true;
        }
        let window = &t.messages[t.messages.len().saturating_sub(LATEST)..];
        if !scan_decodable_attachments(window, false) {
            return true;
        }
        if self.slot.is_hidden() {
            record_deferred();
            return false;
        }
        defer_load();
        false
    }

    /// Adopts prefetched inline thumbnails into this store (no-op while unloaded or empty).
    #[inline]
    pub fn adopt(&self, prepared: &[PreparedImage]) {
        if prepared.is_empty() { return; }
        if let Some(h) = HOOKS.get() { (h.adopt)(self, prepared); }
    }

    /// The image's own shape at most 320×240 points (`160×120` placeholder while unloaded).
    #[inline]
    pub fn thumbnail_size(&self, f: &Attachment) -> (f32, f32) {
        HOOKS.get().map_or((160.0, 120.0), |h| (h.thumbnail_size)(self, f))
    }

    #[inline]
    pub(crate) fn natural_size(&self, f: &Attachment) -> Option<[u32; 2]> {
        HOOKS.get().and_then(|h| (h.natural_size)(self, f))
    }

    /// Decoded thumbnail handle for `a`, deferring chunk download until an image is requested.
    #[inline]
    pub fn image_sized(&self, a: &Attachment, max_pt: f32) -> Option<Image> {
        if let Some(h) = HOOKS.get() { return (h.image_sized)(self, a, max_pt); }
        if self.slot.is_hidden() || !decodable(&a.mime) || (a.media.is_none() && a.bytes.is_empty()) {
            return None;
        }
        let is_new_inline = note_inline_seen(a);
        if let AttachmentMediaLoadState::Failed { stale } = LOAD_STATE.get() {
            record_deferred();
            if is_new_inline { queue_retry_or_stale_notice(stale); }
            return None;
        }
        defer_load();
        None
    }

    #[inline]
    pub(crate) fn full_load(&self, a: &Attachment) -> FullLoad {
        if let Some(h) = HOOKS.get() { return (h.full_load)(self, a); }
        if self.slot.is_hidden() { return FullLoad::Fetching; }
        if !decodable(&a.mime)
            || (a.media.is_none() && a.bytes.is_empty())
            || matches!(LOAD_STATE.get(), AttachmentMediaLoadState::Failed { .. })
        {
            return FullLoad::Unavailable;
        }
        defer_load();
        FullLoad::Fetching
    }

    #[inline]
    pub(crate) fn retain_pin(&self, a: &Attachment) -> Option<Arc<()>> {
        HOOKS.get().and_then(|h| (h.retain_pin)(self, a))
    }

    /// An attachment's encoded bytes: inline ones as they are, a ref's once loaded.
    #[inline]
    pub fn bytes(&self, a: &Attachment) -> Option<Arc<[u8]>> {
        if let Some(h) = HOOKS.get() { return (h.bytes)(self, a); }
        (a.media.is_none() && !a.bytes.is_empty()).then(|| a.bytes.clone())
    }

    /// Forgets a ref's failed fetch, or retries/reloads the `attachment_media` split chunk when failed.
    #[inline]
    pub fn retry(&self, a: &Attachment) {
        if let Some(h) = HOOKS.get() { (h.retry)(self, a); return; }
        if !decodable(&a.mime) || (a.media.is_none() && a.bytes.is_empty()) { return; }
        match LOAD_STATE.get() {
            AttachmentMediaLoadState::Idle => request_load(),
            AttachmentMediaLoadState::Failed { stale: false } => request_retry(),
            AttachmentMediaLoadState::Failed { stale: true } => request_reload(),
            AttachmentMediaLoadState::Loading | AttachmentMediaLoadState::Ready => {}
        }
    }

    /// A ref's fetch state, reporting [`Fetched::Loading`] while the split chunk is downloading.
    #[inline]
    pub fn fetched(&self, a: &Attachment) -> Option<Fetched> {
        if let Some(h) = HOOKS.get() { return (h.fetched)(self, a); }
        let state = LOAD_STATE.get();
        let pending = state == AttachmentMediaLoadState::Loading
            || (state == AttachmentMediaLoadState::Idle && LOAD_REQ.get())
            || (state == AttachmentMediaLoadState::Failed { stale: false } && RETRY_REQ.get());
        if pending && decodable(&a.mime) && (a.media.is_some() || !a.bytes.is_empty()) {
            return Some(Fetched::Loading);
        }
        None
    }

    /// Whether tab-switch eviction needs pins for pixels, reload handles, or encoded refs.
    #[inline]
    pub fn needs_tab_switch_pins(&self) -> bool {
        HOOKS.get().is_some_and(|h| (h.needs_tab_switch_pins)(self))
    }

    /// Enforces active-session LRU budgets (or parked warm floor for parked background servers).
    #[inline]
    pub fn trim_active(&self) {
        if let Some(h) = HOOKS.get() { (h.trim_active)(self); return; }
        if self.slot.clock.is_parked() { trim_parked_markdown(self); return; }
        self.markdown.trim(MD_PIXEL_BUDGET, MD_BYTES_BUDGET, GLOBAL_MD_PIXEL_BUDGET, self.viewing_pin().md(), PeerScope::ParkedThenActive);
    }

    /// Trims decoded pixels + offscreen refetchable encoded bytes down to rest budgets.
    #[inline]
    pub fn rest(&self) {
        if let Some(h) = HOOKS.get() { (h.rest)(self); return; }
        if self.slot.clock.is_parked() { self.markdown.rest(); } else { self.markdown.trim_rest(self.viewing_pin().md()); }
    }

    /// Dehydrates departing-tab pixels and trims `MdStore` on tab switch.
    #[inline]
    pub fn trim_on_tab_switch<S1: BuildHasher, S2: BuildHasher>(
        &self, pinned: &[Attachment], ref_hashes: Option<&HashSet<String, S1>>, inline_keys: Option<&HashSet<(usize, usize), S2>>,
    ) {
        if let Some(h) = HOOKS.get() {
            let viewing = self.viewing_pin();
            (h.trim_on_tab_switch)(self, viewing.set(pinned, ref_hashes, inline_keys), viewing.md());
            return;
        }
        if self.slot.clock.is_parked() { trim_parked_markdown(self); } else { self.markdown.trim_tab_switch(self.viewing_pin().md()); }
    }

    /// Quiet 5-minute maintenance: trim cold pixels, off-tab refs, and Markdown caches.
    #[inline]
    pub fn trim_maintenance<S: BuildHasher>(&self, pinned: &[Attachment], active_ref_hashes: &HashSet<String, S>) {
        if let Some(h) = HOOKS.get() {
            let v = self.viewing_pin();
            (h.trim_maintenance)(self, v.with_attachments(pinned), v.with_attachments_and_refs(pinned, active_ref_hashes), v.md());
            return;
        }
        let md_budget = if self.slot.clock.is_parked() { MD_PARKED_PIXEL_BUDGET } else { MD_REST_PIXEL_BUDGET };
        self.markdown.trim_pixels(md_budget, GLOBAL_MD_REST_PIXEL_BUDGET, self.viewing_pin().md(), PeerScope::ParkedOnly);
    }

    /// Drops all decoded CPU pixels across inline, `media:` refs, and Markdown pictures.
    #[inline]
    pub fn rest_pixels(&self) {
        if let Some(h) = HOOKS.get() { (h.rest_pixels)(self); return; }
        self.markdown.rest();
    }

    /// `wasm32` tab-hide reclaim: preserves `Hidden` visibility and trims Markdown caches while unloaded.
    #[inline]
    pub fn rest_hidden<S: BuildHasher>(&self, pinned: &[Attachment], active_ref_hashes: &HashSet<String, S>, keep_active_bytes: bool) {
        if let Some(h) = HOOKS.get() {
            let v = self.viewing_pin();
            let active = self.slot.can_refetch.get().then(|| v.with_attachments_and_refs(pinned, active_ref_hashes));
            (h.rest_hidden)(self, v.with_attachments(pinned), active, v.md(), keep_active_bytes);
            return;
        }
        self.slot.visibility.set(VisibilityMode::Hidden);
        *self.media.visibility.lock().unwrap_or_else(PoisonError::into_inner) = VisibilityMode::Hidden;
        self.media.landed.store(false, Ordering::Release);
        let md_budget = if keep_active_bytes && !self.slot.clock.is_parked() { HIDDEN_MD_BYTES_BUDGET } else { 0 };
        self.markdown.rest_hidden(md_budget, self.viewing_pin().md());
    }

    /// Transitions `wasm32` media caches from `Hidden -> Visible` on `visibility(true)`.
    #[inline]
    pub fn resume_visible(&self) -> bool {
        if let Some(h) = HOOKS.get() { return (h.resume_visible)(self); }
        let slot_resumed = self.slot.visibility.replace(VisibilityMode::Visible) == VisibilityMode::Hidden;
        if slot_resumed {
            *self.media.visibility.lock().unwrap_or_else(PoisonError::into_inner) = VisibilityMode::Visible;
            self.media.bump_version();
        }
        slot_resumed | self.markdown.resume_visible()
    }

    /// Approximate map-table, key, clip-slot, and UI-state overhead owned by this `MediaStore`.
    #[inline]
    pub fn overhead_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        if let Some(h) = HOOKS.get() { return (h.overhead_bytes)(self, seen_bytes); }
        self.slot.markdown.table_overhead_bytes()
            .saturating_add(self.media_ui.estimated_bytes())
            .saturating_add(self.videos.slots_bytes())
            .saturating_add(self.audio.slots_bytes())
    }

    /// Total retained encoded `media:` ref bytes currently held in this store (`0` while unloaded).
    #[inline]
    pub fn ref_bytes(&self) -> usize { HOOKS.get().map_or(0, |h| (h.ref_bytes)(self)) }

    /// Whether refetchable `ref_bytes` exceed the active-sweep ceiling (`false` while unloaded).
    #[inline]
    pub fn exceeds_active_ref_ceiling(&self) -> bool { HOOKS.get().is_some_and(|h| (h.exceeds_active_ref_ceiling)(self)) }

    /// Refs-only active-sweep trim (no-op while unloaded).
    #[inline]
    pub fn trim_active_ref_bytes<S: BuildHasher>(&self, pinned: &[Attachment], active_ref_hashes: &HashSet<String, S>) {
        if !self.slot.can_refetch.get() { return; }
        if let Some(h) = HOOKS.get() {
            (h.trim_active_ref_bytes)(self, self.viewing_pin().with_attachments_and_refs(pinned, active_ref_hashes));
        }
    }

    /// Immediate post-close / post-evict trim (no-op while unloaded).
    #[inline]
    pub fn trim_unpinned_ref_bytes<S: BuildHasher>(&self, pinned: &[Attachment], active_ref_hashes: &HashSet<String, S>, protect_frame: bool) {
        if let Some(h) = HOOKS.get() {
            let ref_pin = self.slot.can_refetch.get().then(|| self.viewing_pin().with_attachments_and_refs(pinned, active_ref_hashes));
            (h.trim_unpinned_ref_bytes)(self, ref_pin, protect_frame);
        }
    }
}
