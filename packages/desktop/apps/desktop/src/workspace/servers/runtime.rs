//! Every server the app knows, live at once, as OpenCode Desktop keeps them
//! (`packages/app/src/runtime/server/machine.ts`, `runtime.tsx:62-138`): the app's own server
//! (`"sidecar"`), the servers added by address (`servers.json`) and plugins' ready servers, each
//! listed with a controller ([`opencode_kit::servers::controllers`]) and its one shared copy of
//! the session data and event stream ([`ServerPeer`]), shared while listed and torn down when
//! its last member window leaves.
//!
//! A window holds a half of its own for each server ([`Half`]: its reads' and writes' channels,
//! page loads, jobs, model catalog and used projects), and works against one server at a time,
//! the one its page shows ([`desired`]): that server's half and copy are checked out into the
//! window's plain fields, so the code that reads `s.sessions` or sends on `s.source` reads and
//! sends on that server. [`with_server`] checks another server out for a moment (its stream's
//! events, its replies, its launch), and [`switch`] changes the page's server. Every turn starts
//! checked out on the page's server ([`enter`]).
//!
//! What a window shows of the servers it isn't checked out on (its tabs' marks and titles) is
//! read whenever each was last checked out ([`Checkout::snap`]).

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use opencode_servers::health::Health;
use opencode_servers::{ServerConn, controllers};
use rune::machine::Attempt;
use rune::{Tracked, Tx};

mod refit;

pub use self::refit::{bind, leave_all, moved};
use super::half::{Listing, Meta};
pub use super::half::{Boot, Checkout, Half, InboxRx};
use super::snap;
pub(crate) use super::snap::{LinkStatusKind, active_link_status_kind, active_server_semantic_stamp, servers_semantic_digest, snaps_digest};
use crate::windows::peer::{self, ServerPeer};
use crate::{App, Route, Source};

/// A listed server, as windows connect to it.
#[derive(Clone)]
pub struct Listed {
    pub key: ServerKey,
    /// Its controller's attempt: a new one (new HTTP credentials) is a new connection.
    pub attempt: Attempt,
    pub server: Server,
    pub conn: ServerConn,
    /// What lists and panels call it.
    pub name: String,
    /// It answered our credentials with 401: it stays listed, with no connection, until it
    /// takes them again or gets new ones (`ServerControllerState.unauthorized`).
    pub signed_out: bool,
}

#[derive(Default)]
struct Runtime {
    controllers: controllers::State,
    listed: Vec<Listed>,
    /// Each listed server's copy and stream while at least one window remains a member.
    peers: HashMap<ServerKey, Rc<ServerPeer>>,
    /// Whether live server management has started (local sidecar or remote-only mode).
    live: bool,
    /// The app's own server, as launch found it.
    sidecar: Option<Server>,
    /// Monotonic counter bumped whenever `sidecar`'s endpoint or credentials change.
    sidecar_gen: u64,
    /// What the last sync listed, to step the controllers only on a change.
    inputs: Vec<(ServerConn, String)>,
    /// Last `(servers::version, server_sources::version, sidecar_gen, local_server_version)` synced.
    registry_stamp: Option<(u64, u64, u64, u64)>,
    version: u64,
    #[cfg(not(target_arch = "wasm32"))]
    sidecar_published: u64,
}

thread_local! {
    static RUNTIME: RefCell<Runtime> = RefCell::default();
    /// The server the running turn is checked out on (`Route::here`, `Tab::session`).
    static CURRENT: RefCell<ServerKey> = RefCell::new(ServerKey::sidecar());
    /// Monotonic count of checkout swaps (including temporary `with_server` checkouts).
    static SWAP_GEN: Cell<u64> = const { Cell::new(0) };
}

#[cfg(target_arch = "wasm32")]
impl Runtime {
    /// On `wasm32`, maps any listed alias whose canonical endpoint matches `"sidecar"` onto
    /// `"sidecar"` so shared peers stay pinned to the primary slot across alias add/remove cycles.
    fn canonical_peer_key<'a>(&'a self, key: &'a ServerKey) -> &'a ServerKey {
        if key.is_sidecar() { return key; }
        let Some(t) = self.listed.iter().find(|l| l.key == *key) else { return key };
        self.listed.iter().find(|o| o.key.is_sidecar() && super::registry::same_server_endpoint(&o.server, &t.server)).map_or(key, |o| &o.key)
    }

    /// Reconciles alias-keyed peers onto `"sidecar"` once `"sidecar"` is listed with the same endpoint.
    fn reconcile_alias_peers(&mut self) {
        let aliases: Vec<_> = self.peers.keys().filter_map(|k| {
            let c = self.canonical_peer_key(k);
            (c != k).then(|| (k.clone(), c.clone()))
        }).collect();
        for (alias, canon) in aliases {
            if let Some(p) = self.peers.remove(&alias) { self.peers.entry(canon).or_insert(p); }
        }
    }
}

/// Canonical URL comparison on `wasm32` (`canonical_endpoint_url`); exact raw-base equality on native.
pub(crate) fn same_endpoint_base(a: &str, b: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    if let Some(ca) = super::registry::canonical_endpoint_url(a) && super::registry::canonical_endpoint_url(b).as_deref() == Some(ca.as_str()) {
        return true;
    }
    a == b
}

