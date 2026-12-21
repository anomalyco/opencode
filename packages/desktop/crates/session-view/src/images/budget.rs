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

mod store;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::hash::BuildHasher;
use std::rc::{Rc, Weak};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use opencode_kit::model::Attachment;
use rustc_hash::{FxHashMap, FxHashSet};

use super::cache::RefSlot;
use super::markdown::MdStore;
use super::{Dragged, Fetched, InlineEntry, MediaGarbage, Viewing};

/// Global decoded CPU pixel ceiling (inline + `media:` refs) across all live `MediaStore`s while
/// active. Keeps single-server `PIXEL_BUDGET` (`12 MiB` native / `6 MiB` wasm32) unconstrained
/// and avoids two active windows thrashing each other while bounding 4+ servers.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const GLOBAL_PIXEL_BUDGET: usize = 20 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const GLOBAL_PIXEL_BUDGET: usize = 6 << 20;
/// Global decoded CPU pixel ceiling enforced across `self` and `Parked` peers on tab switch.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const GLOBAL_TAB_SWITCH_PIXEL_BUDGET: usize = 2 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const GLOBAL_TAB_SWITCH_PIXEL_BUDGET: usize = 1 << 20;
/// Global decoded CPU pixel ceiling enforced against the caller and `Parked` peers on idle rest
/// and active-server quiet maintenance.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const GLOBAL_REST_PIXEL_BUDGET: usize = 1 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const GLOBAL_REST_PIXEL_BUDGET: usize = 512 << 10;
/// Global encoded `media:` ref byte ceiling while active (hard across `Parked` peers; soft
/// across simultaneously `Active` windows so another window's live bytes are never dropped).
#[cfg(not(target_arch = "wasm32"))]
pub(super) const GLOBAL_REF_BYTES_BUDGET: usize = 24 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const GLOBAL_REF_BYTES_BUDGET: usize = 6 << 20;
/// Global encoded `media:` ref byte ceiling enforced against the caller and `Parked` peers on rest.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const GLOBAL_REST_REF_BYTES_BUDGET: usize = 1536 << 10;
#[cfg(target_arch = "wasm32")]
pub(super) const GLOBAL_REST_REF_BYTES_BUDGET: usize = 1 << 20;
/// Global decoded markdown CPU pixel ceiling across all live `MdStore`s while active.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const GLOBAL_MD_PIXEL_BUDGET: usize = 16 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const GLOBAL_MD_PIXEL_BUDGET: usize = 4 << 20;
/// Global decoded markdown CPU pixel ceiling enforced across `self` and `Parked` peers on tab switch.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const GLOBAL_MD_TAB_SWITCH_PIXEL_BUDGET: usize = 2 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const GLOBAL_MD_TAB_SWITCH_PIXEL_BUDGET: usize = 1 << 20;
/// Global decoded markdown CPU pixel ceiling enforced against the caller and `Parked` peers on rest.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const GLOBAL_MD_REST_PIXEL_BUDGET: usize = 1 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const GLOBAL_MD_REST_PIXEL_BUDGET: usize = 512 << 10;
/// Global encoded markdown byte ceiling while active (hard across `Parked` peers; soft across
/// simultaneously `Active` windows so memoized `TurnText` rows keep live bytes).
#[cfg(not(target_arch = "wasm32"))]
pub(super) const GLOBAL_MD_BYTES_BUDGET: usize = 24 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const GLOBAL_MD_BYTES_BUDGET: usize = 6 << 20;
/// Global encoded markdown byte ceiling enforced against the caller and `Parked` peers on rest.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const GLOBAL_MD_REST_BYTES_BUDGET: usize = 1536 << 10;
#[cfg(target_arch = "wasm32")]
pub(super) const GLOBAL_MD_REST_BYTES_BUDGET: usize = 1 << 20;

