//! Per-server window half ([`Half`]) and split reactive checkout container ([`Checkout`]).
//!
//! `Checkout` keeps the active/parked swap cursor (`slot`) separate from `state: Tracked<CheckoutState>`
//! so temporary `with_server` checkouts never bump `s.checkout`'s reactive version, while permanent
//! switches (`enter`, `switch`), listing refits, `bind`, `moved`, `boot`, and real `snaps` changes do.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::sync::mpsc::Receiver;

use opencode_kit::client::Incoming;
use opencode_kit::model::{Model, Project};
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rune::machine::Attempt;
use rustc_hash::FxHashMap;

use super::snap::{self, Snap};
use crate::windows::peer;
use crate::{App, Source, TabStatus};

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

#[inline]
fn swap_tracked<T>(a: &mut Tracked<T>, b: &mut Tracked<T>) {
    std::mem::swap(a, b);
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

/// A window's own part of one server, checked out while working against it. All ten reactive
/// fields keep their own whole `Tracked` cells (like `ServerData`) so temporary `with_server`
/// swaps preserve `(id, version)` with zero `Tracked` bumps, while `jobs` holds the untracked
/// server-scoped job channel and catalog-fetch machine.
#[derive(Default)]
pub struct Half {
    pub(super) source: Tracked<Source>,
    /// Its file reader, in-flight reads and cached pictures belong to this server.
    pub(super) media: Tracked<crate::attachments::MediaStore>,
    pub(super) inbox: Tracked<Option<InboxRx>>,
    pub(super) pages: Tracked<crate::session_pages::State>,
    pub(super) opening: Tracked<Option<crate::session_pages::Opening>>,
    pub(super) store: Tracked<Box<peer::Link>>,
    pub(super) jobs: crate::jobs::ServerJobs,
    pub(super) request_reads: Tracked<crate::session_status::RequestReads>,
    pub(super) used: Tracked<Vec<String>>,
    pub(super) closed: Tracked<Vec<String>>,
    /// The server's models, providers and agents (the pickers' catalog).
    pub(super) pickers: Tracked<crate::pickers::PickerCatalog>,
    /// Its folders' git branches (the inbox's, the new-session page's).
    pub(super) branches: Tracked<crate::inbox_model::Branches>,
    /// Per-server worktree inventory, managed worktrees, last-used worktree, and branch picker.
    pub(super) new_worktree: Tracked<crate::new_worktree::NewWorktree>,
}

impl Half {
    /// Trades places with the window's fields: no copies and zero `Tracked` version bumps across
    /// all ten whole-cell fields (`source`, `media`, `inbox`, `pages`, `opening`, `store`,
    /// `request_reads`, `used`, `pickers`, `branches`) plus untracked `jobs`.
    pub(super) fn swap(&mut self, s: &mut App) {
        swap_tracked(&mut self.source, &mut s.source);
        swap_tracked(&mut self.media, &mut s.composer_ext.attach.store);
        if Tracked::untracked(&s.composer_ext.attach.store).waker.is_none()
            && let Some(wake) = Tracked::untracked(&s.waker).as_ref()
        {
            s.composer_ext.attach.store.set_waker(wake.clone());
        }
        swap_tracked(&mut self.inbox, &mut s.inbox);
        swap_tracked(&mut self.pages, &mut s.pages);
        swap_tracked(&mut self.opening, &mut s.opening);
        swap_tracked(&mut self.store, &mut s.store);
        s.jobs.swap_server(&mut self.jobs);
        swap_tracked(&mut self.request_reads, &mut s.request_reads);
        swap_tracked(&mut self.used, &mut s.project_state.used);
        swap_tracked(&mut self.closed, &mut s.project_state.closed);
        swap_tracked(&mut self.branches, &mut s.sidebar_inbox.branches);
        swap_tracked(&mut self.pickers, &mut s.composer_ext.pickers.catalog);
        s.kernel.slots.swap_tracked(&crate::new_worktree::NEW_WORKTREE, &mut self.new_worktree);
        #[cfg(not(target_arch = "wasm32"))]
        bump_half_rpc_ver();
    }

    /// Parks the outgoing server's half on a permanent switch (`enter`, `switch`): parks its
    /// `MediaStore` (closing any open lightbox and trimming to the parked warm floor), clears any
    /// non-empty inactive picker LRU cache, and bumps `HALF_RPC_VER`.
    ///
    /// Leaves unchanged swapped-out `Half` (11 cells) and `ServerData` (10 cells) `Tracked`
    /// versions untouched so cold per-session memos (`session-content-*`, `timeline-fade-*`,
    /// `session-pills-*`, and virtual row memos) remain valid when returning to this server; each
    /// server owns distinct `Tracked::id`s and `s.checkout.touch()` invalidates active views.
    pub(super) fn park_outgoing(&mut self) {
        self.media.park();
        if Tracked::untracked(&self.pickers).has_inactive_lru() {
            self.pickers.clear_inactive_lru();
        }
        #[cfg(not(target_arch = "wasm32"))]
        bump_half_rpc_ver();
    }

    /// Unified non-swapping O(1) tri-state readiness probe for a parked server half in window `s`,
    /// covering every `.per_server` system, `Link`'s own peer stream, snapshot staleness, and all
    /// pending deadlines (returning `ReadyNow`, earliest `DueAt`, or `Idle` with zero duplicate checks).
    pub(super) fn parked_readiness(
        &self,
        s: &App,
        key: &ServerKey,
        now: f64,
        now_ms: i64,
        now_inst: rune::time::Instant,
    ) -> crate::tick::ParkedReadiness {
        use crate::tick::ParkedReadiness;
        let store = Tracked::untracked(&self.store);
        if peer::has_pending_events(store)
            || Tracked::untracked(&self.inbox).as_ref().is_some_and(InboxRx::has_pending)
            || Tracked::untracked(&self.opening).is_some()
            || crate::incoming::has_backlog(s, key)
        {
            return ParkedReadiness::ReadyNow;
        }
        let source = Tracked::untracked(&self.source);
        let server_base = match source {
            Source::Live { server, .. } => Some(server.base.as_str()),
            _ => None,
        };
        let (server_data_r, waiting_for_link) = store.parked_server_data_readiness(server_base, now, now_ms, now_inst);
        let mut out = self.jobs.parked_readiness(now, now_inst)
            .merge(crate::launch::parked_readiness(s, key, now, now_inst))
            .merge(crate::session_viewed::parked_readiness(key, now_ms, now_inst))
            .merge(crate::queue::parked_readiness(s, key, now, now_inst))
            .merge(server_data_r)
            .merge(crate::inbox_model::parked_archived_readiness(s, key, source, now, now_inst));
        if out.is_ready() { return out; }
        out = out.merge(s.services.session_states.parked_readiness(key.as_str(), now, now_inst, |sid| store.has_session_untracked(sid)));
        if out.is_ready() { return out; }
        let routed = match Tracked::untracked(&s.route) {
            crate::Route::Session { server, id } if server == key => Some(id.as_str()),
            _ => None,
        };
        let link_down = crate::reconnect::link_of(s, key.as_str()) != opencode_kit::servers::link::Link::Online;
        let stall_suppressed = waiting_for_link || link_down;
        let cells = store.parked_vault_cells();
        let parked_fp = cells.map(|c| crate::session_pages::cold_pack::ParkedFingerprint {
            active_server_ver: s.checkout.version(),
            running_ver: c.running.1,
            sessions_ver: c.sessions_structural(s),
            transcripts_len: c.transcripts_len,
            unpack_seq: c.unpack_seq,
            turn_or_tool_settled_seq: c.turn_or_tool_settled_seq,
        });
        out = out.merge(Tracked::untracked(&self.pages).parked_readiness(parked_fp, routed, stall_suppressed, now_inst));
        if out.is_ready() { return out; }
        if let Some(cells) = cells {
            if snap::is_parked_stale(s, key, &cells) {
                return ParkedReadiness::ReadyNow;
            }
            let source_cell = (Tracked::id(&self.source), Tracked::version(&self.source));
            let rr_cell = (Tracked::id(&self.request_reads), Tracked::version(&self.request_reads));
            out = out.merge(crate::session_status::parked_readiness(
                s, key, source, Tracked::untracked(&self.request_reads), &cells, source_cell, rr_cell, now, now_inst,
            ));
        }
        out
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
    parked_rpc_cache: Cell<(u64, u64, u64, u64)>,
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

    pub(crate) fn parked_stop_timeout(&self, now_ms: i64) -> Option<f64> {
        self.slot.parked.iter()
            .filter_map(|(_, _, half)| Tracked::untracked(&half.store).next_stop_timeout(now_ms))
            .reduce(f64::min)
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

    /// Visits project `id` on a parked `server` by reference without cloning or swapping checkouts.
    pub(crate) fn with_parked_project<R>(
        &self,
        server: &ServerKey,
        id: &str,
        f: impl FnOnce(Option<&Project>) -> R,
    ) -> R {
        let _ = &*self.state;
        let mut f = Some(f);
        if let Some((_, _, half)) = self.slot.parked.iter().find(|(k, ..)| k == server)
            && let Some(Some(out)) = Tracked::untracked(&half.store)
                .with_home_data(|projects, _, _, _, _| f.take().map(|cb| cb(projects.iter().find(|p| p.id == id))))
        {
            return out;
        }
        match f {
            Some(cb) => cb(None),
            None => unreachable!("with_home_data dropped closure result after invoking it"),
        }
    }

    /// Looks up project `id` on a parked `server` without swapping checkouts.
    pub(crate) fn parked_project(&self, server: &ServerKey, id: &str) -> Option<Project> {
        self.with_parked_project(server, id, |p| p.cloned())
    }

    /// Resolves a session's project on a parked `server` by id, exact/worktree directory, or
    /// longest containing project root without swapping checkouts.
    pub(crate) fn parked_project_for_dir(&self, server: &ServerKey, project_id: Option<&str>, directory: &str) -> Option<Project> {
        let _ = &*self.state;
        let (_, _, half) = self.slot.parked.iter().find(|(k, ..)| k == server)?;
        let nw = Tracked::untracked(&half.new_worktree);
        let dir = opencode_kit::path::trim(directory.trim());
        let pid = project_id.unwrap_or("");
        Tracked::untracked(&half.store)
            .with_home_data(|projects, _, _, _, _| {
                if !dir.is_empty() {
                    let at = |p: &&Project| {
                        opencode_kit::path::same(opencode_kit::path::trim(&p.directory), dir)
                            || nw.has_listed_worktree(&p.id, dir)
                            || opencode_kit::project::with_project_scope(server.as_str(), || {
                                opencode_kit::project::project_has_sandbox(&p.id, dir)
                            })
                    };
                    if let Some(p) = (!pid.is_empty()).then(|| projects.iter().find(|p| p.id == pid)).flatten().filter(&at).or_else(|| projects.iter().find(&at)) {
                        return Some(p.clone());
                    }
                }
                if !pid.is_empty() && pid != "global"
                    && let Some(p) = projects.iter().find(|p| p.id == pid)
                {
                    return Some(p.clone());
                }
                projects
                    .iter()
                    .filter(|p| p.id != "global" && opencode_kit::path::contains(&p.directory, dir))
                    .max_by_key(|p| p.directory.len())
                    .cloned()
            })
            .flatten()
    }

    /// Visits parked server `key`'s navigation data inputs without swapping or subscribing.
    pub(crate) fn with_parked_nav<R>(
        &self,
        key: &ServerKey,
        f: impl FnOnce(&peer::Link, &[String], &crate::inbox_model::Branches, &crate::new_worktree::NewWorktree, (u64, u64)) -> R,
    ) -> Option<R> {
        let (_, _, half) = self.slot.parked.iter().find(|(k, ..)| k == key)?;
        Some(f(
            Tracked::untracked(&half.store).as_ref(),
            Tracked::untracked(&half.closed),
            Tracked::untracked(&half.branches),
            Tracked::untracked(&half.new_worktree),
            (Tracked::id(&half.new_worktree), Tracked::version(&half.new_worktree)),
        ))
    }

    /// Order-independent untracked stamp of every parked server's navigation-visible inputs
    /// (`0` when no parked servers exist).
    pub(crate) fn parked_nav_stamp(&self, s: &App) -> u64 {
        if self.slot.parked.is_empty() { return 0; }
        use std::hash::{Hash, Hasher};
        let mut xor = 0u64;
        for (key, _, half) in &self.slot.parked {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            let cells = Tracked::untracked(&half.store).parked_vault_cells().map(|c| {
                (c.sessions_structural(s), c.projects, c.recent_page, c.running, c.requests, c.pending, c.inboxes)
            });
            (
                key,
                (Tracked::id(&half.source), Tracked::version(&half.source)),
                (Tracked::id(&half.closed), Tracked::version(&half.closed)),
                Tracked::untracked(&half.branches).version(),
                s.working_jobs_version(key),
                (Tracked::id(&half.new_worktree), Tracked::version(&half.new_worktree)),
                cells,
            )
                .hash(&mut h);
            xor ^= h.finish();
        }
        xor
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

    /// Whether parked server `key` has a connected live request queue (untracked).
    pub(crate) fn is_parked_live(&self, key: &ServerKey) -> bool {
        self.slot.parked.iter().find(|(k, ..)| k == key).is_some_and(|(_, _, half)| {
            matches!(Tracked::untracked(&half.source), Source::Live { requests: Some(_), .. })
        })
    }

    /// Inspects parked server `key`'s [`Source`] without tracking or swapping checkouts.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_parked_source<R>(
        &self,
        key: &ServerKey,
        f: impl FnOnce(&Source) -> R,
    ) -> Option<R> {
        self.slot
            .parked
            .iter()
            .find(|(k, ..)| k == key)
            .map(|(_, _, half)| f(Tracked::untracked(&half.source)))
    }

    /// Pushes `Tracked::id` of each parked server's `sessions` cell matching `keep_server`
    /// (untracked, without swapping).
    pub(crate) fn collect_parked_session_cell_ids(
        &self,
        keep_server: impl Fn(&ServerKey) -> bool,
        out: &mut Vec<u64>,
    ) {
        for (key, _, half) in &self.slot.parked {
            if keep_server(key)
                && let Some(cell_id) = Tracked::untracked(&half.store).sessions_cell_id()
                && !out.contains(&cell_id)
            {
                out.push(cell_id);
            }
        }
    }

    /// Visits every parked server's `(store, pages, pickers, branches)` without swapping or subscribing.
    pub(crate) fn for_each_parked(
        &self,
        mut f: impl FnMut(&peer::Link, &crate::session_pages::State, &crate::pickers::PickerCatalog, &crate::inbox_model::Branches),
    ) {
        for (_, _, half) in &self.slot.parked {
            f(
                Tracked::untracked(&half.store).as_ref(),
                Tracked::untracked(&half.pages),
                Tracked::untracked(&half.pickers),
                Tracked::untracked(&half.branches),
            );
        }
    }

    /// Visits every parked server half's `(media, used, closed, new_worktree)` without swapping or subscribing.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn for_each_parked_extras(
        &self,
        mut f: impl FnMut(
            &crate::attachments::MediaStore,
            (&[String], usize),
            (&[String], usize),
            &crate::new_worktree::NewWorktree,
        ),
    ) {
        for (_, _, half) in &self.slot.parked {
            let used = Tracked::untracked(&half.used);
            let closed = Tracked::untracked(&half.closed);
            f(
                Tracked::untracked(&half.media),
                (used.as_slice(), used.capacity()),
                (closed.as_slice(), closed.capacity()),
                Tracked::untracked(&half.new_worktree),
            );
        }
    }

    /// Untracked version stamp of the active checkout key and every parked server's Home-visible
    /// data (`used` project IDs and `projects`/`sessions`/`recent_page` `Tracked` versions).
    pub(crate) fn home_data_stamp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.slot.active.hash(&mut h);
        self.state_untracked().synced.hash(&mut h);
        self.slot.parked.len().hash(&mut h);
        // `swap_to` rotates `self.slot.parked` on every `with_server`, so combine entries order-independently.
        let mut parked_xor = 0u64;
        for (key, meta, half) in &self.slot.parked {
            let mut eh = std::collections::hash_map::DefaultHasher::new();
            (
                key,
                &meta.base,
                Tracked::untracked(&half.used),
                Tracked::version(&half.new_worktree),
                Tracked::untracked(&half.store).home_data_stamp(),
            )
                .hash(&mut eh);
            parked_xor ^= eh.finish();
        }
        parked_xor.hash(&mut h);
        h.finish()
    }

    /// Order-independent untracked stamp of every parked server's hibernation inputs (`0` when no
    /// parked servers exist). Eliminates periodic 60 s busy-recheck wakeups for parked servers.
    pub(crate) fn parked_hibernate_stamp(&self) -> u64 {
        if self.slot.parked.is_empty() { return 0; }
        use std::hash::{Hash, Hasher};
        let mut xor = 0u64;
        for (key, _, half) in &self.slot.parked {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (
                key,
                Tracked::untracked(&half.opening).is_some(),
                Tracked::untracked(&half.pages).has_pool(),
                Tracked::untracked(&half.store).hibernate_data_stamp(),
            ).hash(&mut h);
            xor ^= h.finish();
        }
        xor
    }

    /// Whether any parked server currently has running sessions, queued steering/compaction inbox
    /// work, or in-flight requests (untracked, zero checkout swaps).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_parked_active_work(&self) -> bool {
        self.has_parked_active_work_where(|_, _| true)
    }

    /// Whether any parked server matching `include` currently has running sessions, queued
    /// steering/compaction inbox work, or in-flight requests (untracked, zero checkout swaps).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_parked_active_work_where(
        &self,
        mut include: impl FnMut(&ServerKey, &Source) -> bool,
    ) -> bool {
        self.slot.parked.iter().any(|(key, _, half)| {
            include(key, Tracked::untracked(&half.source))
                && Tracked::untracked(&half.store)
                    .with_browser_rpc_data(|_, running, inboxes, _, requests| {
                        !running.is_empty()
                            || !requests.is_empty()
                            || inboxes
                                .values()
                                .any(|i| i.steering().next().is_some() || i.compaction.is_some())
                    })
                    .unwrap_or(false)
        })
    }

    /// Order-independent untracked stamp of every parked server's handle, listing, `sessions`, and
    /// `running` versions (`0` when no parked servers exist). O(1) cached on quiet frames, zero SipHash.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn parked_browser_rpc_stamp(&self) -> u64 {
        if self.slot.parked.is_empty() { return 0; }
        let pv = peer::browser_rpc_ver();
        let hv = HALF_RPC_VER.with(Cell::get);
        let cv = Tracked::version(&self.state);
        let (cpv, chv, ccv, cached) = self.parked_rpc_cache.get();
        if cpv == pv && chv == hv && ccv == cv {
            return cached;
        }
        let stamp = self.compute_parked_browser_rpc_stamp();
        self.parked_rpc_cache.set((pv, hv, cv, stamp));
        stamp
    }

    /// Untracked check whether any parked server half has in-flight or unmerged `session_pages` work.
    pub(crate) fn has_parked_page_work_in_flight(&self) -> bool {
        self.slot
            .parked
            .iter()
            .any(|(_, _, half)| Tracked::untracked(&half.pages).has_in_flight_work())
    }

    /// Approximate heap bytes owned by `CheckoutState::snaps` without touching `Tracked` cells,
    /// deduplicating shared `Project` handles via `seen_bytes`.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn snaps_estimated_bytes(&self, seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
        let snaps = &self.state_untracked().snaps;
        let mut total = snaps
            .capacity()
            .saturating_mul(size_of::<ServerKey>() + size_of::<FxHashMap<String, Snap>>() + 1);
        for by_id in snaps.values() {
            total = total.saturating_add(
                by_id.capacity().saturating_mul(size_of::<String>() + size_of::<Snap>() + 1),
            );
            for (id, snap) in by_id {
                total = total.saturating_add(id.capacity());
                if let Some(root) = &snap.missing_root {
                    total = total.saturating_add(root.len());
                }
                if let Some(proj) = &snap.project
                    && seen_bytes.insert(std::sync::Arc::as_ptr(proj).addr())
                {
                    total = total
                        .saturating_add(size_of::<Project>())
                        .saturating_add(crate::inbox_model::project_heap_bytes(proj, seen_bytes));
                }
            }
        }
        total
    }

    /// Approximate heap bytes owned by parked server halves' `RequestReads` tables.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn parked_request_reads_bytes(&self) -> usize {
        self.slot.parked.iter().fold(0usize, |acc, (_, _, half)| {
            acc.saturating_add(Tracked::untracked(&half.request_reads).estimated_bytes())
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn compute_parked_browser_rpc_stamp(&self) -> u64 {
        #[inline]
        fn mix64(mut x: u64) -> u64 {
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            x ^ (x >> 31)
        }
        #[inline]
        fn fold_bytes(mut h: u64, bytes: &[u8]) -> u64 {
            for &b in bytes { h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3); }
            h
        }
        let mut xor = 0u64;
        for (key, meta, half) in &self.slot.parked {
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            h = fold_bytes(h, key.as_str().as_bytes());
            h = fold_bytes(h ^ 0xff, meta.base.as_bytes());
            h ^= u64::from(meta.auth.is_some());
            if let Some(auth) = &meta.auth { h = fold_bytes(h ^ 0xfe, auth.as_bytes()); }
            h = mix64(h ^ Tracked::id(&half.source));
            h = mix64(h ^ Tracked::version(&half.source));
            h = mix64(h ^ Tracked::untracked(&half.store).browser_rpc_stamp());
            xor ^= h;
        }
        xor
    }
}