fn same_endpoint(a: &Server, b: &Server) -> bool {
    #[cfg(target_arch = "wasm32")]
    if super::registry::same_server_endpoint(a, b) { return true; }
    a.base == b.base && a.auth_header() == b.auth_header()
}
fn strip_scheme(url: &str) -> String { url.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_owned() }

fn sort_listed(listed: &mut [Listed], inputs: &[(ServerConn, String)]) {
    let order: Vec<ServerKey> = inputs.iter().map(|(c, _)| c.key()).collect();
    listed.sort_by_key(|l| order.iter().position(|k| *k == l.key));
}

/// The server the running turn works against.
pub fn current() -> ServerKey { CURRENT.with_borrow(Clone::clone) }

fn set_current(key: &ServerKey) {
    CURRENT.with_borrow_mut(|c| { if c != key { *c = key.clone(); } });
    opencode_kit::project::set_project_scope(key.as_str());
}

/// The app's own server, as the first window's launch found it.
pub fn set_sidecar(server: &Server) {
    RUNTIME.with_borrow_mut(|r| {
        r.live = true;
        if r.sidecar.as_ref().is_none_or(|s| !same_endpoint(s, server)) {
            r.sidecar = Some(server.clone().with_scope(ServerKey::SIDECAR));
            r.sidecar_gen = r.sidecar_gen.wrapping_add(1);
            r.registry_stamp = None;
        }
    });
}

/// Marks the runtime live in remote-only mode with no local sidecar server.
pub fn bind_remote_only() {
    RUNTIME.with_borrow_mut(|r| {
        r.live = true;
        if r.sidecar.take().is_some() { r.sidecar_gen = r.sidecar_gen.wrapping_add(1); }
        r.registry_stamp = None;
    });
}

/// Clears the app's own local sidecar server when local server is disabled at runtime.
pub fn clear_sidecar() {
    RUNTIME.with_borrow_mut(|r| {
        if r.sidecar.take().is_some() { r.sidecar_gen = r.sidecar_gen.wrapping_add(1); }
        r.registry_stamp = None;
    });
}

/// The app's own server (`"sidecar"`), whichever server a window shows.
pub fn own_server() -> Option<Server> { RUNTIME.with_borrow(|r| r.sidecar.clone()) }

/// Whether `key` is the primary (`"sidecar"`) slot on this machine (loopback, or fixture).
pub fn is_local_sidecar(key: &ServerKey) -> bool {
    key.is_sidecar()
        && !super::local_server_disabled()
        && RUNTIME.with_borrow(|r| r.sidecar.as_ref().is_none_or(Server::is_local))
}

/// The listed servers, the app's own first.
pub fn listed() -> Vec<Listed> { RUNTIME.with_borrow(|r| r.listed.clone()) }
/// Changes whenever the listed servers do.
pub fn version() -> u64 { RUNTIME.with_borrow(|r| r.version) }
/// Changes whenever the sidecar's endpoint or credentials do, even before `sync` runs.
pub(crate) fn sidecar_stamp() -> u64 { RUNTIME.with_borrow(|r| r.sidecar_gen) }
pub(crate) fn with_runtime_listed<R>(f: impl FnOnce(&[Listed], Option<&Server>) -> R) -> R { RUNTIME.with_borrow(|r| f(&r.listed, r.sidecar.as_ref())) }
pub(crate) fn swap_gen() -> u64 { SWAP_GEN.with(Cell::get) }

/// True when a managed local sidecar published a newer endpoint version that
/// `servers::runtime::poll` has not yet consumed (lock-free atomic + TLS read).
pub(crate) fn has_unconsumed_sidecar_publication() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    { super::sidecar::managed() && super::sidecar::published_version() != RUNTIME.with_borrow(|r| r.sidecar_published) }
    #[cfg(target_arch = "wasm32")]
    { false }
}
impl Runtime {
    fn peer_ref(&self, key: &ServerKey) -> Option<&Rc<ServerPeer>> {
        if let Some(p) = self.peers.get(key) { return Some(p); }
        #[cfg(target_arch = "wasm32")]
        {
            let canon = self.canonical_peer_key(key);
            if canon != key && let Some(p) = self.peers.get(canon) { return Some(p); }
            if let Some(t) = self.listed.iter().find(|l| l.key == *key) {
                return self.listed.iter().find(|o| o.key != *key && super::registry::same_server_endpoint(&o.server, &t.server)).and_then(|o| self.peers.get(&o.key));
            }
        }
        None
    }
}
pub(crate) fn peer(key: &ServerKey) -> Option<Rc<ServerPeer>> { RUNTIME.with_borrow(|r| r.peer_ref(key).cloned()) }

/// Weak handles to every `Pages` prefetch cache in this window (active and parked servers).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn all_cache_refs(s: &App) -> Vec<crate::session_pages::CacheRef> {
    let _ = &*s.checkout.state;
    s.pages.cache_ref().into_iter().chain(s.checkout.slot.parked.iter().filter_map(|(_, _, h)| Tracked::untracked(&h.pages).cache_ref())).collect()
}

/// True when `refs` already matches the exact set of `Pages` pools in this window (avoids
/// reallocating `Open::pages` on every turn).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn same_cache_refs(s: &App, refs: &[crate::session_pages::CacheRef]) -> bool {
    let _ = &*s.checkout.state;
    let mut pools = std::iter::once(&*s.pages).chain(s.checkout.slot.parked.iter().map(|(_, _, h)| Tracked::untracked(&h.pages))).filter(|p| p.has_pool());
    refs.iter().all(|r| pools.next().is_some_and(|p| p.same_pool(r))) && pools.next().is_none()
}

