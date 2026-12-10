//! UI-thread cross-store media budget coordinator (`SharedMediaBudget`) and explicit
//! [`Residency`] state machine for [`MediaStore`](super::MediaStore).
//!
//! Multiple connected servers (and multiple desktop windows) each own a `MediaStore` on the UI
//! thread. Without coordination, `N` connected servers multiply the per-store active ceiling
//! (`76 MiB`) to `N × 76 MiB` (`304 MiB` on 4 servers) and mounted-rest ceiling (`16 MiB`) to
//! `N × 16 MiB` (`64 MiB` on 4 servers), while each parked server's frozen per-store `frame`
//! counter kept its last visible thumbnails permanently pinned.
//!
//! This module keeps `session-view` app-agnostic (standalone examples work with zero registration
//! boilerplate) by registering each `MediaStore`'s inner [`StoreSlot`] via a `Weak` handle in a
//! thread-local registry.
//!
//! Eviction priority rules:
//! - **Encoded bytes (`ref_bytes`, markdown `bytes`)** are NEVER evicted from `Active` peers
//!   (memoized `TurnText` rows in another active window skip `get()` on static frames, so
//!   `is_recent_frame` alone would drop visible Copy/Save/drag/lightbox bytes). The `24 MiB`
//!   encoded-byte cap across simultaneously `Active` windows is therefore a soft target when both
//!   windows hold live bytes.
//! - **Rest ceilings** (`GLOBAL_REST_PIXEL_BUDGET`, `GLOBAL_REST_REF_BYTES_BUDGET`,
//!   `GLOBAL_MD_REST_PIXEL_BUDGET`, `GLOBAL_MD_REST_BYTES_BUDGET`) apply only to the caller and
//!   `Parked` peers; a resting or 0-tab store never trims an `Active` peer.
//! - **`Parked` callers** yield from **themselves first** (down to `0`) before touching other
//!   `Parked` peers (e.g. an incoming server during `swap_to`), and never touch `Active` peers.
//! - **`Active` callers** trim locally first, then `Parked` peers oldest-first (`protect_frame =
//!   false`), then (for active pixels only) `Active` peers' non-recent-frame entries oldest-first
//!   (`protect_frame = true`), then their own local residual off-screen entries.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};

use opencode_kit::model::Attachment;

use super::cache::{self, RefSlot, shrink_store_tables};
use super::markdown::MdStore;
use super::{Dragged, Fetched, InlineEntry, Viewing};

/// Global decoded CPU pixel ceiling (inline + `media:` refs) across all live `MediaStore`s while
/// active. Keeps single-server `PIXEL_BUDGET` (`12 MiB`) unconstrained and avoids two active
/// windows thrashing each other while bounding 4+ servers.
pub(super) const GLOBAL_PIXEL_BUDGET: usize = 20 << 20;
/// Global decoded CPU pixel ceiling enforced across `self` and `Parked` peers on tab switch.
pub(super) const GLOBAL_TAB_SWITCH_PIXEL_BUDGET: usize = 8 << 20;
/// Global decoded CPU pixel ceiling enforced against the caller and `Parked` peers on idle rest
/// and active-server quiet maintenance.
pub(super) const GLOBAL_REST_PIXEL_BUDGET: usize = 4 << 20;
/// Global encoded `media:` ref byte ceiling while active (hard across `Parked` peers; soft
/// across simultaneously `Active` windows so another window's live bytes are never dropped).
pub(super) const GLOBAL_REF_BYTES_BUDGET: usize = 24 << 20;
/// Global encoded `media:` ref byte ceiling enforced against the caller and `Parked` peers on rest.
pub(super) const GLOBAL_REST_REF_BYTES_BUDGET: usize = 4 << 20;
/// Global decoded markdown CPU pixel ceiling across all live `MdStore`s while active.
pub(super) const GLOBAL_MD_PIXEL_BUDGET: usize = 16 << 20;
/// Global decoded markdown CPU pixel ceiling enforced against the caller and `Parked` peers on rest.
pub(super) const GLOBAL_MD_REST_PIXEL_BUDGET: usize = 4 << 20;
/// Global encoded markdown byte ceiling while active (hard across `Parked` peers; soft across
/// simultaneously `Active` windows so memoized `TurnText` rows keep live bytes).
pub(super) const GLOBAL_MD_BYTES_BUDGET: usize = 24 << 20;
/// Global encoded markdown byte ceiling enforced against the caller and `Parked` peers on rest.
pub(super) const GLOBAL_MD_REST_BYTES_BUDGET: usize = 4 << 20;

