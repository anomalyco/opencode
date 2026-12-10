//! The session data every window of one server shares, and the server's event stream. The
//! server's projects, sessions, transcripts, running sessions, stops, open requests and inboxes
//! are one copy for the process ([`ServerData`]), as Desktop's windows read one server's sync
//! store, so a session open in two windows loads once and updates in both. What each window
//! shows (tabs, page, panes, scroll, drafts, closed tabs) stays its own.
//!
//! The copy lives in the server's [`ServerPeer`] between turns. Rune runs one window's turn at a
//! time, and each turn starts and ends in `App::turn_scope`: [`enter`] moves the copy into the
//! window's own fields, [`leave`] moves it back, so code reads and writes plain fields with no
//! shared borrow (a turn that finds the copy out has a bug, and panics).
//!
//! The peer holds the server's one event stream. The first window to poll after events come
//! applies them to the copy once (`App::apply_shared`), and every window of the server, itself
//! included, then reacts to each in its own view (`App::react`), in order. A window that closes
//! or opens mid-stream loses nothing: the events wait in the peer, not in a window. A window
//! that changes the copy from what only it heard (its own reads' replies, a press of Stop)
//! marks it ([`touch`]), and the others draw it when its turn ends. The app's server runtime
//! (`servers::runtime`) holds each listed server's peer, so it lives as long as the server is
//! listed, with or without windows; a window works against one server at a time, and its halves
//! of the others keep what they read before joining (`stash`, `unstash`).

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use opencode_kit::client::{EventHub, Incoming, try_coalesce_delta};
use opencode_kit::model::{Inbox, Pending, Project, SessionInfo, Transcript};
use rune::Tracked;

use crate::events::Heard;
use crate::{App, Source};

/// One server's session data. Its fields are whole `Tracked` cells, traded with the window's
/// as they are, so a cell keeps its id and version from window to window: a region or cache
/// keyed on a version holds across turns until some window writes the cell.
#[derive(Default)]
pub struct ServerData {
    recent_page: Tracked<crate::recent_page::Page>,
    recent_reload: crate::recent_page::Reload,
    projects: Tracked<Vec<Project>>,
    sessions: Tracked<Vec<SessionInfo>>,
    transcripts: Tracked<HashMap<String, Transcript>>,
    transcript_edits: crate::events::TranscriptEdits,
    running: Tracked<HashSet<String>>,
    stops: Tracked<crate::stop::Stops>,
    requests: Tracked<HashSet<(String, String)>>,
    pending: Tracked<Vec<Pending>>,
    inboxes: Tracked<HashMap<String, Inbox>>,
    /// The prompts on their way to the server, from any of its windows (`send_failed`).
    unsent: Tracked<crate::send_failed::Log>,
    /// The index the palette and Home search the sessions in: one for all the server's windows.
    session_search: crate::switcher::search_index::SessionSearch,
}

/// Trades every field of `ServerData` with `App`'s disjoint fields in place. Exhaustive
/// destructuring keeps [`ServerData::swap`] and [`swap_local`] in sync at compile time.
macro_rules! swap_with_app {
    ($data:expr, $app:expr) => {{
        let ServerData {
            recent_page, recent_reload, projects, sessions, transcripts, transcript_edits,
            running, stops, requests, pending, inboxes, unsent, session_search,
        } = $data;
        std::mem::swap(recent_page, &mut $app.recent_page);
        std::mem::swap(recent_reload, &mut $app.recent_reload);
        std::mem::swap(projects, &mut $app.projects);
        std::mem::swap(sessions, &mut $app.sessions);
        std::mem::swap(transcripts, &mut $app.transcripts);
        std::mem::swap(transcript_edits, &mut $app.transcript_edits);
        std::mem::swap(running, &mut $app.running);
        std::mem::swap(stops, &mut $app.stops);
        std::mem::swap(requests, &mut $app.requests);
        std::mem::swap(pending, &mut $app.pending);
        std::mem::swap(inboxes, &mut $app.inboxes);
        std::mem::swap(unsent, &mut $app.unsent);
        std::mem::swap(session_search, &mut $app.session_search);
    }};
}

#[cfg(not(target_arch = "wasm32"))]
type BrowserRpcTuple = [(u64, u64); 6];

impl ServerData {
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    fn browser_rpc_tuple(&self) -> BrowserRpcTuple {
        [
            (Tracked::id(&self.sessions), Tracked::version(&self.sessions)), (Tracked::id(&self.running), Tracked::version(&self.running)),
            (Tracked::id(&self.stops), Tracked::version(&self.stops)), (Tracked::id(&self.inboxes), Tracked::version(&self.inboxes)),
            (Tracked::id(&self.pending), Tracked::version(&self.pending)), (Tracked::id(&self.requests), Tracked::version(&self.requests)),
        ]
    }

