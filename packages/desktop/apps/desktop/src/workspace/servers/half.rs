//! Per-server window half ([`Half`]) and split reactive checkout container ([`Checkout`]).
//!
//! `Checkout` keeps the active/parked swap cursor (`slot`) separate from `state: Tracked<CheckoutState>`
//! so temporary `with_server` checkouts never bump `s.checkout`'s reactive version, while permanent
//! switches (`enter`, `switch`), listing refits, `bind`, `moved`, `boot`, and real `snaps` changes do.

#![forbid(unsafe_code)]

use std::any::Any;
#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::sync::mpsc::Receiver;

use opencode_kit::client::Incoming;
use opencode_kit::model::{Model, Project};
use opencode_kit::servers::ServerKey;
use opencode_pickers::PickerCatalog;
use opencode_runtime::TabStatus;
use opencode_runtime::machines::request_reads::RequestReads;
use rune::Tracked;
use rune::machine::Attempt;
use rustc_hash::FxHashMap;

use super::host::ServerRuntimeHost;
use super::snap::{self, Snap};

/// Which listing of its server a window's half connects to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Listing {
    /// Made before its server was listed: the app's own at launch, a tab's server not listed
    /// yet. The first listing with its address takes it over.
    #[default]
    Unlisted,
    /// The controller's attempt it connects to; another attempt is a new connection.
    Listed(Attempt),
}

/// What ties a window's half to its server's listing.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Meta {
    pub(super) listing: Listing,
    pub(super) base: String,
    pub(super) auth: Option<String>,
}