/// Decoded CPU pixel floor for a parked server store (`0`: drop re-decodable RGBA8 tiles while keeping encoded bytes).
pub(super) const PARKED_PIXEL_BUDGET: usize = 0;
/// Warm encoded `media:` ref byte floor kept by a parked server store for instant switch-back.
pub(super) const PARKED_REF_BYTES_BUDGET: usize = 4 << 20;
/// Decoded markdown pixel floor for a parked server store (`0`: drop re-decodable RGBA8 tiles while keeping encoded bytes).
pub(super) const MD_PARKED_PIXEL_BUDGET: usize = 0;
/// Warm encoded markdown byte floor kept by a parked server store.
pub(super) const MD_PARKED_BYTES_BUDGET: usize = 4 << 20;
/// Maximum decoded CPU pixel bytes kept in `MdStore` (recent-frame images are always pinned).
pub(super) const MD_PIXEL_BUDGET: usize = 16 << 20;
/// Tighter decoded pixel budget kept when resting (recent-frame images remain pinned).
pub(super) const MD_REST_PIXEL_BUDGET: usize = 4 << 20;
/// Maximum encoded bytes kept in `MdStore` across `Decoding` and `Held` slots while active.
/// Every `Source` is either `File` or public HTTP(S) `Web` (`image_source` rejects `data:` URIs),
/// so evicted offscreen bytes cleanly refetch on scroll-back or lightbox `full_load`.
pub(super) const MD_BYTES_BUDGET: usize = 24 << 20;
/// Tighter encoded bytes kept in `MdStore` at idle rest (`trim_rest`, keeping recent-frame and
/// open lightbox entries pinned) and on 0-tab/parked servers (`MdStore::rest`).
pub(super) const MD_REST_BYTES_BUDGET: usize = 4 << 20;
/// Cap on cached `Slot::Failed` records (e.g. dead favicons / missing paths).
pub(super) const MD_MAX_FAILED_ENTRIES: usize = 256;

/// Eviction effects reported by [`super::markdown`]'s `trim_slots`, used to decide whether
/// `MdStore::version` must bump so memoized Markdown links re-query favicons.
#[derive(Clone, Copy, Default)]
pub(super) struct TrimOutcome {
    pub(super) dropped: bool,
    pub(super) cancelled_decode: bool,
    pub(super) cleared_failed: bool,
}

impl TrimOutcome {
    pub(super) fn merge(self, other: Self) -> Self {
        Self {
            dropped: self.dropped || other.dropped,
            cancelled_decode: self.cancelled_decode || other.cancelled_decode,
            cleared_failed: self.cleared_failed || other.cleared_failed,
        }
    }

    pub(super) fn should_bump(self, bump_dropped: bool) -> bool {
        self.cancelled_decode || self.cleared_failed || (self.dropped && bump_dropped)
    }
}