    /// Trades places with the window's fields: no copies, no allocations, no writes.
    fn swap(&mut self, s: &mut App) { swap_with_app!(self, s); }

    /// Bumps all 10 whole `Tracked` cells in `self` on a permanent switch away from a server,
    /// preserving `transcript_edits`'s epoch across the pure-reactivity touch on `transcripts`.
    fn touch_tracked(&mut self) {
        let ServerData {
            recent_page, recent_reload: _, projects, sessions, transcripts, transcript_edits,
            running, stops, requests, pending, inboxes, unsent, session_search: _,
        } = self;
        Tracked::touch(recent_page);
        Tracked::touch(projects);
        Tracked::touch(sessions);
        let (cell, before) = (Tracked::id(transcripts), Tracked::version(transcripts));
        Tracked::touch(transcripts);
        transcript_edits.note_reactive_touch(cell, before, Tracked::version(transcripts));
        Tracked::touch(running);
        Tracked::touch(stops);
        Tracked::touch(requests);
        Tracked::touch(pending);
        Tracked::touch(inboxes);
        Tracked::touch(unsent);
    }

    /// The window's fields, which it no longer holds.
    fn take(s: &mut App) -> ServerData {
        let mut data = ServerData::default();
        data.swap(s);
        data
    }

    /// A window joins with what it read: what this copy lacks goes in (sessions and transcripts
    /// no other window loaded, its projects while none are listed).
    fn absorb(&mut self, mut from: ServerData) {
        if self.sessions.is_empty() {
            *self.recent_page = std::mem::take(&mut *from.recent_page);
            self.recent_reload = from.recent_reload;
        }
        if self.projects.is_empty() { *self.projects = std::mem::take(&mut *from.projects); }
        for info in from.sessions.drain(..) {
            if !self.sessions.iter().any(|x| x.id == info.id) { self.sessions.push(info); }
        }
        for (id, transcript) in std::mem::take(&mut *from.transcripts) { self.transcripts.entry(id).or_insert(transcript); }
        self.running.extend(std::mem::take(&mut *from.running));
        self.stops.active_sync.absorb(std::mem::take(&mut from.stops.active_sync));
        self.requests.extend(std::mem::take(&mut *from.requests));
        for p in std::mem::take(&mut *from.pending) {
            if !self.pending.iter().any(|x| x.id() == p.id()) { self.pending.push(p); }
        }
        for (id, inbox) in std::mem::take(&mut *from.inboxes) { self.inboxes.entry(id).or_insert(inbox); }
        self.unsent.absorb(std::mem::take(&mut *from.unsent));
    }

    fn user_message_ids(&self) -> Vec<String> {
        self.transcripts.values().flat_map(|t| t.user_message_ids().into_iter().map(str::to_owned))
            .chain(self.inboxes.values().flat_map(|i| i.items.iter().map(|it| it.id.clone()))).collect()
    }
}

/// The peer's half of the copy's trade with the window whose turn it is. A turn trades `data`
/// with the window's fields in place, so no cell is made or dropped for it.
struct Vault {
    /// [`At::Home`]: the copy. [`At::Out`]: the window's own empty cells, which go back into its
    /// fields when its turn ends.
    data: ServerData,
    at: At,
    #[cfg(not(target_arch = "wasm32"))] rpc_tuple: BrowserRpcTuple,
    #[cfg(not(target_arch = "wasm32"))] rpc_ver: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl Vault {
    #[inline]
    fn sync_browser_rpc(&mut self) -> u64 {
        let tuple = self.data.browser_rpc_tuple();
        if tuple != self.rpc_tuple { self.rpc_tuple = tuple; self.rpc_ver = next_browser_rpc_ver(); }
        self.rpc_ver
    }
}

/// Where the copy is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum At { Home, Out { token: u64 } }

/// Whether a window has drawn the copy as it is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum View { Current, Stale }

/// One window of the server.
struct Member {
    token: u64,
    wake: Option<rune::Waker>,
    /// Stream events applied to the copy that it hasn't reacted to yet, in order.
    heard: VecDeque<Rc<Heard>>,
    view: View,
}

/// The server's event stream, while windows hold it (`ServerPeer`'s lifecycle: it opens with
/// the first window to join and ends with the last to leave, when the peer drops).
struct Stream { hub: EventHub, events: Receiver<Incoming>, peeked: RefCell<Option<Incoming>> }

/// One server's shared data and stream, held by its windows.
pub struct ServerPeer {
    vault: RefCell<Vault>,
    stream: Stream,
    members: RefCell<Vec<Member>>,
    /// The members' wakers, for the stream's thread to wake them all.
    wakers: Arc<Mutex<Vec<(u64, rune::Waker)>>>,
    /// Monotonic stamp while `vault.at == At::Home` (`0` while checked out).
    #[cfg(not(target_arch = "wasm32"))] browser_rpc_ver: Cell<u64>,
}