/// Visits user message ids held by every parked server half's `Pages` cache and local transcripts.
pub(crate) fn visit_parked_user_message_ids(s: &App, visit: &mut impl FnMut(&str)) {
    let _ = &*s.checkout.state;
    for (_, _, h) in &s.checkout.slot.parked {
        Tracked::untracked(&h.pages).visit_user_message_ids(visit);
        Tracked::untracked(&h.store).visit_local_user_message_ids(visit);
    }
}

/// Whether `a` and `b` resolve to the same shared `ServerPeer` (alias-aware on `wasm32`).
pub(crate) fn same_peer_key(a: &ServerKey, b: &ServerKey) -> bool {
    if a == b { return true; }
    #[cfg(not(target_arch = "wasm32"))]
    { false }
    #[cfg(target_arch = "wasm32")]
    RUNTIME.with_borrow(|r| {
        r.canonical_peer_key(a) == r.canonical_peer_key(b)
            || matches!((r.peer_ref(a), r.peer_ref(b)), (Some(pa), Some(pb)) if Rc::ptr_eq(pa, pb))
            || matches!((r.listed.iter().find(|l| l.key == *a), r.listed.iter().find(|l| l.key == *b)),
                (Some(la), Some(lb)) if super::registry::same_server_endpoint(&la.server, &lb.server))
    })
}

/// Visits user message ids held by every other server's shared peer (outside `active`).
pub(crate) fn visit_other_peer_user_message_ids(active: &ServerKey, visit: &mut impl FnMut(&str)) {
    RUNTIME.with_borrow(|r| {
        #[cfg(target_arch = "wasm32")]
        let active_peer = r.peer_ref(active);
        for (k, peer) in &r.peers {
            #[cfg(target_arch = "wasm32")]
            if k == r.canonical_peer_key(active) || active_peer.is_some_and(|ap| Rc::ptr_eq(ap, peer)) { continue; }
            #[cfg(not(target_arch = "wasm32"))]
            if k == active { continue; }
            peer.visit_user_message_ids(visit);
        }
    });
}

/// A window started `key`'s copy and stream: shared while `key` is listed and has members.
pub(crate) fn keep_peer(key: &ServerKey, peer: &Rc<ServerPeer>) {
    RUNTIME.with_borrow_mut(|r| {
        if !r.listed.iter().any(|l| l.key == *key) { return; }
        #[cfg(target_arch = "wasm32")]
        let store_key = r.canonical_peer_key(key).clone();
        #[cfg(not(target_arch = "wasm32"))]
        let store_key = key.clone();
        r.peers.insert(store_key, peer.clone());
    });
}

/// Drops `peer` when its last member window leaves, matching by pointer identity so a stale peer
/// never evicts a replacement peer and `wasm32` alias keys always match.
pub(crate) fn drop_peer(peer: &Rc<ServerPeer>) {
    RUNTIME.with_borrow_mut(|r| r.peers.retain(|_, p| !Rc::ptr_eq(p, peer)));
}

/// What panels and lists call server `key` (`servers.label`, `registry.tsx:325-331`): its name;
/// the app's own by the machine its `/api/info` names, else "This computer"; another by its
/// address.
pub fn label(key: &ServerKey) -> String {
    if let Some(name) = RUNTIME.with_borrow(|r| r.listed.iter().find(|l| l.key == *key).map(|l| l.name.clone())).filter(|n| !n.is_empty()) {
        return name;
    }
    if key.is_sidecar() {
        if let Some(own) = own_server().filter(|s| !s.is_local()) {
            return strip_scheme(&own.base);
        }
        return super::health::hostname(key).unwrap_or_else(|| opencode_i18n::t!("server.thisComputer").to_owned());
    }
    strip_scheme(key.as_str())
}

/// Server `key`'s health (`global.servers.health[key]`).
pub fn health(key: &ServerKey) -> Option<Health> { super::health::get(key) }
/// Whether server `key` refused our credentials (`selectServerSignedOut`).
pub fn signed_out(key: &ServerKey) -> bool { RUNTIME.with_borrow(|r| r.controllers.signed_out(key)) }

/// Lists the app's servers anew (`servers.synced`): the controllers start a connection for each
/// new server, end the ones gone, and start again for an HTTP server with new credentials.
fn sync(s: &App) {
    let srv_ver = super::version();
    let src_ver = crate::plugin_host::server_sources::version();
    let local_ver = super::local_server_version();
    let Some((reg_stamp, own)) = RUNTIME.with_borrow(|r| {
        let stamp = (srv_ver, src_ver, r.sidecar_gen, local_ver);
        (r.live && r.registry_stamp != Some(stamp)).then(|| (stamp, r.sidecar.clone()))
    }) else {
        return;
    };
    // The servers with an endpoint: a plugin's server that isn't ready has nothing to connect to.
    let inputs: Vec<(ServerConn, String)> = super::registry::list(s).into_iter().filter(|e| e.conn.http().is_some()).map(|e| (e.conn, e.name)).collect();
    RUNTIME.with_borrow_mut(|r| {
        if r.sidecar_gen == reg_stamp.2 && super::local_server_version() == reg_stamp.3 {
            r.registry_stamp = Some(reg_stamp);
        }
        if r.inputs == inputs { return; }
        r.inputs = inputs.clone();
        r.version += 1;
        let conns = inputs.iter().map(|(c, _)| c.clone()).collect();
        let fx = controllers::step(&mut r.controllers, controllers::Event::ServersSynced(conns));
        apply(r, fx, own.as_ref());
        // A server that keeps its controller may still move (the sidecar, a plugin's port): its
        // connection follows, and the copy starts again on the new address.
        for (conn, name) in &inputs {
            let key = conn.key();
            let Some(l) = r.listed.iter_mut().find(|l| l.key == key) else { continue };
            let server = server_for(conn, own.as_ref());
            if !same_endpoint(&server, &l.server) {
                r.peers.remove(&key);
            }
            l.server = server;
            l.conn = conn.clone();
            l.name = name.clone();
        }
        sort_listed(&mut r.listed, &inputs);
        #[cfg(target_arch = "wasm32")]
        r.reconcile_alias_peers();
    });
}