/// Decoded CPU pixel floor for a parked server store (`0`: drop re-decodable RGBA8 tiles while keeping encoded bytes).
pub(super) const PARKED_PIXEL_BUDGET: usize = 0;
/// Warm encoded `media:` ref byte floor kept by a parked server store for instant switch-back.
pub(super) const PARKED_REF_BYTES_BUDGET: usize = 1 << 20;
/// Decoded markdown pixel floor for a parked server store (`0`: drop re-decodable RGBA8 tiles while keeping encoded bytes).
pub(super) const MD_PARKED_PIXEL_BUDGET: usize = 0;
/// Warm encoded markdown byte floor kept by a parked server store.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const MD_PARKED_BYTES_BUDGET: usize = 4 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const MD_PARKED_BYTES_BUDGET: usize = 1 << 20;
/// Maximum decoded CPU pixel bytes kept in `MdStore` (recent-frame images are always pinned).
#[cfg(not(target_arch = "wasm32"))]
pub(super) const MD_PIXEL_BUDGET: usize = 16 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const MD_PIXEL_BUDGET: usize = 4 << 20;
/// Tight decoded markdown pixel ceiling kept across tab switches (`trim_tab_switch`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) const MD_TAB_SWITCH_PIXEL_BUDGET: usize = 1 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const MD_TAB_SWITCH_PIXEL_BUDGET: usize = 512 << 10;
/// Tighter decoded pixel budget kept when resting (recent-frame images remain pinned).
#[cfg(not(target_arch = "wasm32"))]
pub(super) const MD_REST_PIXEL_BUDGET: usize = 1 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const MD_REST_PIXEL_BUDGET: usize = 512 << 10;
/// Maximum encoded bytes kept in `MdStore` across `Decoding` and `Held` slots while active.
/// Every `Source` is either `File` or public HTTP(S) `Web` (`image_source` rejects `data:` URIs),
/// so evicted offscreen bytes cleanly refetch on scroll-back or lightbox `full_load`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const MD_BYTES_BUDGET: usize = 24 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const MD_BYTES_BUDGET: usize = 6 << 20;
/// Tighter encoded bytes kept in `MdStore` at idle rest (`trim_rest`, keeping recent-frame and
/// open lightbox entries pinned), on tab switch, and on 0-tab/parked servers (`MdStore::rest`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) const MD_REST_BYTES_BUDGET: usize = 1536 << 10;
#[cfg(target_arch = "wasm32")]
pub(super) const MD_REST_BYTES_BUDGET: usize = 1 << 20;
/// Tight compressed `media:` ref byte ceiling kept for the active session on `wasm32` hidden
/// rest (all decoded pixels drop to `0 B` via `RefSlot::Decoded -> RefSlot::Held`, non-active
/// sessions' refetchable refs drop immediately, and active-session refs stay within `1 MiB`).
#[cfg(target_arch = "wasm32")]
pub(super) const HIDDEN_REF_BYTES_BUDGET: usize = 1 << 20;
/// Tight compressed markdown image byte ceiling kept for the active server on `wasm32` hidden
/// rest (`0 B` decoded pixels; `0 B` encoded bytes on parked or no-surface servers).
#[cfg(target_arch = "wasm32")]
pub(super) const HIDDEN_MD_BYTES_BUDGET: usize = 1 << 20;

/// Explicit visibility state machine for `wasm32` media stores.
///
/// While `Hidden`, view queries short-circuit without decoding pixels or spawning HTTP refetches
/// (preventing Rune's post-`on_visibility(false)` `commit_dom_frame` from repopulating caches),
/// and late async fetches drop cleanly without decoding or bypassing the hidden byte cap.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum VisibilityMode {
    #[default]
    Visible,
    Hidden,
}

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VisibilityEvent {
    Hide,
    Show,
}

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VisibilityEffect {
    None,
    /// Transitioned `Hidden -> Visible`: caller must bump revisions and invalidate views.
    Resumed,
}

#[cfg(target_arch = "wasm32")]
pub(super) fn step_visibility(state: &mut VisibilityMode, event: VisibilityEvent) -> VisibilityEffect {
    match (*state, event) {
        (_, VisibilityEvent::Hide) => {
            *state = VisibilityMode::Hidden;
            VisibilityEffect::None
        }
        (VisibilityMode::Hidden, VisibilityEvent::Show) => {
            *state = VisibilityMode::Visible;
            VisibilityEffect::Resumed
        }
        (VisibilityMode::Visible, VisibilityEvent::Show) => VisibilityEffect::None,
    }
}