impl ServerPeer {
    /// Reads this server's known sessions, running ids, and transcripts while its vault is at home.
    pub fn with_data<R>(
        &self,
        f: impl FnOnce(&[SessionInfo], &HashSet<String>, &HashMap<String, Transcript>) -> R,
    ) -> Option<R> {
        let vault = self.vault.borrow();
        (vault.at == At::Home).then(|| f(&vault.data.sessions, &vault.data.running, &vault.data.transcripts))
    }

    /// Version stamp of this server's sessions, running set, and transcripts while its vault is at home.
    pub fn data_version(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let vault = self.vault.borrow();
        if vault.at != At::Home { return 0; }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (Tracked::id(&vault.data.sessions), Tracked::version(&vault.data.sessions), Tracked::id(&vault.data.running),
         Tracked::version(&vault.data.running), Tracked::id(&vault.data.transcripts), Tracked::version(&vault.data.transcripts)).hash(&mut h);
        h.finish()
    }

    /// Every user message id in this server's transcripts while its vault is at home (another
    /// server's window resting must not prune user-message metadata belonging to this server).
    pub fn user_message_ids(&self) -> Vec<String> {
        let vault = self.vault.borrow();
        if vault.at != At::Home { Vec::new() } else { vault.data.user_message_ids() }
    }

    /// Non-swapping O(1) readiness probe over `token`'s `heard` queue and SSE stream (1-item peek).
    pub(crate) fn has_pending_events(&self, token: u64) -> bool {
        if self.members.borrow().iter().any(|m| m.token == token && !m.heard.is_empty()) || self.stream.peeked.borrow().is_some() {
            return true;
        }
        self.stream.events.try_recv().ok().is_some_and(|m| { *self.stream.peeked.borrow_mut() = Some(m); true })
    }
}

/// Non-swapping O(1) snapshot of parked `ServerData` cell versions and cold-pack counters.
#[derive(Clone, Copy)]
pub(crate) struct ParkedVaultCells {
    pub(crate) sessions: (u64, u64), pub(crate) projects: (u64, u64), pub(crate) recent_page: (u64, u64),
    pub(crate) running: (u64, u64), pub(crate) stops: (u64, u64), pub(crate) requests: (u64, u64),
    pub(crate) pending: (u64, u64), pub(crate) inboxes: (u64, u64), pub(crate) synced: bool,
    pub(crate) transcripts_len: usize, pub(crate) unpack_seq: u64, pub(crate) turn_or_tool_settled_seq: u64,
}

impl ParkedVaultCells {
    /// Non-cost structural `(id, version)` of parked `sessions`; `self.sessions` stays raw for lineage callers.
    #[inline] pub(crate) fn sessions_structural(&self, s: &App) -> (u64, u64) { crate::session_cost::sessions_structural_version_for(s, self.sessions.0, self.sessions.1) }
}

/// Whether a window's turn changed the copy from what only it heard.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Edit { #[default] Clean, Dirty }

/// A window's place in its server's peer.
#[derive(Default)]
pub struct Link {
    peer: Option<Rc<ServerPeer>>,
    /// This window among the members.
    token: u64,
    edit: Edit,
    /// What the window read of the server before it joined the peer, while it works against
    /// another server (`servers::runtime`). Wrapped in `RefCell` so [`stash`] / [`unstash`] swap
    /// whole `Tracked` cells in place via `Tracked::untracked(&s.store)` without bumping `s.store`
    /// or allocating/dropping fresh `Tracked` cell IDs.
    local: RefCell<ServerData>,
    #[cfg(not(target_arch = "wasm32"))] local_rpc_tuple: Cell<BrowserRpcTuple>,
    #[cfg(not(target_arch = "wasm32"))] local_rpc_ver: Cell<u64>,
}

impl Link {
    fn with_vault_data<R>(&self, f: impl FnOnce(&ServerData) -> R) -> Option<R> {
        match &self.peer {
            Some(peer) => { let v = peer.vault.borrow(); (v.at == At::Home).then(|| f(&v.data)) }
            None => Some(f(&self.local.borrow())),
        }
    }

    /// User message ids in transcripts held locally before joining a peer (plus inbox items).
    pub(crate) fn local_user_message_ids(&self) -> Vec<String> { self.local.borrow().user_message_ids() }