/// Runs the controllers' effects: a disposed server leaves the listing and drops its copy (one
/// that refused our credentials stays, signed out); a created one joins it.
fn apply(r: &mut Runtime, fx: rune::machine::Effects<controllers::Effect>, own: Option<&Server>) {
    for effect in fx {
        match effect {
            // One that refused our credentials stays listed, signed out (Home's lock, the tab's
            // Signed out panel), with no copy or stream.
            controllers::Effect::Dispose { key, attempt } => {
                r.peers.remove(&key);
                if r.controllers.signed_out(&key) {
                    r.listed.iter_mut().filter(|l| l.key == key).for_each(|l| l.signed_out = true);
                } else {
                    r.listed.retain(|l| !(l.key == key && l.attempt == attempt));
                }
            }
            controllers::Effect::Create { key, attempt, conn } => {
                let name = r.inputs.iter().find(|(c, _)| c.key() == key).map(|(_, n)| n.clone()).unwrap_or_default();
                r.listed.retain(|l| l.key != key);
                r.listed.push(Listed { key: key.clone(), attempt, server: server_for(&conn, own), conn, name, signed_out: false });
                controllers::step(&mut r.controllers, controllers::Event::ControllerCreated { key, attempt });
            }
        }
    }
    sort_listed(&mut r.listed, &r.inputs);
    #[cfg(target_arch = "wasm32")]
    r.reconcile_alias_peers();
}

/// A health probe answered (`health.reported`): a server that rejects its credentials stops its
/// connection, and starts it again once a probe with the same credentials answers.
pub fn reported(probe: &opencode_servers::health::Probe) {
    RUNTIME.with_borrow_mut(|r| {
        if !r.live { return; }
        let own = r.sidecar.clone();
        let event = controllers::Event::HealthReported { key: probe.key.clone(), auth: probe.auth.clone(), result: probe.result.clone() };
        let fx = controllers::step(&mut r.controllers, event);
        if !fx.is_empty() {
            apply(r, fx, own.as_ref());
            r.version += 1;
        }
    });
}

/// The connection for `conn`: the app's own server as launch found it; another with its
/// password, its files another machine's unless it's on the app's own loopback port.
fn server_for(conn: &ServerConn, own: Option<&Server>) -> Server {
    let key = conn.key();
    let Some(http) = conn.http().filter(|_| !conn.builtin()) else {
        return own.cloned().unwrap_or_else(|| Server::new(opencode_kit::client::DEFAULT_SERVER)).with_scope(key.as_str());
    };
    // Added and plugin servers have the same passive page readers as the initial server.
    let server = http.apply_auth(Server::anonymous(&http.url)).with_scope(key.as_str());
    if conn.local(own.map(|o| o.base.as_str())) { server } else { server.with_remote_files() }
}

/// The server the window works against now. Subscribes the enclosing `rune::region` to
/// `s.checkout.state` (which is bumped on permanent switches, never on temporary `with_server`
/// checkouts) while returning the currently checked-out `ServerKey`.
pub fn active(s: &App) -> &ServerKey {
    let _ = &*s.checkout.state;
    &s.checkout.slot.active
}

fn parked_half<'a>(s: &'a App, key: &ServerKey) -> Option<&'a Half> {
    s.checkout.slot.parked.iter().find(|(k, ..)| k == key).map(|(_, _, h)| h)
}

/// Resolves the canonical [`ServerKey`] owning session `sid`: open tab, active route, active
/// store, then parked stores and cached `known` snapshots for listed or tabbed servers only.
#[cfg(not(target_arch = "wasm32"))]
pub fn server_for_session(s: &App, sid: &str) -> Option<ServerKey> {
    if let Some(tab) = s.tabs.iter().find(|t| t.id == sid && !t.is_draft()) { return Some(tab.server.clone()); }
    if let Route::Session { id, server } = &*s.route && id == sid { return Some(server.clone()); }
    if s.session(sid).is_some() { return Some(active(s).clone()); }
    let _ = &*s.checkout.state;
    let alive = |k: &ServerKey| with_runtime_listed(|l, _| l.iter().any(|e| e.key == *k)) || s.tabs.iter().any(|t| t.server == *k);
    if let Some((k, ..)) = s.checkout.slot.parked.iter().find(|(k, _, h)| Tracked::untracked(&h.store).has_session(sid) && alive(k)) {
        return Some(k.clone());
    }
    s.checkout.state.snaps.iter().find_map(|(k, m)| (m.get(sid).is_some_and(|sn| sn.known) && alive(k)).then(|| k.clone()))
}