/// Independent LRU allowance for GPU reload sources in each thumbnail cache. Charge
/// at least one handle's share even for tiny files, so both bytes and count are bounded
/// after upload (and while a decode is pending). Never report this as heap or pixel use.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const RELOAD_BYTES: usize = 24 << 20;
#[cfg(target_arch = "wasm32")]
pub(super) const RELOAD_BYTES: usize = 6 << 20;
pub(super) const RELOAD_MIN_CHARGE: usize = RELOAD_BYTES / 256;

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
        Self { dropped: self.dropped || other.dropped, cancelled_decode: self.cancelled_decode || other.cancelled_decode, cleared_failed: self.cleared_failed || other.cleared_failed }
    }
    pub(super) fn should_bump(self, bump_dropped: bool) -> bool { self.cancelled_decode || self.cleared_failed || (self.dropped && bump_dropped) }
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
    match event {
        ResidencyEvent::BeginFrame => { *state = Residency::Active; ResidencyEffect::None }
        ResidencyEvent::Park => { *state = Residency::Parked; ResidencyEffect::ParkTrim }
    }
}

/// Shared residency, render-frame, and LRU activity clock owned by both `StoreSlot` and `MdStore`.
#[derive(Default)]
pub(super) struct ResidencyClock {
    residency: Cell<Residency>,
    last_active: Cell<u64>,
    frame: Cell<u64>,
    frame_armed: Cell<bool>,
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
        self.frame_armed.set(true);
        self.last_active.set(next_tick());
    }

    /// Advances the render-frame epoch once per armed active frame on first media touch so
    /// non-timeline view passes do not age out in-flight decodes. Returns `0` while `Parked`.
    pub(super) fn touch_frame(&self) -> u64 {
        if self.is_parked() { return 0; }
        if self.frame_armed.replace(false) {
            self.frame.set(self.frame.get().wrapping_add(1).max(1));
        }
        self.frame.get()
    }

    pub(super) fn park(&self) -> bool {
        let mut r = self.residency.get();
        let trim = step_residency(&mut r, ResidencyEvent::Park) == ResidencyEffect::ParkTrim;
        if trim {
            self.residency.set(r);
            self.frame_armed.set(false);
        }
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
                None if !f.bytes.is_empty() => Self::Inline((f.bytes.as_ptr().addr(), f.bytes.len())),
                None => Self::None,
            },
            Some(Dragged::Markdown { directory, src }) => Self::Markdown { directory: directory.as_deref(), src: src.as_str() },
            None => Self::None,
        }
    }

    fn pin(self) -> Pin<'a> {
        match self { Self::Inline(k) => Pin::Inline(k), Self::Ref(r) => Pin::Ref(r), Self::None | Self::Markdown { .. } => Pin::None }
    }
    pub(in crate::images) fn md(self) -> Option<(Option<&'a str>, &'a str)> { match self { Self::Markdown { directory, src } => Some((directory, src)), _ => None } }

    pub(super) fn with_attachments(self, attachments: &'a [Attachment]) -> Pin<'a> {
        self.set(attachments, None::<&FxHashSet<String>>, None::<&FxHashSet<(usize, usize)>>)
    }

    pub(super) fn with_attachments_and_refs<S: BuildHasher>(
        self,
        attachments: &'a [Attachment],
        ref_hashes: &'a HashSet<String, S>,
    ) -> Pin<'a> {
        self.set(
            attachments,
            (!ref_hashes.is_empty()).then_some(ref_hashes),
            None::<&FxHashSet<(usize, usize)>>,
        )
    }

    pub(super) fn set<S1: BuildHasher, S2: BuildHasher>(
        self,
        attachments: &'a [Attachment],
        ref_hashes: Option<&'a HashSet<String, S1>>,
        inline_keys: Option<&'a HashSet<(usize, usize), S2>>,
    ) -> Pin<'a> {
        if attachments.is_empty() && ref_hashes.is_none() && inline_keys.is_none() { return self.pin(); }
        let (inline, ref_hash) = match self {
            Self::Inline(k) => (Some(k), None),
            Self::Ref(r) => (None, Some(r)),
            Self::None | Self::Markdown { .. } => (None, None),
        };
        Pin::Set {
            inline,
            ref_hash,
            attachments,
            ref_hashes: ref_hashes.map(|s| s as &'a dyn RefHashSet),
            inline_keys: inline_keys.map(|s| s as &'a dyn InlineKeySet),
        }
    }
}