    /// Version stamp of this server's `projects`, `sessions`, and `recent_page` cells, whether
    /// held in a shared [`ServerPeer`] vault or stashed locally before joining.
    pub(crate) fn home_data_stamp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        self.with_vault_data(|d| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (Tracked::id(&d.projects), Tracked::version(&d.projects), Tracked::id(&d.sessions),
             Tracked::version(&d.sessions), Tracked::id(&d.recent_page), Tracked::version(&d.recent_page)).hash(&mut h);
            h.finish()
        }).unwrap_or(0)
    }

    /// Untracked activity stamp for parked-server hibernation (omits `transcripts` version so
    /// token deltas never trigger scans; tracks whole-transcript count and busy cells).
    pub(crate) fn hibernate_data_stamp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        self.with_vault_data(|d| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (
                Tracked::version(&d.running), Tracked::version(&d.stops),
                Tracked::version(&d.requests), Tracked::version(&d.pending),
                Tracked::version(&d.inboxes), Tracked::version(&d.unsent),
                Tracked::untracked(&d.transcripts).len(), Tracked::untracked(&d.sessions).len(),
            ).hash(&mut h);
            h.finish()
        }).unwrap_or(0)
    }

    /// Whether this server's known session list contains `sid`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_session(&self, sid: &str) -> bool {
        self.with_server_data(|sessions, _| sessions.iter().any(|s| s.id == sid)).unwrap_or(false)
    }

    /// Reads this parked server's `sessions` and `running` without swapping or subscribing.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_server_data<R>(&self, f: impl FnOnce(&[SessionInfo], &HashSet<String>) -> R) -> Option<R> {
        self.with_vault_data(|d| f(Tracked::untracked(&d.sessions), Tracked::untracked(&d.running)))
    }

    /// Shared [`ServerPeer`] pointer identity for deduplicating memory accounting across servers.
    pub(crate) fn peer_id(&self) -> Option<usize> { self.peer.as_ref().map(|p| Rc::as_ptr(p) as usize) }

    /// Non-swapping O(1) readiness probe on this half's own `self.peer` (matching `peer::heard`).
    #[inline]
    pub(crate) fn has_pending_events(&self) -> bool {
        self.peer.as_ref().is_some_and(|p| p.has_pending_events(self.token))
    }

    /// Whether this server's known session list contains `sid` without swapping or subscribing.
    pub(crate) fn has_session_untracked(&self, sid: &str) -> bool {
        self.with_vault_data(|d| Tracked::untracked(&d.sessions).iter().any(|s| s.id == sid)).unwrap_or(false)
    }

    /// Non-swapping O(1) tri-state readiness over parked `stops`, `unsent`, and `recent_reload`,
    /// plus `unsent.waiting_for_link()` for `tell_stall` parity.
    pub(crate) fn parked_server_data_readiness(
        &self, server_base: Option<&str>, now: f64, now_ms: i64, now_inst: rune::time::Instant,
    ) -> (crate::tick::ParkedReadiness, bool) {
        use crate::tick::ParkedReadiness as R;
        self.with_vault_data(|d| {
            let unsent = Tracked::untracked(&d.unsent);
            let stops = Tracked::untracked(&d.stops).parked_readiness(now_ms, now_inst, Tracked::untracked(&d.running), Tracked::untracked(&d.inboxes), Tracked::untracked(&d.transcripts));
            let outbox = match unsent.parked_readiness(server_base, now) {
                crate::send_failed::OutboxReadiness::Idle => R::Idle,
                crate::send_failed::OutboxReadiness::ReadyNow => R::ReadyNow,
                crate::send_failed::OutboxReadiness::DueClock(due) => R::from_clock_due(due, now, now_inst),
            };
            let reload = match d.recent_reload {
                crate::recent_page::Reload::Scheduled(at) => R::from_instant_due(at, now_inst),
                _ => R::Idle,
            };
            (stops.merge(outbox).merge(reload), unsent.waiting_for_link())
        }).unwrap_or((R::Idle, false))
    }

    /// Reads this parked server's tracked cell versions and cold-pack counters without swapping.
    pub(crate) fn parked_vault_cells(&self) -> Option<ParkedVaultCells> {
        #[inline] fn cv<T>(t: &Tracked<T>) -> (u64, u64) { (Tracked::id(t), Tracked::version(t)) }
        self.with_vault_data(|d| ParkedVaultCells {
            sessions: cv(&d.sessions), projects: cv(&d.projects), recent_page: cv(&d.recent_page),
            running: cv(&d.running), stops: cv(&d.stops), requests: cv(&d.requests),
            pending: cv(&d.pending), inboxes: cv(&d.inboxes),
            synced: Tracked::untracked(&d.stops).active_sync.synced(), transcripts_len: Tracked::untracked(&d.transcripts).len(),
            unpack_seq: d.transcript_edits.unpack_seq(), turn_or_tool_settled_seq: d.transcript_edits.turn_or_tool_settled_seq(),
        })
    }

    /// `Tracked::id` of this server's `sessions` cell without swapping or subscribing.
    pub(crate) fn sessions_cell_id(&self) -> Option<u64> {
        match &self.peer {
            Some(peer) => {
                let vault = peer.vault.try_borrow().ok()?;
                (vault.at == At::Home).then(|| Tracked::id(&vault.data.sessions))
            }
            None => {
                let local = self.local.try_borrow().ok()?;
                Some(Tracked::id(&local.sessions))
            }
        }
    }

    /// Reads this server's `projects`, `sessions`, `transcripts`, `inboxes`, and `session_search`
    /// without swapping or subscribing when its vault is at home (or local before joining a peer).
    pub(crate) fn with_home_data<R>(
        &self,
        f: impl FnOnce(&[Project], &[SessionInfo], &HashMap<String, Transcript>, &HashMap<String, Inbox>, &crate::switcher::search_index::SessionSearch) -> R,
    ) -> Option<R> {
        let read = |d: &ServerData| f(Tracked::untracked(&d.projects), Tracked::untracked(&d.sessions), Tracked::untracked(&d.transcripts), Tracked::untracked(&d.inboxes), &d.session_search);
        match &self.peer {
            Some(peer) => { let vault = peer.vault.try_borrow().ok()?; (vault.at == At::Home).then(|| read(&vault.data)) }
            None => { let local = self.local.try_borrow().ok()?; Some(read(&local)) }
        }
    }

    /// Reads parked browser-RPC activity cells (`synced`, `running`, `inboxes`, `pending`,
    /// `requests`) without swapping or subscribing. Returns `None` when checked out.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_browser_rpc_data<R>(
        &self,
        f: impl FnOnce(bool, &HashSet<String>, &HashMap<String, Inbox>, &[Pending], &HashSet<(String, String)>) -> R,
    ) -> Option<R> {
        self.with_vault_data(|d| {
            f(
                Tracked::untracked(&d.stops).active_sync.synced(),
                Tracked::untracked(&d.running), Tracked::untracked(&d.inboxes),
                Tracked::untracked(&d.pending), Tracked::untracked(&d.requests),
            )
        })
    }

    /// O(1) monotonic stamp of `sessions`, `running`, `stops`, `inboxes`, `pending`, and
    /// `requests` for parked `browser_rpc` reconcile (`0` while a peer vault is checked out).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn browser_rpc_stamp(&self) -> u64 {
        match &self.peer { Some(peer) => peer.browser_rpc_ver.get(), None => self.local_rpc_ver.get() }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    fn sync_local_rpc(&self, local: &ServerData) {
        let tuple = local.browser_rpc_tuple();
        if tuple != self.local_rpc_tuple.get() {
            self.local_rpc_tuple.set(tuple);
            self.local_rpc_ver.set(next_browser_rpc_ver());
        }
    }

    /// Bumps all 10 outgoing `ServerData` `Tracked` cells on a permanent switch away from either an
    /// unjoined (`local`) or joined (`peer.vault`) server, so any view `region` reading only
    /// `ServerData` cells invalidates immediately. For joined servers this bumps the shared vault
    /// cells' versions without setting `Edit::Dirty` or calling `stale_others`: another open window
    /// on the same server is not woken immediately and at most rebuilds once on its next draw.
    pub(crate) fn touch_server_data(&self) {
        match &self.peer {
            Some(peer) => {
                let mut vault = peer.vault.borrow_mut();
                debug_assert!(vault.at == At::Home, "touch_server_data called while peer vault is checked out");
                if vault.at == At::Home {
                    vault.data.touch_tracked();
                    sync_rpc_home(&mut vault, peer);
                }
            }
            None => {
                let mut local = self.local.borrow_mut();
                local.touch_tracked();
                #[cfg(not(target_arch = "wasm32"))]
                self.sync_local_rpc(&local);
            }
        }
    }
}