/// Alias for [`server_for_session`] kept for internal callers.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn session_server_key(s: &App, sid: &str) -> Option<ServerKey> { server_for_session(s, sid) }

/// Unique [`ServerKey`] owning `sid` across active, parked, and cached `known` sessions (`same_peer_key`), or `None` if absent/ambiguous.
pub(crate) fn unique_session_server_key(s: &App, sid: &str) -> Option<ServerKey> {
    let (mut found, tabs) = (None::<ServerKey>, Tracked::untracked(&s.tabs));
    let mut seen = |k: &ServerKey| match &found { None => { found = Some(k.clone()); true } Some(p) => same_peer_key(p, k) };
    let alive = |k: &ServerKey| with_runtime_listed(|l, _| l.iter().any(|e| e.key == *k)) || tabs.iter().any(|t| t.server == *k);
    if s.session_untracked(sid).is_some() && !seen(&s.checkout.slot.active) { return None; }
    if s.checkout.slot.parked.iter().any(|(k, _, h)| Tracked::untracked(&h.store).has_session_untracked(sid) && alive(k) && !seen(k)) { return None; }
    if Tracked::untracked(&s.checkout.state).snaps.iter().any(|(k, m)| m.get(sid).is_some_and(|sn| sn.known) && alive(k) && !seen(k)) { return None; }
    found
}

/// Returns the live [`Server`] handle for `key` if checked out or parked and not signed out.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn live_server_for_key(s: &App, key: &ServerKey) -> Option<Server> {
    if signed_out(key) { return None; }
    let _ = &*s.checkout.state;
    let source = if *key == s.checkout.slot.active { &*s.source } else { &*parked_half(s, key)?.source };
    match source { Source::Live { server, .. } => Some(server.clone()), _ => None }
}

/// Reads a parked server's `sessions` and `running` without swapping checkouts or subscribing.
pub(crate) fn with_parked_session_data<R>(
    s: &App,
    key: &ServerKey,
    f: impl FnOnce(&[opencode_kit::model::SessionInfo], &std::collections::HashSet<String>) -> R,
) -> Option<R> {
    parked_half(s, key).and_then(|half| Tracked::untracked(&half.store).with_server_data(f))
}

/// Reads a parked server's browser-RPC activity cells (`synced`, `running`, `inboxes`, `pending`,
/// `requests`) without swapping checkouts or subscribing.
pub(crate) fn with_parked_browser_rpc_data<R>(
    s: &App,
    key: &ServerKey,
    f: impl FnOnce(
        bool,
        &std::collections::HashSet<String>,
        &std::collections::HashMap<String, opencode_kit::model::Inbox>,
        &[opencode_kit::model::Pending],
        &std::collections::HashSet<(String, String)>,
    ) -> R,
) -> Option<R> {
    parked_half(s, key).and_then(|half| Tracked::untracked(&half.store).with_browser_rpc_data(f))
}

/// True when any server half other than `except` still targets `base`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn other_server_uses_base(s: &App, except: &ServerKey, base: &str) -> bool {
    let slot = &s.checkout.slot;
    (slot.active != *except && slot.meta.base == base)
        || slot.parked.iter().any(|(k, meta, _)| k != except && meta.base == base)
}

impl App {
    /// The server the window works against, when it isn't the app's own (a plugin's `<plugin>:<id>`,
    /// an added server's address): what plugins see as the current server.
    pub fn server_key(&self) -> Option<String> {
        let here = active(self);
        (!here.is_sidecar()).then(|| here.as_str().to_owned())
    }
}