pub(crate) trait RefHashSet {
    fn contains_ref(&self, hash: &str) -> bool;
}

impl<S: BuildHasher> RefHashSet for HashSet<String, S> {
    fn contains_ref(&self, hash: &str) -> bool { self.contains(hash) }
}

pub(crate) trait InlineKeySet {
    fn contains_inline(&self, key: (usize, usize)) -> bool;
}

impl<S: BuildHasher> InlineKeySet for HashSet<(usize, usize), S> {
    fn contains_inline(&self, key: (usize, usize)) -> bool { self.contains(&key) }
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
        ref_hashes: Option<&'a dyn RefHashSet>,
        inline_keys: Option<&'a dyn InlineKeySet>,
    },
}

impl Pin<'_> {
    pub(crate) fn matches_inline(self, key: (usize, usize)) -> bool {
        match self {
            Self::Inline(pk) => pk == key,
            Self::Set { inline, attachments, inline_keys, .. } => {
                inline == Some(key)
                    || inline_keys.is_some_and(|keys| keys.contains_inline(key))
                    || attachments.iter().any(|f| f.media.is_none() && (f.bytes.as_ptr().addr(), f.bytes.len()) == key)
            }
            Self::None | Self::Ref(_) => false,
        }
    }

    pub(crate) fn matches_ref(self, hash: &str) -> bool {
        match self {
            Self::Ref(pr) => pr == hash,
            Self::Set { ref_hash, attachments, ref_hashes, .. } => {
                ref_hash == Some(hash)
                    || ref_hashes.is_some_and(|hashes| hashes.contains_ref(hash))
                    || attachments.iter().any(|f| f.media.as_deref() == Some(hash))
            }
            Self::None | Self::Inline(_) => false,
        }
    }
}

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
    #[cfg(target_arch = "wasm32")]
    pub(super) visibility: Cell<VisibilityMode>,
    /// Whether this store's `Media` fetcher is wired so evicted `media:` refs can be refetched.
    /// Offline fixtures (`fixture_media`) stay `false` and are never evicted locally or as peers.
    pub(super) can_refetch: Cell<bool>,
    pub(super) images: RefCell<FxHashMap<(usize, usize), InlineEntry>>,
    pub(super) refs: RefCell<FxHashMap<String, RefSlot>>,
    pub(super) ref_sizes: RefCell<FxHashMap<String, [u32; 2]>>,
    pub(super) shas: RefCell<FxHashMap<rune::ImageId, String>>,
    pub(super) media_state: Arc<Mutex<FxHashMap<String, Fetched>>>,
    pub(super) media_version: Arc<AtomicU64>,
    pub(super) markdown: Rc<MdStore>,
}

thread_local! {
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    static GLOBAL_TICK: Cell<u64> = const { Cell::new(0) };
    static REGISTRY: RefCell<Vec<Weak<StoreSlot>>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn next_store_id() -> u64 { NEXT_ID.with(|c| { let id = c.get(); c.set(id.wrapping_add(1).max(1)); id }) }
/// Shared UI-thread monotonic LRU clock so cross-server comparisons use one timeline.
pub(super) fn next_tick() -> u64 { GLOBAL_TICK.with(|c| { let t = c.get().wrapping_add(1).max(1); c.set(t); t }) }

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
        let Ok(mut list) = reg.try_borrow_mut() else { return None };
        if list.len() <= 1 { return None; }
        let mut live = Vec::with_capacity(list.len());
        list.retain(|w| w.upgrade().is_some_and(|rc| { live.push(rc); true }));
        (live.len() > 1).then_some(live)
    })
}