thread_local! {
    static TOKENS: Cell<u64> = const { Cell::new(0) };
    #[cfg(not(target_arch = "wasm32"))]
    static BROWSER_RPC_VER: Cell<u64> = const { Cell::new(1) };
}

fn next_token() -> u64 { TOKENS.with(|t| { t.set(t.get() + 1); t.get() }) }

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn browser_rpc_ver() -> u64 { BROWSER_RPC_VER.with(Cell::get) }

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn next_browser_rpc_ver() -> u64 {
    BROWSER_RPC_VER.with(|v| { let n = v.get().wrapping_add(1).max(1); v.set(n); n })
}

#[inline]
fn sync_rpc_home(vault: &mut Vault, peer: &ServerPeer) {
    #[cfg(not(target_arch = "wasm32"))]
    { let v = vault.sync_browser_rpc(); peer.browser_rpc_ver.set(v); }
    #[cfg(target_arch = "wasm32")]
    let _ = (vault, peer);
}

fn push_member(peer: &ServerPeer, token: u64, wake: Option<rune::Waker>) {
    if let Some(w) = &wake { peer.wakers.lock().unwrap_or_else(|e| e.into_inner()).push((token, w.clone())); }
    peer.members.borrow_mut().push(Member { token, wake, heard: VecDeque::new(), view: View::Current });
}