/// Exact copyable stamp of every input read by [`desired`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DesiredStamp { pub(crate) route: (u64, u64), pub(crate) draft_tabs: (u64, u64), pub(crate) home: (u64, u64), pub(crate) settings_open: bool, pub(crate) settings_pages: (u64, u64), pub(crate) runtime_ver: u64 }
/// Exact copyable stamp of every input read by `windows::sync_shown`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ShownStamp { pub(crate) window: (u64, u64), pub(crate) tabs: (u64, u64), pub(crate) desired: DesiredStamp, pub(crate) checkout: (u64, u64), pub(crate) swap_gen: u64, pub(crate) pages: (u64, u64), pub(crate) focus_gen: u64 }
/// Per-window steady-turn stamps stored in `StateSlots` (adds zero fields to `App`).
#[derive(Default)]
pub(crate) struct TurnStamp { enter: Cell<Option<(DesiredStamp, u64, u64, u64)>>, #[cfg(not(target_arch = "wasm32"))] pub(crate) shown: Cell<Option<ShownStamp>> }
pub(crate) static TURN_STAMP: opencode_kernel::Slot<TurnStamp> = opencode_kernel::Slot::new();

pub(crate) fn desired_stamp(s: &App) -> DesiredStamp {
    let slots = &s.kernel.slots;
    let settings_open = slots.untracked(&crate::settings::SETTINGS_SCREEN).is_open();
    let (settings_pages, runtime_ver) = if settings_open { ((slots.cell_id(&crate::settings::SETTINGS_PAGES), slots.version(&crate::settings::SETTINGS_PAGES)), version()) } else { ((0, 0), 0) };
    let rv = Tracked::untracked(&s.route);
    let draft_tabs = if matches!(rv, Route::Draft(_)) { (Tracked::id(&s.tabs), Tracked::version(&s.tabs)) } else { (0, 0) };
    let home = if matches!(rv, Route::Session { .. }) { (0, 0) } else { (slots.cell_id(&crate::projects::HOME_STATE), slots.version(&crate::projects::HOME_STATE)) };
    DesiredStamp { route: (Tracked::id(&s.route), Tracked::version(&s.route)), draft_tabs, home, settings_open, settings_pages, runtime_ver }
}

/// The server the window's page is on: Settings' own on its per-server pages, else a session's,
/// a draft tab's, else Home's.
pub fn desired(s: &App) -> ServerKey {
    // Settings' per-server pages work with Settings' own server while it's listed.
    if s.settings_open() {
        let sp = s.kernel.slots.get(&crate::settings::SETTINGS_PAGES);
        if sp.page.per_server() && with_runtime_listed(|l, _| l.iter().any(|e| e.key == sp.server.key)) { return sp.server.key.clone(); }
    }
    match &*s.route {
        Route::Session { server, .. } => server.clone(),
        Route::Draft(id) => s.tabs.iter().find(|t| t.id == *id).map_or_else(|| crate::projects::home::server(s), |t| t.server.clone()),
        Route::Home | Route::Automations => crate::projects::home::server(s),
    }
}

/// `App::turn_scope`: the turn starts checked out on the page's server.
pub fn enter(s: &mut App) {
    #[cfg(not(target_arch = "wasm32"))]
    let mut switched = None;
    if matches!(Tracked::untracked(&s.source), Source::Live { .. }) {
        let stamp = (desired_stamp(s), Tracked::id(s.checkout.tracked()), s.checkout.version(), swap_gen());
        if s.kernel.slots.get_or_default_untracked(&TURN_STAMP).enter.get() != Some(stamp) {
            let want = desired(s);
            if want != s.checkout.slot.active {
                peer::enter(s); snap::snap(s); peer::leave(s);
                swap_to(s, &want, true);
                s.kernel.slots.untracked(&TURN_STAMP).enter.set(None);
                #[cfg(not(target_arch = "wasm32"))]
                { switched = Some(want); }
            } else { s.kernel.slots.untracked(&TURN_STAMP).enter.set(Some(stamp)); }
        }
    }
    set_current(&s.checkout.slot.active);
    peer::enter(s);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(want) = switched && is_local_sidecar(&want) { crate::plugin_host::retry_sidecar_plugins_if_failed(s, &want); }
}

/// `App::turn_scope`: the turn ends; the copy goes back.
pub fn leave(s: &mut App) {
    #[cfg(not(target_arch = "wasm32"))]
    if !Tracked::untracked(&s.window).id.is_empty() { let _ = s.kernel.slots.get_or_default_untracked(&TURN_STAMP); }
    crate::windows::sync_shown(s);
    peer::leave(s);
}

/// The window works against `key` from now on, mid-turn (a tab or a session of another server
/// opens).
pub fn switch(s: &mut App, key: &ServerKey) {
    if *key == s.checkout.slot.active || !s.live() { return; }
    crate::plugin_host::dormant::bump_goal_epoch(s);
    s.pages.set_active(None); snap::snap(s); peer::leave(s);
    swap_to(s, key, true); set_current(key); peer::enter(s); crate::surfaces::split::on_server_switch(s);
    if matches!(&*s.source, Source::Live { requests: Some(_), .. }) { crate::subagents::jobs::list_all(s); }
    #[cfg(not(target_arch = "wasm32"))]
    if is_local_sidecar(key) { crate::plugin_host::retry_sidecar_plugins_if_failed(s, key); }
}

/// Restores the window's prior server checkout when `with_server_inner` exits or unwinds.
struct RestoreCheckout<'a> { s: &'a mut App, back: ServerKey, run_snap: bool }

impl Drop for RestoreCheckout<'_> {
    fn drop(&mut self) {
        if self.s.checkout.slot.active == self.back { return; }
        if self.run_snap && !std::thread::panicking() { snap::snap(self.s); }
        peer::leave(self.s);
        swap_to(self.s, &self.back, false);
        set_current(&self.back);
        peer::enter(self.s);
    }
}

/// Runs `f` checked out on `key`, then checks the window's own server out again. None when the
/// window has no half of `key`.
pub fn with_server<R>(s: &mut App, key: &ServerKey, f: impl FnOnce(&mut App) -> R) -> Option<R> {
    with_server_inner(s, key, true, f)
}

/// Like [`with_server`], skipping `snap::snap` on exit for read-only lookups and eviction sweeps
/// that never mutate tab/inbox snapshot inputs.
pub(crate) fn with_server_no_snap<R>(s: &mut App, key: &ServerKey, f: impl FnOnce(&mut App) -> R) -> Option<R> {
    with_server_inner(s, key, false, f)
}

fn with_server_inner<R>(s: &mut App, key: &ServerKey, run_snap: bool, f: impl FnOnce(&mut App) -> R) -> Option<R> {
    if *key == s.checkout.slot.active {
        let r = f(s);
        if run_snap { let _ = snap::prune_closed_snaps(s); }
        return Some(r);
    }
    if !s.checkout.slot.parked.iter().any(|(k, ..)| k == key) {
        if run_snap { let _ = snap::prune_closed_snaps(s); }
        return None;
    }
    let back = s.checkout.slot.active.clone();
    peer::leave(s);
    swap_to(s, key, false);
    set_current(key);
    peer::enter(s);
    let guard = RestoreCheckout { s, back, run_snap };
    let r = f(guard.s);
    drop(guard);
    Some(r)
}