/// Whether a store is currently checked out for a visible view (`Active`) or swapped behind
/// another server (`Parked`).
///
/// Separate windows own independent `MediaStore`s per server, so multi-window setups keep
/// `Active` residency (and `is_recent_frame` protection) per visible window while parked halves
/// release memory immediately.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Residency {
    #[default]
    Active,
    Parked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResidencyEvent {
    BeginFrame,
    Park,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResidencyEffect {
    None,
    /// Close any open lightbox, sync `MdStore`, and trim decoded pixels to `0` and encoded bytes to the parked warm floor without frame pins.
    ParkTrim,
}

fn step_residency(state: &mut Residency, event: ResidencyEvent) -> ResidencyEffect {
    match (*state, event) {
        (Residency::Parked, ResidencyEvent::BeginFrame) => {
            *state = Residency::Active;
            ResidencyEffect::None
        }
        (Residency::Active, ResidencyEvent::BeginFrame) => ResidencyEffect::None,
        (Residency::Active | Residency::Parked, ResidencyEvent::Park) => {
            *state = Residency::Parked;
            ResidencyEffect::ParkTrim
        }
    }
}

/// Shared residency, render-frame, and LRU activity clock owned by both `StoreSlot` and `MdStore`.
#[derive(Default)]
pub(super) struct ResidencyClock {
    residency: Cell<Residency>,
    last_active: Cell<u64>,
    frame: Cell<u64>,
}

impl ResidencyClock {
    pub(super) fn set_residency(&self, residency: Residency) { self.residency.set(residency); }
    pub(super) fn is_parked(&self) -> bool { self.residency.get() == Residency::Parked }
    pub(super) fn last_active(&self) -> u64 { self.last_active.get() }
    /// Render-frame epoch to protect from eviction, or `None` while `Parked` or before frame 1.
    pub(super) fn protect_frame(&self) -> Option<u64> { (!self.is_parked() && self.frame.get() > 0).then(|| self.frame.get()) }

    pub(super) fn next_tick(&self) -> u64 {
        let t = next_tick();
        if !self.is_parked() { self.last_active.set(t); }
        t
    }

    pub(super) fn begin_frame(&self) {
        let mut r = self.residency.get();
        let _ = step_residency(&mut r, ResidencyEvent::BeginFrame);
        self.residency.set(r);
        self.frame.set(self.frame.get().wrapping_add(1).max(1));
        self.last_active.set(next_tick());
    }

    pub(super) fn park(&self) -> bool {
        let mut r = self.residency.get();
        let trim = step_residency(&mut r, ResidencyEvent::Park) == ResidencyEffect::ParkTrim;
        if trim { self.residency.set(r); }
        trim
    }
}

/// Open lightbox pin extracted from `MediaStore::viewing` (mutually exclusive variants).
#[derive(Clone, Copy, Default)]
pub(super) enum ViewingPin<'a> {
    #[default]
    None,
    Inline((usize, usize)),
    Ref(&'a str),
    Markdown { directory: Option<&'a str>, src: &'a str },
}

impl<'a> ViewingPin<'a> {
    pub(super) fn from_viewing(viewing: Option<&'a Viewing>) -> Self {
        match viewing.map(|v| &v.dragged) {
            Some(Dragged::File(f)) => match f.media.as_deref() {
                Some(hash) => Self::Ref(hash),
                None if !f.bytes.is_empty() => Self::Inline((f.bytes.as_ptr() as usize, f.bytes.len())),
                None => Self::None,
            },
            Some(Dragged::Markdown { directory, src }) => Self::Markdown { directory: directory.as_deref(), src: src.as_str() },
            None => Self::None,
        }
    }

    fn pin(self) -> Pin<'a> {
        match self { Self::Inline(k) => Pin::Inline(k), Self::Ref(r) => Pin::Ref(r), Self::None | Self::Markdown { .. } => Pin::None }
    }
    fn md(self) -> Option<(Option<&'a str>, &'a str)> { match self { Self::Markdown { directory, src } => Some((directory, src)), _ => None } }

    fn with_attachments(self, attachments: &'a [Attachment]) -> Pin<'a> {
        if attachments.is_empty() { return self.pin(); }
        self.set(attachments, None)
    }

    fn with_attachments_and_refs(self, attachments: &'a [Attachment], ref_hashes: &'a HashSet<String>) -> Pin<'a> {
        if attachments.is_empty() && ref_hashes.is_empty() { return self.pin(); }
        self.set(attachments, (!ref_hashes.is_empty()).then_some(ref_hashes))
    }

    fn set(self, attachments: &'a [Attachment], ref_hashes: Option<&'a HashSet<String>>) -> Pin<'a> {
        match self {
            Self::Inline(k) => Pin::Set { inline: Some(k), ref_hash: None, attachments, ref_hashes, inline_keys: None },
            Self::Ref(r) => Pin::Set { inline: None, ref_hash: Some(r), attachments, ref_hashes, inline_keys: None },
            Self::None | Self::Markdown { .. } => Pin::Set { inline: None, ref_hash: None, attachments, ref_hashes, inline_keys: None },
        }
    }
}

/// Entries protected from pixel or encoded-byte eviction (insert, lightbox, composer, active tab).
#[derive(Clone, Copy)]
pub(crate) enum Pin<'a> {
    None,
    Inline((usize, usize)),
    Ref(&'a str),
    Set {
        inline: Option<(usize, usize)>,
        ref_hash: Option<&'a str>,
        attachments: &'a [Attachment],
        ref_hashes: Option<&'a HashSet<String>>,
        inline_keys: Option<&'a HashSet<(usize, usize)>>,
    },
}

impl Pin<'_> {
    pub(crate) fn matches_inline(self, key: (usize, usize)) -> bool {
        match self {
            Self::Inline(pk) => pk == key,
            Self::Set { inline, attachments, inline_keys, .. } => {
                inline == Some(key)
                    || inline_keys.is_some_and(|keys| keys.contains(&key))
                    || attachments.iter().any(|f| f.media.is_none() && (f.bytes.as_ptr() as usize, f.bytes.len()) == key)
            }
            Self::None | Self::Ref(_) => false,
        }
    }

    pub(crate) fn matches_ref(self, hash: &str) -> bool {
        match self {
            Self::Ref(pr) => pr == hash,
            Self::Set { ref_hash, attachments, ref_hashes, .. } => {
                ref_hash == Some(hash)
                    || ref_hashes.is_some_and(|hashes| hashes.contains(hash))
                    || attachments.iter().any(|f| f.media.as_deref() == Some(hash))
            }
            Self::None | Self::Inline(_) => false,
        }
    }
}

use super::{MediaGarbage, drop_media_garbage};

/// Which peer stores may be trimmed when enforcing a global ceiling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PeerScope {
    /// Only `Parked` peers (encoded bytes, idle rest sweeps, tab switches, and parked callers).
    ParkedOnly,
    /// `Parked` peers first, then `Active` peers' non-recent-frame decoded pixels.
    ParkedThenActive,
}