fn make_wake_all(wakers: Arc<Mutex<Vec<(u64, rune::Waker)>>>) -> rune::Waker {
    Arc::new(move || wakers.lock().unwrap_or_else(|e| e.into_inner()).iter().for_each(|(_, w)| w()))
}

fn finish_dirty(s: &mut App, peer: &ServerPeer, token: u64) {
    if Tracked::untracked(&s.store).edit == Edit::Dirty {
        s.store.edit = Edit::Clean;
        stale_others(peer, token);
    }
}

/// Trades `App`'s disjoint server-data fields with an unjoined `Link`'s reusable `local` cells in
/// place (mirroring `Vault::data` for joined peers): allocates and drops zero `Tracked` cell IDs
/// and avoids taking `DerefMut` on `s.store`.
///
/// Invariant: `swap_local` is an involution (its own inverse), so [`stash`] and [`unstash`] must
/// always run in balanced pairs around `Half::swap` while no peer vault is checked out.
fn swap_local(s: &mut App) {
    let link = Tracked::untracked(&s.store);
    if link.peer.is_some() { return; }
    let mut local = link.local.borrow_mut();
    swap_with_app!(&mut *local, s);
    #[cfg(not(target_arch = "wasm32"))]
    link.sync_local_rpc(&local);
}

/// The window's half of a server it hasn't joined is put away: what it read goes with the half.
pub fn stash(s: &mut App) { swap_local(s); }
/// The window's half of a server it hasn't joined comes back, with what it read.
pub fn unstash(s: &mut App) { swap_local(s); }

/// A new member of `peer` for a window's half that has read nothing of its own yet: the copy is
/// its from the start (a torn-out tab's window, a server the window gets a half of).
pub fn member(peer: Rc<ServerPeer>, wake: Option<rune::Waker>) -> Link {
    let token = next_token();
    push_member(&peer, token, wake);
    Link { peer: Some(peer), token, edit: Edit::Clean, ..Default::default() }
}

/// `App::turn_scope`: the window's turn starts, with its server's copy in its fields.
pub fn enter(s: &mut App) {
    let Some(peer) = s.store.peer.clone() else { return };
    let token = s.store.token;
    let mut vault = peer.vault.borrow_mut();
    match vault.at {
        At::Home => {
            vault.data.swap(s);
            vault.at = At::Out { token };
            #[cfg(not(target_arch = "wasm32"))]
            peer.browser_rpc_ver.set(0);
        }
        At::Out { token: other } if other == token => {}
        At::Out { token: other } => panic!("window {token}'s turn found the server data in window {other}'s"),
    }
}

/// `App::turn_scope`: the turn ends; the copy goes back, and if the turn changed it from what
/// only it heard, the server's other windows draw it.
pub fn leave(s: &mut App) {
    let Some(peer) = s.store.peer.clone() else { return };
    let token = s.store.token;
    let mut vault = peer.vault.borrow_mut();
    match vault.at {
        At::Out { token: t } if t == token => {
            vault.data.swap(s);
            vault.at = At::Home;
            sync_rpc_home(&mut vault, &peer);
        }
        At::Home => {}
        At::Out { token: other } => panic!("window {token}'s turn ended with the server data in window {other}'s"),
    }
    drop(vault);
    finish_dirty(s, &peer, token);
}

fn stale_others(peer: &ServerPeer, token: u64) {
    let wake: Vec<_> = peer.members.borrow_mut().iter_mut().filter(|m| m.token != token).filter_map(|m| {
        m.view = View::Stale;
        m.wake.clone()
    }).collect();
    wake.iter().for_each(|w| w());
}

/// The window changed the copy from what only it heard (a reply, a press): the others draw it.
pub fn touch(s: &mut App) {
    if s.store.peer.is_some() { s.store.edit = Edit::Dirty; }
}

/// `poll`: another window changed the copy since this one drew it.
pub fn behind(s: &mut App) -> bool {
    let Some(peer) = &s.store.peer else { return false };
    let token = s.store.token;
    peer.members.borrow_mut().iter_mut().find(|m| m.token == token).is_some_and(|m| std::mem::replace(&mut m.view, View::Current) == View::Stale)
}

