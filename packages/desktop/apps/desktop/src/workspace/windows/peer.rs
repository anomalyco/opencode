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
use std::sync::{Arc, Mutex};

use opencode_kit::client::{EventHub, EventReceiver, Incoming};
use opencode_kit::model::{Inbox, Pending, Project, SessionInfo, Transcript};
use rune::Tracked;

mod vault;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use vault::browser_rpc_ver;
pub(crate) use vault::ParkedVaultCells;
pub use vault::ServerData;
#[cfg(not(target_arch = "wasm32"))]
use vault::{BrowserRpcTuple, next_browser_rpc_ver};
use vault::{At, Vault};

use crate::events::Heard;
use crate::{App, Source};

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
    /// Whether this window's plugins (or fixture recorder) currently listen for
    /// `session.tool.progress` metadata; updated on `join`, `leave`, and `heard`.
    wants_tool_progress_meta: bool,
}

/// The server's event stream, while windows hold it (`ServerPeer`'s lifecycle: it opens with
/// the first window to join and ends with the last to leave, when the peer drops).
struct Stream {
    hub: EventHub,
    events: EventReceiver,
    /// Events drained and coalesced from `events` awaiting `apply_shared` within frame budgets.
    pending: RefCell<VecDeque<Incoming>>,
}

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

    /// Non-swapping O(1) readiness probe over `token`'s `heard` queue, `pending`, and SSE stream.
    pub(crate) fn has_pending_events(&self, token: u64) -> bool {
        self.stream.events.has_pending()
            || !self.stream.pending.borrow().is_empty()
            || self.members.borrow().iter().any(|m| m.token == token && !m.heard.is_empty())
    }

    /// Approximate heap bytes retained by queued SSE events (`stream.events`, `stream.pending`)
    /// and member `heard` queues on this peer, deduplicating shared `Rc<Heard>` / `Arc<str>`
    /// pointers against `seen`.
    pub(crate) fn stream_backlog_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        let mut total = self.stream.events.estimated_bytes_dedup(seen);
        if let Ok(pending) = self.stream.pending.try_borrow() {
            total = total
                .saturating_add(pending.capacity().saturating_mul(std::mem::size_of::<Incoming>()))
                .saturating_add(
                    pending
                        .iter()
                        .fold(0usize, |acc, m| acc.saturating_add(m.heap_bytes_dedup(seen))),
                );
        }
        if let Ok(members) = self.members.try_borrow() {
            for member in members.iter() {
                total = total.saturating_add(
                    member
                        .heard
                        .capacity()
                        .saturating_mul(std::mem::size_of::<Rc<Heard>>()),
                );
                for h in &member.heard {
                    total = total.saturating_add(crate::events::rc_heard_bytes(h, seen));
                }
            }
        }
        total
    }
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

    /// Version stamp of this server's `projects`, non-cost structural `sessions`, and `recent_page`
    /// cells, whether held in a shared [`ServerPeer`] vault or stashed locally before joining.
    pub(crate) fn home_data_stamp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        self.with_vault_data(|d| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (
                Tracked::id(&d.projects),
                Tracked::version(&d.projects),
                crate::session_cost::sessions_structural_version_cell(Tracked::id(&d.sessions), Tracked::version(&d.sessions)),
                Tracked::id(&d.recent_page),
                Tracked::version(&d.recent_page),
            )
                .hash(&mut h);
            h.finish()
        })
        .unwrap_or(0)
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

    /// Approximate heap bytes retained by this link's shared peer stream queues (`0` before join).
    pub(crate) fn stream_backlog_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        self.peer.as_ref().map_or(0, |p| p.stream_backlog_bytes(seen))
    }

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
        self.with_vault_data(ParkedVaultCells::from_data)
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

    /// Reads this parked server's navigation session-list cells without swapping or subscribing
    /// when its vault is at home (or local before joining a peer).
    #[allow(clippy::type_complexity)]
    pub(crate) fn with_nav_data<R>(
        &self,
        f: impl FnOnce(
            &[Project],
            &[SessionInfo],
            &crate::recent_page::Page,
            &HashSet<String>,
            &HashSet<(String, String)>,
            &[Pending],
            &HashMap<String, Inbox>,
            (u64, u64),
        ) -> R,
    ) -> Option<R> {
        let read = |d: &ServerData| {
            f(
                Tracked::untracked(&d.projects),
                Tracked::untracked(&d.sessions),
                Tracked::untracked(&d.recent_page),
                Tracked::untracked(&d.running),
                Tracked::untracked(&d.requests),
                Tracked::untracked(&d.pending),
                Tracked::untracked(&d.inboxes),
                (Tracked::id(&d.projects), Tracked::version(&d.projects)),
            )
        };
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
}

fn next_token() -> u64 {
    TOKENS.with(|t| {
        t.set(t.get() + 1);
        t.get()
    })
}

#[inline]
fn sync_rpc_home(vault: &mut Vault, peer: &ServerPeer) {
    #[cfg(not(target_arch = "wasm32"))]
    { let v = vault.sync_browser_rpc(); peer.browser_rpc_ver.set(v); }
    #[cfg(target_arch = "wasm32")]
    let _ = (vault, peer);
}