/// Moves the window's fields to `key`'s half (made for it when the window has none), parking the
/// checked-out one. Nothing may be checked out of a peer. Permanent switches (`touch_old == true`)
/// park outgoing media/picker caches and bump `s.checkout.state` while preserving outgoing `Half`
/// and `ServerData` `Tracked` cell versions so cold per-session memos survive cross-server cycles.
/// Temporary `with_server` swaps (`touch_old == false`) mutate only `s.checkout.slot`.
fn swap_to(s: &mut App, key: &ServerKey, touch_old: bool) {
    let pos = s.checkout.slot.parked.iter().position(|(k, ..)| k == key);
    let created = pos.is_none();
    let (meta, mut half) = match pos {
        Some(at) => { let (_, meta, half) = s.checkout.slot.parked.remove(at); (meta, half) }
        None => new_half(s, key, true),
    };
    peer::stash(s);
    half.swap(s);
    if touch_old { half.park_outgoing(); }
    peer::unstash(s);
    let slot = &mut s.checkout.slot;
    let old_meta = std::mem::replace(&mut slot.meta, meta);
    let old = std::mem::replace(&mut slot.active, key.clone());
    match pos {
        Some(at) if at <= slot.parked.len() => slot.parked.insert(at, (old, old_meta, half)),
        _ => slot.parked.push((old, old_meta, half)),
    }
    SWAP_GEN.with(|g| g.set(g.get().wrapping_add(1)));
    if touch_old || created { s.checkout.touch(); }
}

/// A half for server `key`: connected to its listing, or, while it isn't listed (a tab's plugin
/// server still starting), offline until it is. `adopt`: it reads nothing of its own yet, so it
/// starts in the server's live copy, if there is one.
fn new_half(s: &mut App, key: &ServerKey, adopt: bool) -> (Meta, Half) {
    // A restored page's server may be listed before the window's first poll lists it.
    if !with_runtime_listed(|l, _| l.iter().any(|e| e.key == *key)) { sync(s); }
    let allow_send = matches!(*Tracked::untracked(&s.source), Source::Live { allow_send: true, .. });
    // A server that refused our credentials gets no connection until it takes them again.
    let (meta, server, is_listed) = with_runtime_listed(|l, own| match l.iter().find(|e| e.key == *key && !e.signed_out) {
        Some(l) => (Meta { listing: Listing::Listed(l.attempt), base: l.server.base.clone(), auth: l.server.auth_header().map(str::to_owned) }, l.server.clone().with_scope(key.as_str()), true),
        None if key.is_sidecar() => (Meta::default(), own.cloned().unwrap_or_else(|| Server::new(opencode_kit::client::DEFAULT_SERVER)).with_scope(key.as_str()), false),
        None => (Meta::default(), Server::new(&format!("http://{}.invalid", key.as_str().replace([':', '/'], "-"))).with_remote_files().with_scope(key.as_str()), false),
    });
    let phase = if is_listed { crate::launch::Phase::Waiting { beta_tabs: false, fallback_fixture: false } } else { crate::launch::Phase::Unlisted };
    s.launch.set_phase(key.as_str(), phase);
    crate::tick::ensure_wrapped_inbox_wake(s);
    let wake = s.launch.inbox_wake.clone().or_else(|| (*s.waker).clone());
    let store = Tracked::new(Box::new(peer(key).filter(|_| adopt).map(|p| peer::member(p, wake)).unwrap_or_default()));
    (meta, Half {
        source: Tracked::new(Source::Live { server, requests: None, writes: None, allow_send }),
        store, media: Tracked::default(), inbox: Tracked::default(), pages: Tracked::default(),
        opening: Tracked::default(), jobs: Default::default(), request_reads: Tracked::default(),
        used: Tracked::default(), closed: Tracked::default(), pickers: Tracked::default(), branches: Tracked::default(),
        new_worktree: Tracked::default(),
    })
}

#[inline]
pub(crate) fn parked_count(s: &App) -> usize { s.checkout.slot.parked.len() }
#[inline]
pub(crate) fn has_waiting_server(s: &App) -> bool {
    s.checkout.state_untracked().boot == Boot::Ready && Tracked::untracked(&s.launch).has_waiting()
}
fn is_server_waiting(s: &App, key: &ServerKey) -> bool {
    s.checkout.state_untracked().boot == Boot::Ready
        && Tracked::untracked(&s.launch).phase(key.as_str()).is_some_and(|p| matches!(p, crate::launch::Phase::Waiting { .. }))
}

fn start_waiting(s: &mut App, tx: &mut Tx) {
    crate::tick::ensure_wrapped_inbox_wake(s);
    s.open_outbox();
    crate::launch::start(s, tx);
}

static BG_SERVER_CURSOR: opencode_kernel::Slot<Cell<usize>> = opencode_kernel::Slot::new();