/// The window, connected to its server, joins that server's peer, or starts it: what it read
/// goes into the copy, and the copy is in its fields for the rest of the turn.
pub fn join(s: &mut App, wake: Option<rune::Waker>) {
    let Source::Live { server, .. } = &*s.source else { return };
    let server = server.clone();
    let base = server.base.clone();
    if s.store.peer.as_ref().is_some_and(|p| p.stream.hub.base() == base) { return; }
    leave_server(s);
    let token = next_token();
    let key = crate::servers::runtime::active(s).clone();
    let found = crate::servers::runtime::peer(&key).filter(|p| p.stream.hub.base() == base);
    let peer = match found {
        Some(peer) => {
            let mut vault = peer.vault.borrow_mut();
            assert!(vault.at == At::Home, "a window joined while another's turn held the server data");
            vault.data.absorb(ServerData::take(s));
            vault.data.swap(s);
            vault.at = At::Out { token };
            #[cfg(not(target_arch = "wasm32"))]
            peer.browser_rpc_ver.set(0);
            drop(vault);
            peer
        }
        None => {
            let wakers: Arc<Mutex<Vec<(u64, rune::Waker)>>> = Arc::default();
            let hub = EventHub::start(server.clone(), crate::reconnect::STREAM_IDLE);
            let events = hub.subscribe(make_wake_all(wakers.clone()));
            let vault = Vault {
                data: ServerData::default(), at: At::Out { token },
                #[cfg(not(target_arch = "wasm32"))] rpc_tuple: Default::default(),
                #[cfg(not(target_arch = "wasm32"))] rpc_ver: next_browser_rpc_ver(),
            };
            let peer = Rc::new(ServerPeer {
                vault: RefCell::new(vault), stream: Stream { hub, events, peeked: RefCell::new(None) }, members: RefCell::default(), wakers,
                #[cfg(not(target_arch = "wasm32"))] browser_rpc_ver: Cell::new(0),
            });
            // The runtime holds it while the server is listed, whatever windows come and go.
            crate::servers::runtime::keep_peer(&key, &peer);
            peer
        }
    };
    push_member(&peer, token, wake);
    **s.store = Link { peer: Some(peer), token, edit: Edit::Dirty, ..Default::default() };
}

/// What a window has read of its server and can show without it: its projects, sessions and
/// loaded transcripts, copied out of the copy.
pub struct Reading {
    recent_page: crate::recent_page::Page,
    projects: Vec<Project>,
    sessions: Vec<SessionInfo>,
    transcripts: HashMap<String, Transcript>,
}

/// The window's reading of its server, before its half is replaced (the server signed us out,
/// moved, or signed back in): what it read stays on screen instead of going with the copy.
pub fn reading(s: &App) -> Reading {
    Reading { recent_page: (*s.recent_page).clone(), projects: (*s.projects).clone(), sessions: (*s.sessions).clone(), transcripts: (*s.transcripts).clone() }
}

/// Puts `reading` into a fresh half's empty fields.
pub fn keep_reading(s: &mut App, reading: Reading) {
    if s.projects.is_empty() { *s.projects = reading.projects; }
    if s.sessions.is_empty() { *s.recent_page = reading.recent_page; *s.sessions = reading.sessions; }
    for (id, t) in reading.transcripts { s.transcripts.entry(id).or_insert(t); }
}

/// The window leaves its server's peer (it closes, moves to another server, or loses it): it
/// keeps nothing of the copy, and the other windows keep it all. The last to leave ends the
/// peer, stream and data.
pub fn leave_server(s: &mut App) {
    let Some(peer) = s.store.peer.take() else { return };
    let token = s.store.token;
    let mut vault = peer.vault.borrow_mut();
    if vault.at == (At::Out { token }) {
        vault.data.swap(s);
        vault.at = At::Home;
        // Its writes and shared reconnect reads still out answer no window now.
        if vault.data.unsent.release(token) | vault.data.stops.active_sync.release_owner(token) {
            s.store.edit = Edit::Dirty;
        }
        sync_rpc_home(&mut vault, &peer);
    }
    drop(vault);
    peer.members.borrow_mut().retain(|m| m.token != token);
    peer.wakers.lock().unwrap_or_else(|e| e.into_inner()).retain(|(t, _)| *t != token);
    finish_dirty(s, &peer, token);
}

/// `setup`, for an adopted window: the stream wakes it from now on.
pub fn set_waker(s: &App, wake: rune::Waker) {
    let Some(peer) = &s.store.peer else { return };
    let token = s.store.token;
    if let Some(m) = peer.members.borrow_mut().iter_mut().find(|m| m.token == token) { m.wake = Some(wake.clone()); }
    let mut wakers = peer.wakers.lock().unwrap_or_else(|e| e.into_inner());
    wakers.retain(|(t, _)| *t != token);
    wakers.push((token, wake));
}

/// A waker for work done for the copy (the shared session index): it wakes every window of the
/// server, so whichever has the next turn lands it. The window's own outside a peer.
pub fn waker(s: &App) -> Option<rune::Waker> {
    let Some(peer) = &s.store.peer else { return (*s.waker).clone() };
    Some(make_wake_all(peer.wakers.clone()))
}

/// This window among its server's windows (0 before it joins one): whose writer a prompt went
/// out through (`send_failed::Phase::Sending`).
pub fn token(s: &App) -> u64 { s.store.token }

/// Non-swapping O(1) readiness probe on `link`'s own peer stream and member `heard` queue.
#[inline]
pub(crate) fn has_pending_events(link: &Link) -> bool { link.has_pending_events() }