impl std::fmt::Debug for Meta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Meta")
            .field("listing", &self.listing)
            .field("base", &opencode_kit::servers::redact_url_userinfo(&self.base))
            .field("auth", &self.auth.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// Monotonic counter bumped whenever any `Half` swaps or touches its tracked cells, gating
    /// `Checkout::parked_browser_rpc_stamp` to O(1) on quiet frames.
    static HALF_RPC_VER: Cell<u64> = const { Cell::new(1) };
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn bump_half_rpc_ver() {
    HALF_RPC_VER.with(|v| v.set(v.get().wrapping_add(1).max(1)));
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn half_rpc_ver() -> u64 {
    HALF_RPC_VER.with(Cell::get)
}

/// 1-item peekable `Receiver<Incoming>` so parked server halves can test inbox readiness in O(1)
/// without swapping checkouts or dropping a reply before `incoming::poll` drains it.
pub struct InboxRx {
    rx: Receiver<Incoming>,
    peeked: RefCell<Option<Incoming>>,
}

impl InboxRx {
    #[inline]
    pub fn new(rx: Receiver<Incoming>) -> Self {
        Self { rx, peeked: RefCell::new(None) }
    }

    /// Non-destructive O(1) readiness probe (peeks at most 1 queued reply into `self.peeked`).
    pub fn has_pending(&self) -> bool {
        if self.peeked.borrow().is_some() {
            return true;
        }
        if let Ok(item) = self.rx.try_recv() {
            *self.peeked.borrow_mut() = Some(item);
            true
        } else {
            false
        }
    }

    /// Pops the next queued reply, returning any previously peeked item first.
    #[inline]
    pub fn try_recv(&self) -> Option<Incoming> {
        if let Some(item) = self.peeked.borrow_mut().take() {
            return Some(item);
        }
        self.rx.try_recv().ok()
    }
}

/// Object-safe host payload holding the desktop-typed reactive fields of a [`Half`].
pub(crate) trait HalfWindowData: Any {
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn park_media(&mut self);
    #[cfg(not(target_arch = "wasm32"))]
    fn has_session(&self, sid: &str) -> bool;
    fn has_session_untracked(&self, sid: &str) -> bool;
    fn visit_user_message_ids(&self, visit: &mut dyn FnMut(&str));
}

const _: Option<&dyn HalfWindowData> = None;

/// A window's own part of one server, checked out while working against it. Reactive fields keep
/// their own whole `Tracked` cells (inline here or inside [`HalfWindowData`]) so temporary
/// `with_server` swaps preserve `(id, version)` with zero `Tracked` bumps.
pub struct Half {
    pub(super) data: Box<dyn HalfWindowData>,
    pub(super) inbox: Tracked<Option<InboxRx>>,
    pub(super) request_reads: Tracked<RequestReads>,
    pub(super) used: Tracked<Vec<String>>,
    pub(super) closed: Tracked<Vec<String>>,
    /// The server's models, providers and agents (the pickers' catalog).
    pub(super) pickers: Tracked<PickerCatalog>,
    /// Its folders' git branches (the inbox's, the new-session page's).
    ///
    /// Kept directly on `Half` in PR 1.5 because untouched `remove.rs` reads and mutates
    /// `half.branches` directly; move into `DesktopHalfFields` once `remove.rs` calls a helper.
    pub(super) branches: Tracked<crate::inbox_model::Branches>,
}

impl Half {
    /// Trades places with the window's fields: no copies and zero `Tracked` version bumps across
    /// all whole-cell fields plus untracked `jobs`.
    pub(super) fn swap(&mut self, host: &mut dyn ServerRuntimeHost) {
        host.swap_half_fields(self);
        #[cfg(not(target_arch = "wasm32"))]
        bump_half_rpc_ver();
    }

    /// Parks this half's media store without touching its picker LRU or `HALF_RPC_VER`.
    #[inline]
    pub(super) fn park_media(&mut self) {
        self.data.park_media();
    }

    /// Parks the outgoing server's half on a permanent switch (`enter`, `switch`): parks its
    /// `MediaStore` (closing any open lightbox and trimming to the parked warm floor), clears any
    /// non-empty inactive picker LRU cache, and bumps `HALF_RPC_VER`.
    ///
    /// Leaves unchanged swapped-out `Half` and `ServerData` `Tracked` versions untouched so cold
    /// per-session memos (`session-content-*`, `timeline-fade-*`, `session-pills-*`, and virtual
    /// row memos) remain valid when returning to this server; each server owns distinct
    /// `Tracked::id`s and `s.checkout.touch()` invalidates active views.
    pub(super) fn park_outgoing(&mut self) {
        self.data.park_media();
        if Tracked::untracked(&self.pickers).has_inactive_lru() {
            self.pickers.clear_inactive_lru();
        }
        #[cfg(not(target_arch = "wasm32"))]
        bump_half_rpc_ver();
    }
}

/// How far the window's start is: its servers' first reads wait for its first frame
/// (`on_ready`) in a windowed run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Boot {
    #[default]
    Before,
    Ready,
}

/// Non-tracked active/parked checkout cursor mutated during temporary `with_server` checkouts
/// without bumping [`Checkout::state`].
pub(super) struct CheckoutSlot {
    pub(super) active: ServerKey,
    pub(super) meta: Meta,
    pub(super) parked: Vec<(ServerKey, Meta, Half)>,
}

/// Reactive checkout state observed by views, `runtime::active`, and memoization stamps.
#[derive(Default)]
pub struct CheckoutState {
    /// Each tab's mark and project on a server the window isn't checked out on, as of its last
    /// checkout; of a draft's tab, its project alone. Nested by server key then session id so
    /// lookups borrow both without allocating; empty inner maps are evicted on removal. Keyed by
    /// the app's own server keys and session ids, so Fx.
    pub(super) snaps: FxHashMap<ServerKey, FxHashMap<String, Snap>>,
    pub(super) snap_stamps: snap::Stamps,
    pub boot: Boot,
    pub(super) synced: u64,
}

/// A window's servers: the one checked out into its fields, and its halves of the others.
///
/// Split into `slot` (non-tracked swap cursor) and `state` (`Tracked<CheckoutState>`) so temporary
/// `with_server` checkouts keep `state`'s version untouched while permanent switches, `refit`,
/// `bind`, `moved`, `boot`, and real `snaps` changes bump it.
pub struct Checkout {
    pub(super) slot: CheckoutSlot,
    pub(super) state: Tracked<CheckoutState>,
    /// Cached `(peer_ver, half_ver, checkout_ver, stamp)` for O(1) quiet `parked_browser_rpc_stamp`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) parked_rpc_cache: Cell<(u64, u64, u64, u64)>,
}

impl Default for Checkout {
    fn default() -> Self {
        Checkout {
            slot: CheckoutSlot { active: ServerKey::sidecar(), meta: Meta::default(), parked: Vec::new() },
            state: Tracked::default(),
            #[cfg(not(target_arch = "wasm32"))]
            parked_rpc_cache: Cell::new((0, 0, 0, 0)),
        }
    }
}

impl Deref for Checkout {
    type Target = CheckoutState;
    #[inline]
    fn deref(&self) -> &CheckoutState {
        &self.state
    }
}

impl DerefMut for Checkout {
    #[inline]
    fn deref_mut(&mut self) -> &mut CheckoutState {
        &mut self.state
    }
}

impl Checkout {
    /// Underlying reactive cell for stamps keying on checkout `(id, version)`.
    #[inline]
    pub fn tracked(&self) -> &Tracked<CheckoutState> {
        &self.state
    }

    /// Reactive version of this checkout (unchanged across temporary `with_server` swaps).
    #[inline]
    pub fn version(&self) -> u64 {
        Tracked::version(&self.state)
    }

    #[inline]
    pub(super) fn touch(&self) {
        Tracked::touch(&self.state);
    }

    #[inline]
    pub(super) fn state_untracked(&self) -> &CheckoutState {
        Tracked::untracked(&self.state)
    }

    pub(crate) fn read_menu(&self, server: &ServerKey, id: &str) -> Option<bool> {
        self.state.snaps.get(server)?.get(id)?.read_menu
    }

    /// Tab `id`'s mark on `server`, as of when the window last worked against it.
    pub fn snap(&self, server: &ServerKey, id: &str) -> Option<TabStatus> {
        self.state.snaps.get(server)?.get(id)?.status
    }

    /// Whether tab `id`'s session family was actively busy on `server` as of its last snapshot
    /// (untracked, independent of foreground `Attention` badge hiding).
    pub fn snap_busy(&self, server: &ServerKey, id: &str) -> bool {
        self.state_untracked().snaps.get(server).and_then(|m| m.get(id)).is_some_and(|s| s.busy)
    }

    /// Whether tab `id`'s session (or its root) was archived on `server` as of its last snapshot
    /// (untracked). Returns `None` when no snapshot exists or the session or its root was absent
    /// from the server's list.
    pub fn snap_archived(&self, server: &ServerKey, id: &str) -> Option<bool> {
        self.state_untracked().snaps.get(server)?.get(id)?.archived
    }

    /// Unresolved root ancestor ID for tab `id` on `server` when its root was absent from the
    /// server's list at snapshot time (untracked), for `sidebar_inbox.archives` fallback.
    pub fn snap_missing_root(&self, server: &ServerKey, id: &str) -> Option<&str> {
        self.state_untracked().snaps.get(server)?.get(id)?.missing_root.as_deref()
    }

    /// Tab `id`'s project on `server` (its session's, else its folder's), as of when the window
    /// last worked against it.
    pub fn project(&self, server: &ServerKey, id: &str) -> Option<&Project> {
        self.state.snaps.get(server)?.get(id)?.project.as_deref()
    }

    /// Whether `server` had tab `id`'s session when the window last worked against it.
    pub fn known(&self, server: &ServerKey, id: &str) -> bool {
        self.state.snaps.get(server).and_then(|m| m.get(id)).is_some_and(|s| s.known)
    }

    /// Every server the window has a half of, the checked-out one first.
    pub fn keys(&self) -> Vec<ServerKey> {
        let _ = &*self.state;
        self.keys_untracked()
    }

    pub(crate) fn active_untracked(&self) -> &ServerKey {
        &self.slot.active
    }

    /// Resolves `server` to the matching checkout key (`active` or `parked`), matching equivalent
    /// `wasm32` peer aliases without swapping checkouts.
    pub(crate) fn resolve_server(&self, server: &ServerKey) -> Option<ServerKey> {
        if super::runtime::same_peer_key(&self.slot.active, server) {
            return Some(self.slot.active.clone());
        }
        self.slot.parked.iter().find(|(k, ..)| super::runtime::same_peer_key(k, server)).map(|(k, ..)| k.clone())
    }

    /// Models cached on parked `server`, registering tracked reads on `state` and that half's
    /// picker catalog without swapping checkouts.
    pub(crate) fn parked_models(&self, server: &ServerKey) -> Option<&[Model]> {
        let _ = &*self.state;
        let (_, _, half) = self.slot.parked.iter().find(|(k, ..)| super::runtime::same_peer_key(k, server))?;
        Some(&half.pickers.models)
    }

    pub(super) fn keys_untracked(&self) -> Vec<ServerKey> {
        std::iter::once(self.slot.active.clone()).chain(self.slot.parked.iter().map(|(k, ..)| k.clone())).collect()
    }

    pub(crate) fn keys_untracked_ref(&self) -> impl Iterator<Item = &ServerKey> {
        std::iter::once(&self.slot.active).chain(self.slot.parked.iter().map(|(k, ..)| k))
    }

    /// Approximate heap bytes owned by parked server halves' `RequestReads` tables.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn parked_request_reads_bytes(&self) -> usize {
        self.slot.parked.iter().fold(0usize, |acc, (_, _, half)| {
            acc.saturating_add(Tracked::untracked(&half.request_reads).estimated_bytes())
        })
    }
}