/// `poll`: the listing's changes reach the window's halves and a waiting active server starts.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let _ = snap::prune_closed_snaps(s);
    if !s.live() { return false; }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if super::sidecar::managed() {
            let pv = super::sidecar::published_version();
            if pv != RUNTIME.with_borrow(|r| r.sidecar_published) {
                RUNTIME.with_borrow_mut(|r| r.sidecar_published = pv);
                if let Some(actual) = super::sidecar::current() { set_sidecar(&actual); }
            }
        }
        super::sidecar::poll_notice(s, tx);
    }
    sync(s);
    if s.checkout.state_untracked().synced != version() && refit::refit(s) { s.checkout.state.synced = version(); }
    if is_server_waiting(s, &s.checkout.slot.active) { start_waiting(s, tx); }
    false
}

/// `poll_background`: runs after `tick.stream` (so the active server drains first) and polls
/// parked servers in persistent round-robin order within the shared frame stream-slice budget.
pub fn poll_background(s: &mut App, tx: &mut Tx) -> bool {
    if !s.live() { return false; }
    let mut changed = false;
    let parked_len = s.checkout.slot.parked.len();
    if parked_len == 0 {
        crate::tick::cancel_bg_servers_wake(s, tx);
    } else {
        let now = *s.clock;
        let throttled = crate::tick::can_throttle(s);
        let any_waiting = s.checkout.state_untracked().boot == Boot::Ready
            && Tracked::untracked(&s.launch).has_waiting();
        // Cadence-first skip: inside an active 100 ms Throttled/Dragging window or clean
        // Quiescent state with unchanged `parked_wake_seq` & `BgUiStamp`, skip probing parked
        // halves completely (zero per-frame O(n) scans).
        if !any_waiting && crate::tick::bg_servers_in_throttle_window(s, now, tx) {
            return s.sidebar_inbox.state_untracked().redraw;
        }
        let entry_wake_seq = crate::tick::parked_wake_seq(s);
        let now_ms = *s.now_ms;
        let now_inst = rune::time::Instant::now();
        let mut ready_mask = 0u64;
        let mut merged = if throttled { crate::tick::ParkedReadiness::Idle } else { crate::tick::ParkedReadiness::ReadyNow };
        if throttled {
            for (i, (k, _, half)) in s.checkout.slot.parked.iter().enumerate() {
                let r = if is_server_waiting(s, k) {
                    crate::tick::ParkedReadiness::ReadyNow
                } else {
                    half.parked_readiness(s, k, now, now_ms, now_inst)
                };
                if r.is_ready() && i < 64 { ready_mask |= 1u64 << i; }
                merged = merged.merge(r);
            }
        }
        let cert_wake_seq = if crate::tick::parked_wake_seq(s) == entry_wake_seq { entry_wake_seq } else { entry_wake_seq.wrapping_sub(1) };
        let poll_bg = crate::tick::should_poll_bg_servers(s, now, now_inst, merged, cert_wake_seq, tx);
        if poll_bg || any_waiting {
            let start = s.kernel.slots.get_or_default_untracked(&BG_SERVER_CURSOR).get() % parked_len;
            let mut next_cursor = start;
            for offset in 0..parked_len {
                let i = (start + offset) % parked_len;
                let (waiting, needs_bg) = {
                    let Some((k, _, half)) = s.checkout.slot.parked.get(i) else { break };
                    let waiting = is_server_waiting(s, k);
                    let ready = !throttled || waiting
                        || if i < 64 { (ready_mask & (1u64 << i)) != 0 } else { half.parked_readiness(s, k, now, now_ms, now_inst).is_ready() };
                    (waiting, ((poll_bg && ready) || waiting) && *k != s.checkout.slot.active)
                };
                if !waiting && !needs_bg { continue; }
                let Some(key) = s.checkout.slot.parked.get(i).map(|(k, ..)| k.clone()) else { break };
                if waiting { with_server(s, &key, |s| start_waiting(s, tx)); }
                if needs_bg && key != s.checkout.slot.active {
                    let had_budget = !crate::incoming::stream_slice_exhausted(s);
                    changed |= with_server_inner(s, &key, false, |s| background(s, &key, tx)).unwrap_or(false);
                    if had_budget { next_cursor = (i + 1) % parked_len; }
                }
            }
            s.kernel.slots.get_or_default_untracked(&BG_SERVER_CURSOR).set(next_cursor);
            if poll_bg { crate::tick::rearm_parked_stops(s, tx); }
        }
    }
    changed || s.sidebar_inbox.state_untracked().redraw
}

/// A server the window isn't checked out on: runs every system marked `.per_server(...)` in the
/// global resolved schedule order, and snapshots only when tracked inputs changed or no snapshot
/// exists yet. True when its tabs' marks, titles, or inbox branches changed.
fn background(s: &mut App, key: &ServerKey, tx: &mut Tx) -> bool {
    let before_tab = snap::tab_stamp(s);
    let before_inbox = (snap::cell(s.sidebar_inbox.state_tracked()), snap::cell(&s.sidebar_inbox.branches));
    let scheduler = s.kernel.scheduler.clone();
    // `servers.background` already runs under the `POLL_BG_SERVERS` umbrella span in `tick::poll`.
    let redraw = match crate::shell::perf::active_span_handle(s) {
        Some(spans) => scheduler.run_per_server_timed(s, *s.clock, tx, &mut |_, name, s, now, tx, run| {
            let t0 = rune::time::now();
            let r = run(s, now, tx);
            spans.record_system_sample(name, t0.elapsed());
            r
        }),
        None => scheduler.run_per_server(s, *s.clock, tx),
    };
    snap::snap_background(s, key, before_tab, before_inbox) || redraw
}