/// The window's server's stream events of type `ty` only, woken by `wake` (`EventHub::subscribe_to`),
/// with that server's base: None before the window joins one.
#[cfg(not(target_arch = "wasm32"))]
pub fn subscribe_to(s: &App, ty: &'static str, wake: rune::Waker) -> Option<(String, Receiver<Incoming>)> {
    let hub = &s.store.peer.as_ref()?.stream.hub;
    Some((hub.base().to_owned(), hub.subscribe_to(ty, wake)))
}

/// The base of the window's server's stream, once it joined one.
#[cfg(not(target_arch = "wasm32"))]
pub fn base(s: &App) -> Option<&str> { Some(s.store.peer.as_ref()?.stream.hub.base()) }

/// Whether the window holds a peer (it joined, or was adopted into one).
pub fn joined(s: &App) -> bool { s.store.peer.is_some() }

/// Runs `f` on `s` in a turn of its own, for work outside the event loop's turns (a window's
/// first state, built before its first turn).
pub fn in_turn(s: &mut App, f: impl FnOnce(&mut App)) {
    crate::servers::runtime::enter(s); f(s); crate::servers::runtime::leave(s);
}

/// Coalesces a `session.text.delta` or `session.reasoning.delta` into the latest event for the
/// same `sessionID` in `fresh`, scanning past interleaved foreign-session events while stopping at
/// any same-session event, `session.deleted`, or non-`Event` barrier (`Opened`, `Reconnected`,
/// `StreamDown`, `Unanswered`, `Status`, `Failed`, `ActiveFailed`).
fn coalesce_session_delta(fresh: &mut [Incoming], next: &Incoming) -> bool {
    let Incoming::Event { ty, data } = next else { return false };
    if !matches!(ty.as_str(), "session.text.delta" | "session.reasoning.delta") {
        return false;
    }
    let Some(sid) = data.get("sessionID").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty()) else {
        return false;
    };
    for prev in fresh.iter_mut().rev() {
        match prev {
            Incoming::Event { ty: pty, data: pdata } => {
                if pty == "session.deleted" {
                    return false;
                }
                if pdata.get("sessionID").and_then(serde_json::Value::as_str) == Some(sid) {
                    return try_coalesce_delta(prev, next);
                }
            }
            // Non-`Event` stream lifecycle and status messages act as hard barriers.
            _ => return false,
        }
    }
    false
}

/// `poll`: the stream's new events, applied to the copy once by whichever window polls first,
/// then what this window hasn't reacted to yet, in strict FIFO order. Returns `(items, has_more)`
/// so live callers schedule an immediate wake whenever unread items remain after a slice budget.
pub fn heard(s: &mut App, deadline: rune::time::Instant, max_react: usize) -> (Vec<Rc<Heard>>, bool) {
    const MAX_RAW: usize = 512;
    const MAX_COALESCED: usize = 64;
    let Some(peer) = s.store.peer.clone() else { return (Vec::new(), false) };
    let bounded = !crate::headless() || crate::harness_writes();
    let max_react = max_react.max(1);
    let token = s.store.token;
    let already_queued = peer.members.borrow().iter().find(|m| m.token == token).map_or(0, |m| m.heard.len());
    let mut more = false;
    let mut fresh: Vec<Incoming> = Vec::new();
    if !bounded || already_queued < max_react {
        let max_coalesced = max_react.saturating_sub(already_queued).min(MAX_COALESCED).max(1);
        let mut raw = 0usize;
        loop {
            if bounded && (raw >= MAX_RAW || fresh.len() >= max_coalesced || (!fresh.is_empty() && rune::time::Instant::now() >= deadline)) {
                more = true;
                break;
            }
            let m = match peer.stream.peeked.borrow_mut().take() {
                Some(m) => m,
                None => match peer.stream.events.try_recv() { Ok(m) => m, Err(_) => break },
            };
            raw += 1;
            if coalesce_session_delta(&mut fresh, &m) { continue; }
            fresh.push(m);
        }
    } else {
        more = true;
    }
    if !fresh.is_empty() {
        let applied: Vec<Rc<Heard>> = fresh.into_iter().map(|m| Rc::new(s.apply_shared(m))).collect();
        let wake: Vec<_> = peer.members.borrow_mut().iter_mut().filter_map(|m| {
            m.heard.extend(applied.iter().cloned());
            m.wake.clone().filter(|_| m.token != token)
        }).collect();
        wake.iter().for_each(|w| w());
    }
    let out = peer.members.borrow_mut().iter_mut().find(|m| m.token == token).map(|m| {
        if bounded && m.heard.len() > max_react { more = true; m.heard.drain(..max_react).collect() }
        else { m.heard.drain(..).collect() }
    }).unwrap_or_default();
    (out, more)
}