#[derive(Clone, Copy)]
enum Metric {
    Pixels(PeerScope),
    RefBytes,
}

impl Metric {
    fn parked_only(self) -> Self {
        match self { Self::Pixels(_) => Self::Pixels(PeerScope::ParkedOnly), Self::RefBytes => Self::RefBytes }
    }
    fn eligible(self, s: &StoreSlot) -> bool {
        match self {
            Self::Pixels(scope) => scope == PeerScope::ParkedThenActive || s.is_parked(),
            Self::RefBytes => s.is_parked() && s.can_refetch.get(),
        }
    }
    fn measure(self, s: &StoreSlot) -> usize {
        match self { Self::Pixels(_) => s.pixel_bytes(), Self::RefBytes => s.ref_bytes() }
    }
    fn evict_peer(self, peer: &StoreSlot, target: usize, garbage: &mut MediaGarbage) -> usize {
        match self { Self::Pixels(_) => peer.evict_peer_pixels(target, garbage), Self::RefBytes => peer.evict_peer_ref_bytes(target, garbage) }
    }
}

fn metric_excess(metric: Metric, caller_id: u64, caller_used: usize, global_budget: usize) -> usize {
    let Some(stores) = live_peers() else { return 0 };
    let total = stores.iter().filter(|s| s.id != caller_id && metric.eligible(s)).fold(caller_used, |a, s| a.saturating_add(metric.measure(s)));
    total.saturating_sub(global_budget)
}

fn trim_metric_peers(metric: Metric, caller_id: u64, mut excess: usize, garbage: &mut MediaGarbage) -> usize {
    let Some(mut stores) = live_peers() else { return excess };
    stores.retain(|s| s.id != caller_id && metric.eligible(s));
    stores.sort_unstable_by_key(|s| (s.sort_key(), s.id));
    for peer in stores {
        if excess == 0 { break; }
        let cur = metric.measure(&peer);
        if cur > 0 { excess = excess.saturating_sub(metric.evict_peer(&peer, cur.saturating_sub(excess), garbage)); }
    }
    excess
}

/// Computes `(pixel_excess, bytes_excess)` across eligible `MdStore` peers: `total_bytes` sums
/// only `self` + `Parked` peers (never `Active` peers, whose encoded bytes are never evicted), and
/// `total_px` includes `Active` peers only when `pixel_scope == PeerScope::ParkedThenActive`.
pub(super) fn markdown_excess(
    caller_md_id: u64, caller_pixels: usize, caller_bytes: usize,
    global_pixel_budget: usize, global_bytes_budget: usize, pixel_scope: PeerScope,
) -> (usize, usize) {
    let Some(stores) = live_peers() else { return (0, 0) };
    let (mut total_px, mut total_bytes) = (caller_pixels, caller_bytes);
    for s in &stores {
        let parked = s.is_parked();
        if s.markdown.id() == caller_md_id || (!parked && pixel_scope == PeerScope::ParkedOnly) { continue; }
        let (p, b) = s.markdown.drain_and_measure();
        total_px = total_px.saturating_add(p);
        if parked { total_bytes = total_bytes.saturating_add(b); }
    }
    (total_px.saturating_sub(global_pixel_budget), total_bytes.saturating_sub(global_bytes_budget))
}