/// Shared UI-thread interior of a [`MediaStore`](super::MediaStore), held strongly by the owning
/// `MediaStore` and weakly by [`REGISTRY`] so moving or dropping a store requires no pointer fixups.
pub(super) struct StoreSlot {
    pub(super) id: u64,
    pub(super) clock: ResidencyClock,
    /// Whether this store's `Media` fetcher is wired so evicted `media:` refs can be refetched.
    /// Offline fixtures (`fixture_media`) stay `false` and are never evicted locally or as peers.
    pub(super) can_refetch: Cell<bool>,
    pub(super) images: RefCell<HashMap<(usize, usize), InlineEntry>>,
    pub(super) refs: RefCell<HashMap<String, RefSlot>>,
    pub(super) ref_sizes: RefCell<HashMap<String, [u32; 2]>>,
    pub(super) shas: RefCell<HashMap<rune::ImageId, String>>,
    pub(super) media_state: Arc<Mutex<HashMap<String, Fetched>>>,
    pub(super) markdown: Rc<MdStore>,
}

impl StoreSlot {
    pub(super) fn new(media_state: Arc<Mutex<HashMap<String, Fetched>>>, markdown: Rc<MdStore>) -> Rc<Self> {
        let slot = Rc::new(Self {
            id: next_store_id(),
            clock: ResidencyClock::default(),
            can_refetch: Cell::new(false),
            images: RefCell::new(HashMap::new()),
            refs: RefCell::new(HashMap::new()),
            ref_sizes: RefCell::new(HashMap::new()),
            shas: RefCell::new(HashMap::new()),
            media_state,
            markdown,
        });
        register(&slot);
        slot
    }

    fn is_parked(&self) -> bool { self.clock.is_parked() }
    fn sort_key(&self) -> (bool, u64) { (!self.is_parked(), self.clock.last_active().max(self.markdown.last_active())) }
    fn pixel_bytes(&self) -> usize {
        let (Ok(images), Ok(refs)) = (self.images.try_borrow(), self.refs.try_borrow()) else { return 0 };
        cache::pixel_bytes(&images, &refs)
    }
    fn ref_bytes(&self) -> usize { self.refs.try_borrow().map_or(0, |r| cache::ref_bytes(&r)) }

    fn sync_demoted(&self, demoted: Vec<(String, Arc<[u8]>)>) {
        if demoted.is_empty() { return; }
        let mut state = self.media_state.lock().unwrap_or_else(|e| e.into_inner());
        for (hash, bytes) in demoted { state.insert(hash, Fetched::Ready(bytes)); }
    }

    fn sync_dropped(&self, dropped: Vec<String>, shrink: bool, garbage: &mut MediaGarbage) {
        if dropped.is_empty() { return; }
        let mut state = self.media_state.lock().unwrap_or_else(|e| e.into_inner());
        for hash in dropped {
            if let Some(old) = state.remove(&hash) { garbage.fetched.push(old); }
        }
        if shrink { cache::shrink_map(&mut state, 16); }
    }

    fn run_local_pixels(&self, limit: usize, pin: Pin<'_>, cur_frame: Option<u64>, garbage: &mut MediaGarbage) -> usize {
        let (mut images, mut refs) = (self.images.borrow_mut(), self.refs.borrow_mut());
        let demoted = cache::evict_pixels(&mut images, &mut refs, limit, pin, cur_frame, garbage);
        let after = cache::pixel_bytes(&images, &refs);
        drop((images, refs));
        self.sync_demoted(demoted);
        after
    }

    fn run_local_ref_bytes(&self, limit: usize, pin: Pin<'_>, cur_frame: Option<u64>, garbage: &mut MediaGarbage) -> usize {
        let mut refs = self.refs.borrow_mut();
        let dropped = cache::evict_ref_bytes(&mut refs, limit, pin, cur_frame, garbage);
        let after = cache::ref_bytes(&refs);
        drop(refs);
        self.sync_dropped(dropped, false, garbage);
        after
    }

    fn evict_local_and_global(
        &self, local_budget: usize, garbage: &mut MediaGarbage,
        mut trim_self: impl FnMut(usize, &mut MediaGarbage) -> usize,
        excess_of: impl FnOnce(usize) -> usize,
        trim_peers_by: impl FnOnce(usize, bool, &mut MediaGarbage) -> usize,
    ) {
        let self_used = trim_self(local_budget, garbage);
        let excess = excess_of(self_used);
        if excess == 0 { return; }
        if self.is_parked() {
            // Parked caller yields its own warm bytes FIRST (never evicts an incoming server or Active peer).
            let after = trim_self(self_used.saturating_sub(excess), garbage);
            let rem = excess.saturating_sub(self_used.saturating_sub(after));
            if rem > 0 { let _ = trim_peers_by(rem, true, garbage); }
            return;
        }
        let rem = trim_peers_by(excess, false, garbage);
        if rem > 0 { let _ = trim_self(self_used.saturating_sub(rem), garbage); }
    }

    pub(super) fn evict_local_and_global_pixels(&self, local_budget: usize, global_budget: usize, pin: Pin<'_>, protect_frame: bool, peer_scope: PeerScope, garbage: &mut MediaGarbage) {
        let cur_frame = protect_frame.then(|| self.clock.protect_frame()).flatten();
        self.evict_local_and_global(
            local_budget, garbage,
            |limit, g| self.run_local_pixels(limit, pin, cur_frame, g),
            |used| total_pixels_excess(self.id, used, global_budget, peer_scope),
            |rem, parked, g| trim_peer_pixels(self.id, rem, if parked { PeerScope::ParkedOnly } else { peer_scope }, g),
        );
    }

