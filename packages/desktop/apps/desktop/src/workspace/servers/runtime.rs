//! Every server the app knows, live at once, as OpenCode Desktop keeps them
//! (`packages/app/src/runtime/server/machine.ts`, `runtime.tsx:62-138`): the app's own server
//! (`"sidecar"`), the servers added by address (`servers.json`) and plugins' ready servers, each
//! listed with a controller ([`opencode_kit::servers::controllers`]) and its one shared copy of
//! the session data and event stream ([`SharedServerPeer`]), shared while listed and torn down when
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
use rustc_hash::FxHashMap;

mod refit;

pub(super) use self::refit::{bind_host, leave_all_host, moved_host};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use super::adapter::{all_cache_refs, live_server_for_key, same_cache_refs, visit_parked_stores};
pub(crate) use super::adapter::{
    runtime_drop_peer as drop_peer, runtime_keep_peer as keep_peer, runtime_peer as peer,
    with_parked_browser_rpc_data, with_parked_session_data, with_server_no_snap,
};
pub use super::adapter::{
    runtime_active as active, runtime_bind as bind, runtime_desired as desired,
    runtime_enter as enter, runtime_leave as leave, runtime_leave_all as leave_all,
    runtime_list_saved as list_saved,
    runtime_moved as moved, runtime_poll as poll, runtime_poll_background as poll_background,
    runtime_switch as switch, with_server,
};
use super::half::{Listing, Meta};
pub use super::half::{Boot, Checkout, Half, InboxRx};
use super::host::{Readiness, RouteKind, ServerRuntimeHost, SharedServerPeer};
use super::snap;
pub(crate) use super::snap::{LinkStatusKind, active_link_status_kind, active_server_semantic_stamp, servers_semantic_digest, snaps_digest};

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
    /// Each listed server's copy and stream while at least one window remains a member. Keyed by
    /// app-owned server keys, so Fx.
    peers: FxHashMap<ServerKey, Rc<dyn SharedServerPeer>>,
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
fn strip_scheme(url: &str) -> String {
    if let Some(hex) = url.strip_prefix("p2p://") {
        return format!("p2p · {}", hex.get(..8).unwrap_or(hex));
    }
    url.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_owned()
}

/// Above this length, exact `ServerKey` scans switch to a SipHash `HashMap`/`HashSet`.
const INDEX_THRESHOLD: usize = 8;

/// First-occurrence SipHash index for exact `ServerKey` lookups (never `FxHash` on user/plugin keys).
fn key_index<T>(items: &[T], key_of: impl Fn(&T) -> ServerKey) -> HashMap<ServerKey, usize> {
    let mut index = HashMap::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        index.entry(key_of(item)).or_insert(idx);
    }
    index
}

fn sort_listed(listed: &mut [Listed], inputs: &[(ServerConn, String)]) {
    if listed.len() <= 1 {
        return;
    }
    if inputs.len() > INDEX_THRESHOLD {
        let order = key_index(inputs, |(c, _)| c.key());
        listed.sort_by_key(|l| order.get(&l.key).copied());
        return;
    }
    let order: Vec<ServerKey> = inputs.iter().map(|(c, _)| c.key()).collect();
    listed.sort_by_key(|l| order.iter().position(|k| *k == l.key));
}

/// The server the running turn works against.
pub fn current() -> ServerKey { CURRENT.with_borrow(Clone::clone) }

fn set_current(key: &ServerKey) {
    CURRENT.with_borrow_mut(|c| { if c != key { *c = key.clone(); } });
    opencode_kit::project::set_project_scope(key.as_str());
}