/// Trims peer stores' markdown caches: encoded bytes ONLY from `Parked` peers, decoded pixels from
/// `Parked` peers and (only when `pixel_scope == PeerScope::ParkedThenActive`) `Active` peers'
/// non-recent-frame entries. Returns remaining `(pixel_excess, bytes_excess)`.
pub(super) fn trim_peer_markdown(caller_md_id: u64, mut px_excess: usize, mut byte_excess: usize, pixel_scope: PeerScope) -> (usize, usize) {
    let Some(mut stores) = live_peers() else { return (px_excess, byte_excess) };
    stores.retain(|s| s.markdown.id() != caller_md_id && (s.is_parked() || (pixel_scope == PeerScope::ParkedThenActive && px_excess > 0)));
    stores.sort_unstable_by_key(|s| (s.sort_key(), s.id));
    for peer in stores {
        if px_excess == 0 && byte_excess == 0 { break; }
        let peer_px = if peer.is_parked() || pixel_scope == PeerScope::ParkedThenActive { px_excess } else { 0 };
        let peer_bytes = if peer.is_parked() { byte_excess } else { 0 };
        if peer_px == 0 && peer_bytes == 0 { continue; }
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

/// Seed export-time pointer deduplication before walking transcripts: Rune's
/// StreamMotion lease already covers the exact allocation backing each stream.
/// Other allocations with identical content are still charged to their owners.
pub fn stream_sources() -> HashSet<usize> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        stream_sources_impl()
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        super::split_bridge::stream_sources()
    }
}

pub(super) fn stream_sources_impl() -> HashSet<usize> {
    let mut seen = HashSet::new();
    REGISTRY.with(|reg| {
        let Ok(list) = reg.try_borrow() else { return };
        for slot in list.iter().filter_map(Weak::upgrade) {
            if let Ok(images) = slot.images.try_borrow() {
                for e in images.values() {
                    let p = &e.prepared;
                    if p.thumb.owns_stream(&p.image) { seen.insert(p.bytes.as_ptr().addr()); }
                }
            }
            if let Ok(refs) = slot.refs.try_borrow() {
                for r in refs.values() {
                    if let RefSlot::Decoded { image, thumb, bytes, .. } = r && thumb.owns_stream(image) {
                        seen.insert(bytes.as_ptr().addr());
                    }
                }
            }
        }
    });
    seen
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn markdown_total_bytes() -> MediaBytes {
    let mut out = MediaBytes::default();
    REGISTRY.with(|reg| {
        let Ok(list) = reg.try_borrow() else { return };
        for slot in list.iter().filter_map(Weak::upgrade) {
            let (md_px, md_b) = slot.markdown.export_bytes();
            out.md_pixels = out.md_pixels.saturating_add(md_px);
            out.md_bytes = out.md_bytes.saturating_add(md_b);
        }
    });
    out
}

/// Sums decoded pixel bytes and encoded ref/markdown bytes across all live [`MediaStore`](super::MediaStore)s
/// registered on this UI thread without mutating or evicting any cache.
///
/// Deduplicates shared decoded `rune::ImageId` handles (e.g. `take_inline_copy` sharing an inline
/// handle with `refs`) and shared `Arc<[u8]>` buffers via `seen_bytes` so bytes already accounted
/// for in caller-owned `Attachment::bytes` are never counted twice.
pub fn total_bytes(seen_bytes: &mut std::collections::HashSet<usize>) -> MediaBytes {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        total_bytes_impl(seen_bytes)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        super::split_bridge::total_bytes(seen_bytes)
    }
}

pub(super) fn total_bytes_impl(seen_bytes: &mut std::collections::HashSet<usize>) -> MediaBytes {
    let mut out = MediaBytes::default();
    let mut seen_images: FxHashSet<rune::ImageId> = FxHashSet::default();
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
                    if let RefSlot::Decoded { image, thumb, .. } = r {
                        if seen_images.insert(image.id()) {
                            out.pixels = out.pixels.saturating_add(r.pixel_weight());
                        }
                        if thumb.owns_stream(image) { continue; }
                    }
                    let bytes = r.bytes();
                    if !bytes.is_empty() && seen_bytes.insert(Arc::as_ptr(bytes).cast::<()>().addr()) {
                        out.ref_bytes = out.ref_bytes.saturating_add(bytes.len());
                    }
                }
            }
            let (md_px, md_b) = slot.markdown.export_bytes();
            out.md_pixels = out.md_pixels.saturating_add(md_px);
            out.md_bytes = out.md_bytes.saturating_add(md_b);
        }
    });
    out
}