    pub(super) fn evict_local_and_global_ref_bytes(&self, local_budget: usize, global_budget: usize, pin: Pin<'_>, protect_frame: bool, garbage: &mut MediaGarbage) {
        if !self.can_refetch.get() { return; }
        let cur_frame = protect_frame.then(|| self.clock.protect_frame()).flatten();
        // Encoded ref bytes never evict Active peers, so sum only `self` + refetchable `Parked` peers.
        self.evict_local_and_global(
            local_budget, garbage,
            |limit, g| self.run_local_ref_bytes(limit, pin, cur_frame, g),
            |used| total_ref_bytes_excess(self.id, used, global_budget),
            |rem, _, g| trim_peer_ref_bytes(self.id, rem, g),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn trim_with_budgets(
        &self, media: &cache::Media, pin: Pin<'_>, md_pin: Option<(Option<&str>, &str)>,
        px: (usize, usize), refs: (usize, usize), md: Option<(usize, usize, usize)>,
        protect_frame: bool, scope: PeerScope, floor: usize, mut garbage: MediaGarbage,
    ) {
        cache::prune_orphan_inline(&mut self.images.borrow_mut(), &self.refs.borrow(), &media.state, &mut garbage);
        self.evict_local_and_global_pixels(px.0, px.1, pin, protect_frame, scope, &mut garbage);
        self.evict_local_and_global_ref_bytes(refs.0, refs.1, pin, protect_frame, &mut garbage);
        media.prune_orphaned_ready(&self.refs.borrow(), pin, &mut garbage);
        match md {
            Some((mp, mb, gp)) => self.markdown.trim(mp, mb, gp, md_pin, scope),
            None => self.markdown.trim_rest(md_pin),
        }
        self.shrink_tables(floor);
        drop_media_garbage(garbage);
    }

    pub(super) fn trim_active(&self, media: &cache::Media, viewing: ViewingPin<'_>) {
        if self.is_parked() { self.trim_parked(media); return; }
        self.trim_with_budgets(
            media, viewing.pin(), viewing.md(),
            (cache::PIXEL_BUDGET, GLOBAL_PIXEL_BUDGET), (cache::REF_BYTES_BUDGET, GLOBAL_REF_BYTES_BUDGET),
            Some((MD_PIXEL_BUDGET, MD_BYTES_BUDGET, GLOBAL_MD_PIXEL_BUDGET)),
            true, PeerScope::ParkedThenActive, 16, MediaGarbage::default(),
        );
    }

    pub(super) fn trim_rest(&self, media: &cache::Media, viewing: ViewingPin<'_>) {
        // Rest ceilings apply only to `self` and `Parked` peers — never trim an `Active` peer.
        self.trim_with_budgets(
            media, viewing.pin(), viewing.md(),
            (cache::REST_PIXEL_BUDGET, GLOBAL_REST_PIXEL_BUDGET), (cache::REST_REF_BYTES_BUDGET, GLOBAL_REST_REF_BYTES_BUDGET),
            None, true, PeerScope::ParkedOnly, 0, MediaGarbage::default(),
        );
    }

    /// Whether `trim_on_tab_switch` can evict local pixels/`ref_bytes` or prune `Fetched::Ready`.
    pub(super) fn needs_tab_switch_pins(&self, media: &cache::Media) -> bool {
        if self.is_parked() { return false; }
        let px = self.pixel_bytes();
        if px > cache::TAB_SWITCH_PIXEL_BUDGET
            || (px > 0 && total_pixels_excess(self.id, px, GLOBAL_TAB_SWITCH_PIXEL_BUDGET, PeerScope::ParkedOnly) > 0)
        { return true; }
        if self.can_refetch.get() {
            let rb = self.ref_bytes();
            if rb > cache::REF_BYTES_BUDGET || total_ref_bytes_excess(self.id, rb, GLOBAL_REF_BYTES_BUDGET) > 0 { return true; }
        }
        media.has_ready()
    }

    /// Tab-switch cleanup: drains parked peer pixels to `0` and dehydrates departing-tab decoded
    /// pixels down to `TAB_SWITCH_PIXEL_BUDGET` / `GLOBAL_TAB_SWITCH_PIXEL_BUDGET` with
    /// `protect_frame = false` while `pin` keeps the incoming tab's warm tiles untouched.
    pub(super) fn trim_on_tab_switch(&self, media: &cache::Media, pin: Pin<'_>) {
        if self.is_parked() { self.trim_parked(media); return; }
        let mut garbage = MediaGarbage::default();
        let _ = trim_peer_pixels(self.id, usize::MAX, PeerScope::ParkedOnly, &mut garbage);
        self.trim_with_budgets(
            media, pin, None,
            (cache::TAB_SWITCH_PIXEL_BUDGET, GLOBAL_TAB_SWITCH_PIXEL_BUDGET), (cache::REF_BYTES_BUDGET, GLOBAL_REF_BYTES_BUDGET),
            Some((MD_PIXEL_BUDGET, MD_BYTES_BUDGET, GLOBAL_MD_PIXEL_BUDGET)),
            false, PeerScope::ParkedOnly, 16, garbage,
        );
    }

    /// Quiet 5-minute maintenance: dehydrates cold decoded pixels down to rest pixel budgets and
    /// evicts off-tab encoded `ref_bytes` down to `REST_REF_BYTES_BUDGET` while pinning every
    /// visible tab's `active_ref_hashes`, open lightbox, composer queue, and offline fixtures.
    pub(super) fn trim_maintenance(
        &self,
        media: &cache::Media,
        viewing: ViewingPin<'_>,
        pinned: &[Attachment],
        active_ref_hashes: &HashSet<String>,
    ) {
        let (px_budget, md_budget, ref_budget) = if self.is_parked() {
            (PARKED_PIXEL_BUDGET, MD_PARKED_PIXEL_BUDGET, PARKED_REF_BYTES_BUDGET)
        } else {
            (cache::REST_PIXEL_BUDGET, MD_REST_PIXEL_BUDGET, cache::REST_REF_BYTES_BUDGET)
        };
        let px_pin = viewing.with_attachments(pinned);
        let ref_pin = viewing.with_attachments_and_refs(pinned, active_ref_hashes);
        let mut garbage = MediaGarbage::default();
        cache::prune_orphan_inline(&mut self.images.borrow_mut(), &self.refs.borrow(), &media.state, &mut garbage);
        self.evict_local_and_global_pixels(px_budget, GLOBAL_REST_PIXEL_BUDGET, px_pin, true, PeerScope::ParkedOnly, &mut garbage);
        self.evict_local_and_global_ref_bytes(ref_budget, GLOBAL_REST_REF_BYTES_BUDGET, ref_pin, true, &mut garbage);
        media.prune_orphaned_ready(&self.refs.borrow(), ref_pin, &mut garbage);
        self.markdown.trim_pixels(md_budget, GLOBAL_MD_REST_PIXEL_BUDGET, viewing.md(), true, PeerScope::ParkedOnly);
        self.shrink_tables(16);
        drop_media_garbage(garbage);
    }

    pub(super) fn rest_pixels(&self, media: &cache::Media) {
        let mut garbage = MediaGarbage::default();
        garbage.inlines.extend(self.images.borrow_mut().drain().map(|(_, e)| e));
        self.shas.borrow_mut().clear();
        let mut refs = self.refs.borrow_mut();
        let mut state = media.state.lock().unwrap_or_else(|e| e.into_inner());
        for (hash, slot) in refs.iter_mut() {
            if let Some((_, image)) = slot.demote() {
                garbage.images.push(image);
                state.insert(hash.clone(), Fetched::Ready(slot.bytes().clone()));
            }
        }
        drop((state, refs));
        self.evict_local_and_global_ref_bytes(cache::REST_REF_BYTES_BUDGET, GLOBAL_REST_REF_BYTES_BUDGET, Pin::None, false, &mut garbage);
        media.prune_orphaned_ready(&self.refs.borrow(), Pin::None, &mut garbage);
        self.markdown.rest();
        self.shrink_tables(0);
        drop_media_garbage(garbage);
    }

    pub(super) fn trim_parked(&self, media: &cache::Media) {
        self.trim_with_budgets(
            media, Pin::None, None,
            (PARKED_PIXEL_BUDGET, GLOBAL_PIXEL_BUDGET), (PARKED_REF_BYTES_BUDGET, GLOBAL_REF_BYTES_BUDGET),
            Some((MD_PARKED_PIXEL_BUDGET, MD_PARKED_BYTES_BUDGET, GLOBAL_MD_PIXEL_BUDGET)),
            false, PeerScope::ParkedOnly, 0, MediaGarbage::default(),
        );
    }

    pub(super) fn shrink_tables(&self, floor: usize) {
        shrink_store_tables(&mut self.images.borrow_mut(), &mut self.refs.borrow_mut(), &mut self.ref_sizes.borrow_mut(), &mut self.shas.borrow_mut(), floor);
    }

    fn evict_peer_pixels(&self, target: usize, garbage: &mut MediaGarbage) -> usize {
        let (Ok(mut images), Ok(mut refs)) = (self.images.try_borrow_mut(), self.refs.try_borrow_mut()) else { return 0 };
        let before = cache::pixel_bytes(&images, &refs);
        if before <= target { return 0; }
        let demoted = cache::evict_pixels(&mut images, &mut refs, target, Pin::None, self.clock.protect_frame(), garbage);
        let after = cache::pixel_bytes(&images, &refs);
        self.sync_demoted(demoted);
        if self.is_parked()
            && after < before
            && let (Ok(mut ref_sizes), Ok(mut shas)) = (self.ref_sizes.try_borrow_mut(), self.shas.try_borrow_mut())
        {
            shrink_store_tables(&mut images, &mut refs, &mut ref_sizes, &mut shas, 0);
        }
        before.saturating_sub(after)
    }

    fn evict_peer_ref_bytes(&self, target: usize, garbage: &mut MediaGarbage) -> usize {
        if !self.is_parked() || !self.can_refetch.get() { return 0; }
        let Ok(mut refs) = self.refs.try_borrow_mut() else { return 0 };
        let before = cache::ref_bytes(&refs);
        if before <= target { return 0; }
        let dropped = cache::evict_ref_bytes(&mut refs, target, Pin::None, None, garbage);
        let after = cache::ref_bytes(&refs);
        self.sync_dropped(dropped, true, garbage);
        if after < before { cache::shrink_map(&mut refs, 0); }
        before.saturating_sub(after)
    }
}

thread_local! {
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    static GLOBAL_TICK: Cell<u64> = const { Cell::new(0) };
    static REGISTRY: RefCell<Vec<Weak<StoreSlot>>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn next_store_id() -> u64 {
    NEXT_ID.with(|cell| {
        let id = cell.get();
        cell.set(id.wrapping_add(1).max(1));
        id
    })
}

/// Shared UI-thread monotonic LRU clock so cross-server comparisons use one timeline.
pub(super) fn next_tick() -> u64 {
    GLOBAL_TICK.with(|cell| {
        let t = cell.get().wrapping_add(1).max(1);
        cell.set(t);
        t
    })
}

fn register(slot: &Rc<StoreSlot>) {
    REGISTRY.with(|reg| {
        let mut list = reg.borrow_mut();
        list.retain(|w| w.strong_count() > 0);
        list.push(Rc::downgrade(slot));
    });
}

/// Snapshot of live registered stores, returning `None` when `<= 1` store is live (zero alloc fast path).
fn live_peers() -> Option<Vec<Rc<StoreSlot>>> {
    REGISTRY.with(|reg| {
        let Ok(mut list) = reg.try_borrow_mut() else {
            return None;
        };
        if list.len() <= 1 {
            return None;
        }
        let mut live = Vec::with_capacity(list.len());
        list.retain(|w| match w.upgrade() {
            Some(rc) => {
                live.push(rc);
                true
            }
            None => false,
        });
        (live.len() > 1).then_some(live)
    })
}

fn peer_excess(
    caller_id: u64,
    caller_used: usize,
    global_budget: usize,
    eligible: impl Fn(&StoreSlot) -> bool,
    measure: impl Fn(&StoreSlot) -> usize,
) -> usize {
    let Some(stores) = live_peers() else { return 0 };
    let mut total = caller_used;
    for s in &stores {
        if s.id != caller_id && eligible(s) {
            total = total.saturating_add(measure(s));
        }
    }
    total.saturating_sub(global_budget)
}

fn trim_peers(
    caller_id: u64,
    mut excess: usize,
    eligible: impl Fn(&StoreSlot) -> bool,
    measure: impl Fn(&StoreSlot) -> usize,
    mut evict_to: impl FnMut(&StoreSlot, usize) -> usize,
) -> usize {
    let Some(mut stores) = live_peers() else { return excess };
    stores.retain(|s| s.id != caller_id && eligible(s));
    stores.sort_by_key(|s| s.sort_key());
    for peer in stores {
        if excess == 0 {
            break;
        }
        let cur = measure(&peer);
        if cur > 0 {
            excess = excess.saturating_sub(evict_to(&peer, cur.saturating_sub(excess)));
        }
    }
    excess
}

fn total_pixels_excess(caller_id: u64, caller_pixels: usize, global_budget: usize, scope: PeerScope) -> usize {
    peer_excess(caller_id, caller_pixels, global_budget, |s| scope == PeerScope::ParkedThenActive || s.is_parked(), StoreSlot::pixel_bytes)
}

fn trim_peer_pixels(caller_id: u64, excess: usize, scope: PeerScope, garbage: &mut MediaGarbage) -> usize {
    trim_peers(caller_id, excess, |s| scope == PeerScope::ParkedThenActive || s.is_parked(), StoreSlot::pixel_bytes, |p, target| p.evict_peer_pixels(target, garbage))
}

fn total_ref_bytes_excess(caller_id: u64, caller_bytes: usize, global_budget: usize) -> usize {
    peer_excess(caller_id, caller_bytes, global_budget, |s| s.is_parked() && s.can_refetch.get(), StoreSlot::ref_bytes)
}

fn trim_peer_ref_bytes(caller_id: u64, excess: usize, garbage: &mut MediaGarbage) -> usize {
    trim_peers(caller_id, excess, |s| s.is_parked() && s.can_refetch.get(), StoreSlot::ref_bytes, |p, target| p.evict_peer_ref_bytes(target, garbage))
}

/// Computes `(pixel_excess, bytes_excess)` across eligible `MdStore` peers: `total_bytes` sums
/// only `self` + `Parked` peers (never `Active` peers, whose encoded bytes are never evicted), and
/// `total_px` includes `Active` peers only when `pixel_scope == PeerScope::ParkedThenActive`.
pub(super) fn markdown_excess(
    caller_md_id: u64,
    caller_pixels: usize,
    caller_bytes: usize,
    global_pixel_budget: usize,
    global_bytes_budget: usize,
    pixel_scope: PeerScope,
) -> (usize, usize) {
    let Some(stores) = live_peers() else {
        return (0, 0);
    };
    let (mut total_px, mut total_bytes) = (caller_pixels, caller_bytes);
    for s in &stores {
        if s.markdown.id() == caller_md_id {
            continue;
        }
        let parked = s.is_parked();
        if !parked && pixel_scope == PeerScope::ParkedOnly {
            continue;
        }
        let (p, b) = s.markdown.drain_and_measure();
        total_px = total_px.saturating_add(p);
        if parked {
            total_bytes = total_bytes.saturating_add(b);
        }
    }
    (total_px.saturating_sub(global_pixel_budget), total_bytes.saturating_sub(global_bytes_budget))
}

/// Trims peer stores' markdown caches: encoded bytes ONLY from `Parked` peers, decoded pixels from
/// `Parked` peers and (only when `pixel_scope == PeerScope::ParkedThenActive`) `Active` peers'
/// non-recent-frame entries. Returns remaining `(pixel_excess, bytes_excess)`.
pub(super) fn trim_peer_markdown(
    caller_md_id: u64,
    mut px_excess: usize,
    mut byte_excess: usize,
    pixel_scope: PeerScope,
) -> (usize, usize) {
    let Some(mut stores) = live_peers() else {
        return (px_excess, byte_excess);
    };
    stores.retain(|s| s.markdown.id() != caller_md_id && (s.is_parked() || (pixel_scope == PeerScope::ParkedThenActive && px_excess > 0)));
    stores.sort_by_key(|s| s.sort_key());
    for peer in stores {
        if px_excess == 0 && byte_excess == 0 {
            break;
        }
        let peer_px = if peer.is_parked() || pixel_scope == PeerScope::ParkedThenActive { px_excess } else { 0 };
        let peer_bytes = if peer.is_parked() { byte_excess } else { 0 };
        if peer_px == 0 && peer_bytes == 0 {
            continue;
        }
        let (freed_px, freed_bytes) = peer.markdown.evict_as_peer(peer_px, peer_bytes);
        px_excess = px_excess.saturating_sub(freed_px);
        byte_excess = byte_excess.saturating_sub(freed_bytes);
    }
    (px_excess, byte_excess)
}

/// Read-only aggregate byte totals across every live UI-thread [`MediaStore`](super::MediaStore).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaBytes {
    pub pixels: usize,
    pub ref_bytes: usize,
    pub md_pixels: usize,
    pub md_bytes: usize,
}

/// Sums decoded pixel bytes and encoded ref/markdown bytes across all live [`MediaStore`](super::MediaStore)s
/// registered on this UI thread without mutating or evicting any cache.
///
/// Deduplicates shared decoded `rune::ImageId` handles (e.g. `take_inline_copy` sharing an inline
/// handle with `refs`) and shared `Arc<[u8]>` buffers via `seen_bytes` so bytes already accounted
/// for in caller-owned `Attachment::bytes` are never counted twice.
pub fn total_bytes(seen_bytes: &mut std::collections::HashSet<usize>) -> MediaBytes {
    let mut out = MediaBytes::default();
    let mut seen_images: std::collections::HashSet<rune::ImageId> = std::collections::HashSet::new();
    REGISTRY.with(|reg| {
        let Ok(list) = reg.try_borrow() else {
            return;
        };
        for weak in list.iter() {
            let Some(slot) = weak.upgrade() else {
                continue;
            };
            if let Ok(images) = slot.images.try_borrow() {
                for entry in images.values() {
                    if seen_images.insert(entry.prepared.image.id()) {
                        out.pixels = out.pixels.saturating_add(entry.weight());
                    }
                }
            }
            if let Ok(refs) = slot.refs.try_borrow() {
                for r in refs.values() {
                    if let RefSlot::Decoded { image, .. } = r
                        && seen_images.insert(image.id())
                    {
                        out.pixels = out.pixels.saturating_add(r.pixel_weight());
                    }
                    let bytes = r.bytes();
                    if !bytes.is_empty() && seen_bytes.insert(Arc::as_ptr(bytes).cast::<()>() as usize) {
                        out.ref_bytes = out.ref_bytes.saturating_add(bytes.len());
                    }
                }
            }
            let (md_px, md_b) = slot.markdown.measure_bytes();
            out.md_pixels = out.md_pixels.saturating_add(md_px);
            out.md_bytes = out.md_bytes.saturating_add(md_b);
        }
    });
    out
}