/// Seeds the local sidecar endpoint for a `--scene` without marking the runtime live.
pub(super) fn seed_sidecar_for_story(url: &str) {
    RUNTIME.with_borrow_mut(|r| {
        r.sidecar = Some(Server::new(url).with_scope(ServerKey::SIDECAR));
        r.sidecar_gen = r.sidecar_gen.wrapping_add(1);
        r.registry_stamp = None;
    });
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

/// Whether `key` is a WSL server on this Windows machine, whose `localhost` WSL forwards here.
pub fn is_host_wsl(key: &str) -> bool {
    cfg!(target_os = "windows") && key.starts_with("wsl:")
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
    { (super::adapter::server_env().sidecar_published_version)().is_some_and(|pv| pv != RUNTIME.with_borrow(|r| r.sidecar_published)) }
    #[cfg(target_arch = "wasm32")]
    { false }
}
#[inline]
fn same_peer_ptr(a: &Rc<dyn SharedServerPeer>, b: &Rc<dyn SharedServerPeer>) -> bool {
    std::ptr::addr_eq(Rc::as_ptr(a).cast::<()>(), Rc::as_ptr(b).cast::<()>())
}

impl Runtime {
    fn peer_ref(&self, key: &ServerKey) -> Option<&Rc<dyn SharedServerPeer>> {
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
pub(super) fn peer_host(key: &ServerKey) -> Option<Rc<dyn SharedServerPeer>> { RUNTIME.with_borrow(|r| r.peer_ref(key).cloned()) }

/// Visits user message ids held by every parked server half's `Pages` cache and local transcripts.
pub(crate) fn visit_parked_user_message_ids(host: &dyn ServerRuntimeHost, visit: &mut impl FnMut(&str)) {
    let checkout = host.checkout();
    let _ = &*checkout.state;
    for (_, _, h) in &checkout.slot.parked {
        h.data.visit_user_message_ids(visit);
    }
}

/// Canonical outbox URL base on `wasm32` (`canonical_endpoint_url`, falling back to trimming
/// trailing `/`); trims trailing `/` on native where endpoints are not case/port-aliased.
pub(crate) fn canonical_outbox_base(url: &str) -> String {
    #[cfg(target_arch = "wasm32")]
    if let Some(ca) = super::registry::canonical_endpoint_url(url) {
        return ca;
    }
    url.trim_end_matches('/').to_owned()
}

/// Canonical outbox key for `key`, plus the canonical base URL (`Some`) strictly when it resolves
/// to `"sidecar"` (used for the `"sidecar:<base>"` suffix and settlement markers). Non-sidecar
/// HTTP connections stay on `key.as_str().trim_end_matches('/')` so distinct-auth aliases remain
/// isolated and retain their pre-upgrade keys.
pub(crate) fn canonical_outbox_endpoint(key: &ServerKey, fallback_base: &str) -> (ServerKey, Option<String>) {
    #[cfg(not(target_arch = "wasm32"))]
    { (key.clone(), key.is_sidecar().then(|| canonical_outbox_base(fallback_base))) }
    #[cfg(target_arch = "wasm32")]
    RUNTIME.with_borrow(|r| {
        let canon = r.canonical_peer_key(key);
        if canon.is_sidecar() {
            let url = r.listed.iter().find(|l| l.key.is_sidecar()).map(|l| l.server.base.as_str())
                .or_else(|| r.sidecar.as_ref().map(|s| s.base.as_str()))
                .unwrap_or(fallback_base);
            return (canon.clone(), Some(canonical_outbox_base(url)));
        }
        let resolved = r.listed.iter().find(|l| l.key == *canon)
            .and_then(|t| r.listed.iter().find(|o| super::registry::same_server_endpoint(&o.server, &t.server)))
            .map_or_else(|| canon.clone(), |o| o.key.clone());
        (resolved, None)
    })
}

/// Collects trimmed URLs of saved `servers.json` entries targeting `server`'s endpoint with
/// identical `auth_header()` credentials, plus whether any entry targets it with different auth.
pub(crate) fn same_auth_saved_urls(server: &Server) -> (Vec<String>, bool) {
    let mut urls = Vec::new();
    let mut conflict = false;
    let _ = super::any(|entry| {
        if !same_endpoint_base(&entry.url, &server.base) { return false; }
        let resolved = match entry.password.as_deref().filter(|p| !p.is_empty()) {
            Some(pw) => Server::anonymous(&entry.url).with_basic_auth(entry.username.as_deref(), pw),
            None => Server::anonymous(&entry.url),
        };
        if resolved.auth_header() != server.auth_header() {
            conflict = true;
        } else {
            let clean = entry.url.trim_end_matches('/');
            if !clean.is_empty() && !urls.iter().any(|u| u == clean) { urls.push(clean.to_owned()); }
        }
        false
    });
    (urls, conflict)
}

/// Whether `a` and `b` resolve to the same shared peer (alias-aware on `wasm32`).
pub(crate) fn same_peer_key(a: &ServerKey, b: &ServerKey) -> bool {
    if a == b { return true; }
    #[cfg(not(target_arch = "wasm32"))]
    { false }
    #[cfg(target_arch = "wasm32")]
    RUNTIME.with_borrow(|r| {
        r.canonical_peer_key(a) == r.canonical_peer_key(b)
            || matches!((r.peer_ref(a), r.peer_ref(b)), (Some(pa), Some(pb)) if same_peer_ptr(pa, pb))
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
            if k == r.canonical_peer_key(active) || active_peer.is_some_and(|ap| same_peer_ptr(ap, peer)) { continue; }
            #[cfg(not(target_arch = "wasm32"))]
            if k == active { continue; }
            peer.visit_user_message_ids(visit);
        }
    });
}

/// A window started `key`'s copy and stream: shared while `key` is listed and has members.
pub(super) fn keep_peer_host(key: &ServerKey, peer: Rc<dyn SharedServerPeer>) {
    RUNTIME.with_borrow_mut(|r| {
        if !r.listed.iter().any(|l| l.key == *key) { return; }
        #[cfg(target_arch = "wasm32")]
        let store_key = r.canonical_peer_key(key).clone();
        #[cfg(not(target_arch = "wasm32"))]
        let store_key = key.clone();
        r.peers.insert(store_key, peer);
    });
}

/// Drops `peer` when its last member window leaves, matching by pointer identity so a stale peer
/// never evicts a replacement peer and `wasm32` alias keys always match.
pub(super) fn drop_peer_host(peer: &Rc<dyn SharedServerPeer>) {
    RUNTIME.with_borrow_mut(|r| r.peers.retain(|_, p| !same_peer_ptr(p, peer)));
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
fn sync(host: &dyn ServerRuntimeHost) {
    let srv_ver = super::version();
    let src_ver = (super::adapter::server_env().server_sources_version)();
    let local_ver = super::local_server_version();
    let Some((reg_stamp, own)) = RUNTIME.with_borrow(|r| {
        let stamp = (srv_ver, src_ver, r.sidecar_gen, local_ver);
        (r.live && r.registry_stamp != Some(stamp)).then(|| (stamp, r.sidecar.clone()))
    }) else {
        return;
    };
    // The servers with an endpoint: a plugin's server that isn't ready has nothing to connect to.
    let inputs: Vec<(ServerConn, String)> = super::registry::list_host(host).into_iter().filter(|e| e.conn.http().is_some()).map(|e| (e.conn, e.name)).collect();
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
        let listed_idx = (r.listed.len() > INDEX_THRESHOLD && inputs.len() > 1)
            .then(|| key_index(&r.listed, |l| l.key.clone()));
        for (conn, name) in &inputs {
            let key = conn.key();
            let pos = match &listed_idx {
                Some(map) => map.get(&key).copied(),
                None => r.listed.iter().position(|l| l.key == key),
            };
            let Some(l) = pos.and_then(|idx| r.listed.get_mut(idx)) else { continue };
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
    let mut input_idx: Option<HashMap<ServerKey, usize>> = None;
    let mut creates = 0usize;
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
                creates = creates.saturating_add(1);
                let pos = if r.inputs.len() > INDEX_THRESHOLD && creates > 1 {
                    input_idx.get_or_insert_with(|| key_index(&r.inputs, |(c, _)| c.key())).get(&key).copied()
                } else {
                    r.inputs.iter().position(|(c, _)| c.key() == key)
                };
                let name = pos.and_then(|idx| r.inputs.get(idx)).map(|(_, n)| n.clone()).unwrap_or_default();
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
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(p2p) = super::p2p_identity::client_server(conn) {
        return p2p.with_scope(key.as_str()).with_remote_files();
    }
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
pub(super) fn active_host(host: &dyn ServerRuntimeHost) -> &ServerKey {
    let checkout = host.checkout();
    let _ = &*checkout.state;
    &checkout.slot.active
}

/// Resolves the canonical [`ServerKey`] owning session `sid`: open tab, active route, active
/// store, then parked stores and cached `known` snapshots for listed or tabbed servers only.
#[cfg(not(target_arch = "wasm32"))]
pub fn server_for_session(host: &dyn ServerRuntimeHost, sid: &str) -> Option<ServerKey> {
    if let Some(key) = host.active_or_tab_session_server(sid) { return Some(key); }
    let checkout = host.checkout();
    let _ = &*checkout.state;
    let alive = |k: &ServerKey| with_runtime_listed(|l, _| l.iter().any(|e| e.key == *k)) || host.has_tab_on_server(k);
    if let Some((k, ..)) = checkout.slot.parked.iter().find(|(k, _, h)| h.data.has_session(sid) && alive(k)) {
        return Some(k.clone());
    }
    checkout.state.snaps.iter().find_map(|(k, m)| (m.get(sid).is_some_and(|sn| sn.known) && alive(k)).then(|| k.clone()))
}

/// Alias for [`server_for_session`] kept for internal callers.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn session_server_key(host: &dyn ServerRuntimeHost, sid: &str) -> Option<ServerKey> { server_for_session(host, sid) }

/// Unique [`ServerKey`] owning `sid` across active, parked, and cached `known` sessions (`same_peer_key`), or `None` if absent/ambiguous.
pub(crate) fn unique_session_server_key(host: &dyn ServerRuntimeHost, sid: &str) -> Option<ServerKey> {
    let mut found = None::<ServerKey>;
    let mut seen = |k: &ServerKey| match &found { None => { found = Some(k.clone()); true } Some(p) => same_peer_key(p, k) };
    let alive = |k: &ServerKey| with_runtime_listed(|l, _| l.iter().any(|e| e.key == *k)) || host.has_tab_on_server_untracked(k);
    let checkout = host.checkout();
    if host.has_session_untracked(sid) && !seen(&checkout.slot.active) { return None; }
    if checkout.slot.parked.iter().any(|(k, _, h)| h.data.has_session_untracked(sid) && alive(k) && !seen(k)) { return None; }
    if Tracked::untracked(&checkout.state).snaps.iter().any(|(k, m)| m.get(sid).is_some_and(|sn| sn.known) && alive(k) && !seen(k)) { return None; }
    found
}

/// Exact copyable stamp of every input read by [`desired`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DesiredStamp { pub(crate) route: (u64, u64), pub(crate) draft_tabs: (u64, u64), pub(crate) home: (u64, u64), pub(crate) settings_open: bool, pub(crate) settings_pages: (u64, u64), pub(crate) runtime_ver: u64 }
/// Exact copyable stamp of every input read by `windows::sync_shown`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ShownStamp { pub(crate) window: (u64, u64), pub(crate) tabs: (u64, u64), pub(crate) desired: DesiredStamp, pub(crate) checkout: (u64, u64), pub(crate) swap_gen: u64, pub(crate) pages: (u64, u64), pub(crate) fork: (u64, u64), pub(crate) focus_gen: u64 }
/// Per-window steady-turn stamps stored in `StateSlots` (adds zero fields to `App`).
#[derive(Default)]
pub(crate) struct TurnStamp { enter: Cell<Option<(DesiredStamp, u64, u64, u64)>>, #[cfg(not(target_arch = "wasm32"))] pub(crate) shown: Cell<Option<ShownStamp>> }
pub(crate) static TURN_STAMP: opencode_kernel::Slot<TurnStamp> = opencode_kernel::Slot::new();

pub(crate) fn desired_stamp(host: &dyn ServerRuntimeHost) -> DesiredStamp {
    let settings_open = host.settings_open_untracked();
    let (settings_pages, runtime_ver) = if settings_open { (host.settings_pages_cell(), version()) } else { ((0, 0), 0) };
    let (route, kind) = host.route_stamp_untracked();
    let draft_tabs = if kind == RouteKind::Draft { host.tabs_cell() } else { (0, 0) };
    let home = if kind == RouteKind::Session { (0, 0) } else { host.home_state_cell() };
    DesiredStamp { route, draft_tabs, home, settings_open, settings_pages, runtime_ver }
}

/// The server the window's page is on: Settings' own on its per-server pages, else a session's,
/// a draft tab's, else Home's.
pub(super) fn desired_host(host: &dyn ServerRuntimeHost) -> ServerKey {
    // Settings' per-server pages work with Settings' own server while it's listed.
    if let Some(key) = host.settings_per_server_key() && with_runtime_listed(|l, _| l.iter().any(|e| e.key == key)) {
        return key;
    }
    host.route_desired_server()
}

/// `App::turn_scope`: the turn starts checked out on the page's server.
pub(super) fn enter_host(host: &mut dyn ServerRuntimeHost) {
    let mut switched = None;
    if host.is_live_untracked() {
        let stamp = {
            let h: &dyn ServerRuntimeHost = &*host;
            let co = h.checkout();
            (desired_stamp(h), Tracked::id(co.tracked()), co.version(), swap_gen())
        };
        if host.turn_stamp_slot_mut().enter.get() != Some(stamp) {
            let want = desired_host(host);
            if want != host.checkout().slot.active {
                host.peer_enter(); snap::snap(host); host.peer_leave();
                swap_to(host, &want, true);
                host.turn_stamp_slot().enter.set(None);
                switched = Some(want);
            } else { host.turn_stamp_slot().enter.set(Some(stamp)); }
        }
    }
    set_current(&host.checkout().slot.active);
    host.peer_enter();
    if let Some(want) = switched { host.retry_sidecar_plugins_if_failed(&want); }
}

/// `App::turn_scope`: the turn ends; the copy goes back.
pub(super) fn leave_host(host: &mut dyn ServerRuntimeHost) {
    #[cfg(not(target_arch = "wasm32"))]
    if host.has_window_id_untracked() { let _ = host.turn_stamp_slot_mut(); }
    host.sync_shown();
    host.peer_leave();
}

/// The window works against `key` from now on, mid-turn (a tab or a session of another server
/// opens).
pub(super) fn switch_host(host: &mut dyn ServerRuntimeHost, key: &ServerKey) {
    if *key == host.checkout().slot.active || !host.is_live() { return; }
    host.prepare_server_switch(); snap::snap(host); host.peer_leave();
    swap_to(host, key, true); set_current(key); host.peer_enter(); host.finish_server_switch();
    host.retry_sidecar_plugins_if_failed(key);
}

/// Temporarily checks out `key` for `with_server`, returning the prior active key to restore.
pub(super) fn begin_temp_checkout(host: &mut dyn ServerRuntimeHost, key: &ServerKey) -> ServerKey {
    let back = host.checkout().slot.active.clone();
    host.peer_leave(); swap_to(host, key, false); set_current(key); host.peer_enter();
    back
}

/// Restores `back` when `with_server` exits or unwinds, snapping unless suppressed or panicking.
pub(super) fn end_temp_checkout(host: &mut dyn ServerRuntimeHost, back: &ServerKey, run_snap: bool) {
    if host.checkout().slot.active == *back { return; }
    if run_snap && !std::thread::panicking() { snap::snap(host); }
    host.peer_leave(); swap_to(host, back, false); set_current(back); host.peer_enter();
}

/// Moves the window's fields to `key`'s half (made for it when the window has none), parking the
/// checked-out one. Nothing may be checked out of a peer. Permanent switches (`touch_old == true`)
/// park outgoing media/picker caches and bump `checkout.state` while preserving outgoing `Half`
/// and `ServerData` `Tracked` cell versions so cold per-session memos survive cross-server cycles.
/// Temporary `with_server` swaps (`touch_old == false`) mutate only `checkout.slot`.
fn swap_to(host: &mut dyn ServerRuntimeHost, key: &ServerKey, touch_old: bool) {
    let pos = host.checkout().slot.parked.iter().position(|(k, ..)| k == key);
    let created = pos.is_none();
    let (meta, mut half) = match pos {
        Some(at) => { let (_, meta, half) = host.checkout_mut().slot.parked.remove(at); (meta, half) }
        None => new_half(host, key, true),
    };
    host.peer_stash();
    half.swap(host);
    if touch_old { half.park_outgoing(); }
    host.peer_unstash();
    let slot = &mut host.checkout_mut().slot;
    let old_meta = std::mem::replace(&mut slot.meta, meta);
    let old = std::mem::replace(&mut slot.active, key.clone());
    match pos {
        Some(at) if at <= slot.parked.len() => slot.parked.insert(at, (old, old_meta, half)),
        _ => slot.parked.push((old, old_meta, half)),
    }
    SWAP_GEN.with(|g| g.set(g.get().wrapping_add(1)));
    if touch_old || created { host.checkout().touch(); }
}

/// A half for server `key`: connected to its listing, or, while it isn't listed (a tab's plugin
/// server still starting), offline until it is. `adopt`: it reads nothing of its own yet, so it
/// starts in the server's live copy, if there is one.
fn new_half(host: &mut dyn ServerRuntimeHost, key: &ServerKey, adopt: bool) -> (Meta, Half) {
    // A restored page's server may be listed before the window's first poll lists it.
    if !with_runtime_listed(|l, _| l.iter().any(|e| e.key == *key)) { sync(host); }
    let allow_send = host.allow_send_untracked();
    // A server that refused our credentials gets no connection until it takes them again.
    let (meta, server, is_listed) = with_runtime_listed(|l, own| match l.iter().find(|e| e.key == *key && !e.signed_out) {
        Some(l) => (Meta { listing: Listing::Listed(l.attempt), base: l.server.base.clone(), auth: l.server.auth_header().map(str::to_owned) }, l.server.clone().with_scope(key.as_str()), true),
        None if key.is_sidecar() => (Meta::default(), own.cloned().unwrap_or_else(|| Server::new(opencode_kit::client::DEFAULT_SERVER)).with_scope(key.as_str()), false),
        None => (Meta::default(), Server::new(&format!("http://{}.invalid", key.as_str().replace([':', '/'], "-"))).with_remote_files().with_scope(key.as_str()), false),
    });
    let adopted = peer_host(key).filter(|_| adopt);
    (meta, host.build_new_half(key, server, allow_send, is_listed, adopted))
}

#[inline]
pub(crate) fn parked_count(host: &dyn ServerRuntimeHost) -> usize { host.checkout().slot.parked.len() }
#[inline]
pub(crate) fn has_waiting_server(host: &dyn ServerRuntimeHost) -> bool {
    host.checkout().state_untracked().boot == Boot::Ready && host.launch_has_waiting_untracked()
}
fn is_server_waiting(host: &dyn ServerRuntimeHost, key: &ServerKey) -> bool {
    host.checkout().state_untracked().boot == Boot::Ready && host.launch_is_waiting_untracked(key.as_str())
}

pub(super) static BG_SERVER_CURSOR: opencode_kernel::Slot<Cell<usize>> = opencode_kernel::Slot::new();

/// Before a window's first frame: it gets its half of every other listed server, with what each
/// last listed, so the frame groups their tabs and sessions as it will once they answer. They
/// connect from the window's first poll (`Boot::Ready`).
pub(super) fn list_saved_host(host: &mut dyn ServerRuntimeHost) {
    if !host.is_live() { return; }
    sync(host);
    if refit::refit(host) { host.checkout_mut().state.synced = version(); }
}

/// `poll`: the listing's changes reach the window's halves and a waiting active server starts.
pub(super) fn poll_host(host: &mut dyn ServerRuntimeHost, tx: &mut Tx) -> bool {
    let _ = snap::prune_closed_snaps(host);
    if !host.is_live() { return false; }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let env = super::adapter::server_env();
        if let Some(pv) = (env.sidecar_published_version)() && pv != RUNTIME.with_borrow(|r| r.sidecar_published) {
            RUNTIME.with_borrow_mut(|r| r.sidecar_published = pv);
            if let Some(actual) = (env.sidecar_current)() { set_sidecar(&actual); }
        }
        host.poll_sidecar_notice(tx);
    }
    sync(host);
    if host.checkout().state_untracked().synced != version() && refit::refit(host) { host.checkout_mut().state.synced = version(); }
    let active_waiting = { let h: &dyn ServerRuntimeHost = &*host; is_server_waiting(h, &h.checkout().slot.active) };
    if active_waiting { host.start_waiting_server(tx); }
    false
}

/// `poll_background`: runs after `tick.stream` (so the active server drains first) and polls
/// parked servers in persistent round-robin order within the shared frame stream-slice budget.
pub(super) fn poll_background_host(host: &mut dyn ServerRuntimeHost, tx: &mut Tx) -> bool {
    if !host.is_live() { return false; }
    let mut changed = false;
    let parked_len = host.checkout().slot.parked.len();
    if parked_len == 0 {
        host.cancel_bg_servers_wake(tx);
    } else {
        let (now, throttled, any_waiting) = (host.clock(), host.can_throttle(), has_waiting_server(host));
        // Cadence-first skip: inside an active 100 ms Throttled/Dragging window or clean
        // Quiescent state with unchanged `parked_wake_seq` & `BgUiStamp`, skip probing parked
        // halves completely (zero per-frame O(n) scans).
        if !any_waiting && host.bg_servers_in_throttle_window(now, tx) {
            return host.sidebar_inbox_redraw_untracked();
        }
        let (entry_wake_seq, now_ms, now_inst) = (host.parked_wake_seq(), host.now_ms(), rune::time::Instant::now());
        let (mut ready_mask, mut merged) = (0u64, if throttled { Readiness::Idle } else { Readiness::ReadyNow });
        if throttled {
            let h: &dyn ServerRuntimeHost = &*host;
            for (i, (k, _, half)) in h.checkout().slot.parked.iter().enumerate() {
                let r = if is_server_waiting(h, k) { Readiness::ReadyNow } else { h.parked_half_readiness(half, k, now, now_ms, now_inst) };
                if r.is_ready() && i < 64 { ready_mask |= 1u64 << i; }
                merged = merged.merge(r);
            }
        }
        let cert_wake_seq = if host.parked_wake_seq() == entry_wake_seq { entry_wake_seq } else { entry_wake_seq.wrapping_sub(1) };
        let poll_bg = host.should_poll_bg_servers(now, now_inst, merged, cert_wake_seq, tx);
        if poll_bg || any_waiting {
            let start = host.bg_server_cursor_slot().get() % parked_len;
            let mut next_cursor = start;
            for offset in 0..parked_len {
                let i = (start + offset) % parked_len;
                let (waiting, needs_bg) = {
                    let h: &dyn ServerRuntimeHost = &*host;
                    let co = h.checkout();
                    let Some((k, _, half)) = co.slot.parked.get(i) else { break };
                    let waiting = is_server_waiting(h, k);
                    let ready = !throttled || waiting
                        || if i < 64 { (ready_mask & (1u64 << i)) != 0 } else { h.parked_half_readiness(half, k, now, now_ms, now_inst).is_ready() };
                    (waiting, ((poll_bg && ready) || waiting) && *k != co.slot.active)
                };
                if !waiting && !needs_bg { continue; }
                let Some(key) = host.checkout().slot.parked.get(i).map(|(k, ..)| k.clone()) else { break };
                if waiting { host.start_waiting_on_server(&key, tx); }
                if needs_bg && key != host.checkout().slot.active {
                    let had_budget = !host.stream_slice_exhausted();
                    changed |= host.poll_background_on_server(&key, tx);
                    if had_budget { next_cursor = (i + 1) % parked_len; }
                }
            }
            host.bg_server_cursor_slot().set(next_cursor);
            if poll_bg { host.rearm_parked_stops(tx); }
        }
    }
    changed || host.sidebar_inbox_redraw_untracked()
}

/// A server the window isn't checked out on: runs every system marked `.per_server(...)` in the
/// global resolved schedule order, and snapshots only when tracked inputs changed or no snapshot
/// exists yet. True when its tabs' marks, titles, or inbox branches changed.
pub(super) fn background(host: &mut dyn ServerRuntimeHost, key: &ServerKey, tx: &mut Tx) -> bool {
    let before_tab = snap::tab_stamp(host);
    let before_inbox = host.sidebar_inbox_cells();
    let redraw = host.run_per_server_systems(tx);
    snap::snap_background(host, key, before_tab, before_inbox) || redraw
}