fn push_member(peer: &ServerPeer, token: u64, wake: Option<rune::Waker>, wants_tool_progress_meta: bool) {
    if let Some(w) = &wake { peer.wakers.lock().unwrap_or_else(|e| e.into_inner()).push((token, w.clone())); }
    peer.members.borrow_mut().push(Member {
        token,
        wake,
        heard: VecDeque::new(),
        view: View::Current,
        wants_tool_progress_meta,
    });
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
    if link.peer.is_some() {
        return;
    }
    let mut local = link.local.borrow_mut();
    vault::swap_with_app!(&mut *local, s);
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
    push_member(&peer, token, wake, true);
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
    let wants_meta = s.wants_tool_progress_meta();
    if let Some(m) = peer.members.borrow_mut().iter_mut().find(|m| m.token == token) {
        m.wants_tool_progress_meta = wants_meta;
    }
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
                vault: RefCell::new(vault),
                stream: Stream { hub, events, pending: RefCell::default() },
                members: RefCell::default(),
                wakers,
                #[cfg(not(target_arch = "wasm32"))] browser_rpc_ver: Cell::new(0),
            });
            // The runtime holds it while the server is listed, whatever windows come and go.
            crate::servers::runtime::keep_peer(&key, &peer);
            peer
        }
    };
    push_member(&peer, token, wake, s.wants_tool_progress_meta());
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
pub fn subscribe_to(s: &App, ty: &'static str, wake: rune::Waker) -> Option<(String, EventReceiver)> {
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

/// `poll`: drains available stream events into `peer.stream.pending` with coalescing (so
/// superseded `session.tool.progress` snapshots collapse immediately instead of backing up),
/// applies popped items to the shared copy inside the frame `deadline` slice, and returns what
/// this window hasn't reacted to yet in strict FIFO order alongside `has_more`.
pub fn heard(s: &mut App, deadline: rune::time::Instant, max_react: usize) -> (Vec<Rc<Heard>>, bool) {
    const DRAIN_CHUNK: usize = 128;
    const MAX_RAW_DRAIN: usize = 512;
    const MAX_APPLY: usize = 64;
    const PENDING_SHRINK_TRIGGER: usize = 128;
    const PENDING_SHRINK_FLOOR: usize = 16;
    const LARGE_DROP_BYTES: usize = 64 * 1024;
    let Some(peer) = s.store.peer.clone() else { return (Vec::new(), false) };
    let bounded = !crate::headless() || crate::harness_writes();
    let max_react = max_react.max(1);
    let token = s.store.token;
    let wants_meta = s.wants_tool_progress_meta();
    let (already_queued, keep_meta) = {
        let mut members = peer.members.borrow_mut();
        let mut queued = 0usize;
        let mut any_meta = wants_meta;
        for m in members.iter_mut() {
            if m.token == token {
                m.wants_tool_progress_meta = wants_meta;
                queued = m.heard.len();
            } else {
                any_meta |= m.wants_tool_progress_meta;
            }
        }
        (queued, any_meta)
    };
    let mut more = false;

    // Drain events in bounded chunks with coalescing so lock holds stay short while 10 Hz
    // tool-progress snapshots collapse immediately instead of backing up.
    let mut dropped = Vec::new();
    {
        let mut pending = peer.stream.pending.borrow_mut();
        let mut drained_total = 0usize;
        loop {
            let chunk = if bounded {
                DRAIN_CHUNK.min(MAX_RAW_DRAIN.saturating_sub(drained_total))
            } else {
                DRAIN_CHUNK
            };
            if chunk == 0 {
                more |= peer.stream.events.has_pending();
                break;
            }
            let (n, has_more) = peer.stream.events.drain_coalesced_into(&mut pending, chunk, &mut dropped);
            drained_total += n;
            if !has_more || n == 0 {
                break;
            }
            if bounded && (drained_total >= MAX_RAW_DRAIN || rune::time::Instant::now() >= deadline) {
                more = true;
                break;
            }
        }
    }
    if dropped.iter().any(|m| {
        matches!(m, Incoming::ToolProgress { raw_metadata, .. } if raw_metadata.len() >= LARGE_DROP_BYTES)
            || matches!(m, Incoming::Event { ty, .. } if ty == "session.tool.progress")
    }) {
        opencode_ui::drop_off_ui(dropped);
    }

    let mut applied: Vec<Rc<Heard>> = Vec::new();
    if !bounded || already_queued < max_react {
        let max_apply = if bounded {
            max_react.saturating_sub(already_queued).clamp(1, MAX_APPLY)
        } else {
            usize::MAX
        };
        loop {
            if bounded
                && (applied.len() >= max_apply
                    || (!applied.is_empty() && rune::time::Instant::now() >= deadline))
            {
                if !peer.stream.pending.borrow().is_empty() {
                    more = true;
                }
                break;
            }
            let next = {
                let mut pending = peer.stream.pending.borrow_mut();
                let item = pending.pop_front();
                if pending.is_empty() && pending.capacity() > PENDING_SHRINK_TRIGGER {
                    pending.shrink_to(PENDING_SHRINK_FLOOR);
                }
                item
            };
            let Some(m) = next else { break };
            applied.push(Rc::new(s.apply_shared_for_peer(m, keep_meta)));
        }
    } else if !peer.stream.pending.borrow().is_empty() {
        more = true;
    }

    if !applied.is_empty() {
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
    if !peer.stream.pending.borrow().is_empty() || peer.stream.events.has_pending() {
        more = true;
    }
    (out, more)
}
