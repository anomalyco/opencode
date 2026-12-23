//! Per-window registration sync: the routed-state stamp that decides when a window republishes
//! its folders, open roots, and known parents to the shared [`super::RuneMcpHub`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::client::{DEFAULT_SERVER, Server};
use opencode_kit::path;
use opencode_kit::servers::ServerKey;

use super::router::close_later;
use super::{McpRoute, McpTab, ParkedServers, RuneMcpHost, WindowEntry, clean_dir, folder_key, parents, tools};

/// Explicit window-registration sync state machine (`Absent <-> Published`).
#[derive(Clone, Copy, Default)]
pub(super) enum Registration { #[default] Absent, Published { routing: u64, sessions: (u64, u64) } }

enum Publish { Keep, CheckParents, Remove, Update }

impl Registration {
    fn step(&mut self, next: Option<(u64, (u64, u64))>) -> Publish {
        match (*self, next) {
            (Self::Absent, None) => Publish::Keep,
            (Self::Published { routing: wr, sessions: ws }, Some((nr, ns))) if wr == nr && ws == ns => Publish::Keep,
            (Self::Published { routing: wr, .. }, Some((nr, ns))) if wr == nr => {
                *self = Self::Published { routing: nr, sessions: ns };
                Publish::CheckParents
            }
            (_, None) => { *self = Self::Absent; Publish::Remove }
            (_, Some((routing, sessions))) => { *self = Self::Published { routing, sessions }; Publish::Update }
        }
    }
}

pub(super) fn is_mcp_active_for_endpoint(host: &dyn RuneMcpHost, endpoint: &super::EndpointKey) -> bool {
    mcp_active(host).is_some_and(|server| server.endpoint_key() == *endpoint)
}

fn mcp_active(host: &dyn RuneMcpHost) -> Option<&Server> {
    if host.is_launch_waiting() || host.is_stage() {
        return None;
    }
    let (server, allow_send) = host.live_server()?;
    if host.rune_mcp().force_enabled {
        return Some(server);
    }
    // Headless `--client-mcp` is strictly for local mock servers, never the default `:4096` server.
    if host.is_headless() {
        return (host.client_mcp_flag() && server.base != DEFAULT_SERVER).then_some(server);
    }
    allow_send.then_some(server)
}

/// Stack-allocated order-independent deduplicated `u64` digest builder (spills to `HashSet` > 16).
struct DigestSet { inline: [u64; 16], len: usize, spill: Option<HashSet<u64>> }

impl DigestSet {
    const fn new() -> Self { Self { inline: [0; 16], len: 0, spill: None } }
    fn insert(&mut self, v: u64) {
        if let Some(set) = &mut self.spill { set.insert(v); return; }
        if self.inline[..self.len].contains(&v) { return; }
        if self.len < self.inline.len() { self.inline[self.len] = v; self.len += 1; return; }
        let mut set = HashSet::with_capacity(32);
        set.extend(self.inline.iter().copied());
        set.insert(v);
        self.spill = Some(set);
    }
    fn digest(&self) -> (u64, u64, usize) {
        match &self.spill {
            Some(set) => { let (x, s) = fold_digest(set.iter().copied()); (x, s, set.len()) }
            None => { let (x, s) = fold_digest(self.inline[..self.len].iter().copied()); (x, s, self.len) }
        }
    }
}

#[inline]
fn fold_digest(it: impl Iterator<Item = u64>) -> (u64, u64) {
    it.fold((0u64, 0u64), |(x, s), v| (x ^ v, s.wrapping_add(v)))
}

#[inline]
fn hash_val<T: Hash>(v: T) -> u64 { let mut h = DefaultHasher::new(); v.hash(&mut h); h.finish() }

fn hash_clean_folder_key(raw: &str) -> Option<u64> {
    let d = path::trim(raw.trim());
    if d.is_empty() { return None; }
    if !path::windows(d) { return Some(hash_val(d.as_bytes())); }
    if d.is_ascii() && d.len() <= 256 {
        let mut buf = [0u8; 256];
        for (dst, &b) in buf.iter_mut().zip(d.as_bytes()) {
            *dst = if b == b'\\' { b'/' } else { b.to_ascii_lowercase() };
        }
        return Some(hash_val(&buf[..d.len()]));
    }
    Some(hash_val(folder_key(d).as_bytes()))
}

/// Hashes effective routed state (`active_folders`, `parked_busy`, `open_roots`, `keep_servers`,
/// and `routed_exact`/`routed_root`) instead of raw per-tab `t.busy`, so a background tab in an
/// already-attached folder starting/finishing never triggers `Publish::Update`. Folders are hashed
/// by normalized `folder_key` (so Windows casing/separator variants keep the existing display path
/// on the shared `ClientMcp` connection, matching `reconcile_locked`'s normalized key dedup).
fn routing_stamp(host: &dyn RuneMcpHost, server: &Server, tabs: &[McpTab<'_>]) -> u64 {
    let active = host.active_server();
    let (mut active_folders, mut parked_busy, mut parked_open_roots, mut open_roots, mut keep_servers) =
        (DigestSet::new(), DigestSet::new(), DigestSet::new(), DigestSet::new(), DigestSet::new());
    keep_servers.insert(hash_val(active));
    let routed = match host.route() {
        McpRoute::Session { server: route_srv, id: sid } if host.same_server(route_srv, active) => {
            if let Some(fk) = host.session(sid).and_then(|i| hash_clean_folder_key(&i.directory)) {
                active_folders.insert(fk);
            }
            let root = host.root_of(sid);
            open_roots.insert(hash_val(sid));
            open_roots.insert(hash_val(root));
            Some((sid, root))
        }
        McpRoute::Draft(_) => {
            if let Some(fk) = hash_clean_folder_key(host.draft_dir()) { active_folders.insert(fk); }
            None
        }
        McpRoute::Session { .. } | McpRoute::Home => None,
    };
    for t in tabs {
        keep_servers.insert(hash_val(t.server));
        if host.same_server(t.server, active) {
            open_roots.insert(hash_val(t.id));
            if t.busy {
                let dir = host.session(t.id).map_or(t.directory, |i| i.directory.as_str());
                if let Some(fk) = hash_clean_folder_key(dir) { active_folders.insert(fk); }
            }
        } else {
            parked_open_roots.insert(hash_val((t.server, t.id)));
            if t.busy && let Some(fk) = hash_clean_folder_key(t.directory) {
                parked_busy.insert(hash_val((t.server, fk)));
            }
        }
    }
    hash_val((
        server.endpoint_key(), server.is_local(), active, tools::generation(), routed,
        active_folders.digest(), parked_busy.digest(), parked_open_roots.digest(),
        open_roots.digest(), keep_servers.digest(),
    ))
}

pub fn sync_window(host: &dyn RuneMcpHost) {
    let active_srv = mcp_active(host);
    let (tabs, next) = match active_srv {
        Some(server) => {
            let tabs = host.collect_tabs();
            let next = Some((routing_stamp(host, server, &tabs), host.sessions_version()));
            (tabs, next)
        }
        None => (Vec::new(), None),
    };
    let mcp = host.rune_mcp();
    let mut reg = mcp.registration.get();
    let action = reg.step(next);
    mcp.registration.set(reg);
    match action {
        Publish::Keep => return,
        Publish::Remove => { mcp.remove_from_hub(); return; }
        Publish::CheckParents => {
            let Some(server) = active_srv else { return };
            let ep = server.endpoint_key();
            let mut retired = Vec::new();
            let (known_parents, changed) = parents::resolve(host, host.active_server(), ep.clone(), None, &mut retired);
            if !changed {
                close_later(Vec::new(), std::iter::empty(), retired);
                return;
            }
            if mcp.hub.update_parents(mcp.window_id, &ep, known_parents, retired) {
                return;
            }
        }
        Publish::Update => (),
    }
    let Some(server) = active_srv.cloned() else { return };

    let active = host.active_server().clone();
    let mut folders: BTreeMap<String, String> = BTreeMap::new();
    let mut add = |raw: &str| {
        let d = clean_dir(raw);
        if !d.is_empty() {
            folders.entry(folder_key(&d)).or_insert(d);
        }
    };
    match host.route() {
        McpRoute::Session { server: route_srv, id: sid } if host.same_server(route_srv, &active) => {
            if let Some(info) = host.session(sid) {
                add(&info.directory);
            }
        }
        McpRoute::Draft(_) => add(host.draft_dir()),
        McpRoute::Session { .. } | McpRoute::Home => {}
    }
    // Attach only to actively busy background tabs (in addition to the routed session/draft
    // above): idle background tabs do not invoke MCP tools, and holding a persistent WebSocket
    // per idle tab boots every restored tab's server location (and its stdio MCP servers) at
    // launch and re-boots evicted locations on reconnect.
    let mut parked: ParkedServers = HashMap::new();
    let mut open_roots: HashSet<String> = HashSet::new();
    // The servers the window has tabs on keep their entries (and connections) while it shows another.
    let mut keep: HashSet<ServerKey> = HashSet::new();
    keep.insert(active.clone());
    for &t in &tabs {
        if host.same_server(t.server, &active) {
            open_roots.insert(t.id.to_owned());
            if t.busy {
                add(host.session(t.id).map_or(t.directory, |info| info.directory.as_str()));
            }
        } else {
            let slot = parked.entry(t.server.clone()).or_default();
            slot.open_roots.insert(t.id.to_owned());
            if t.busy {
                let d = clean_dir(t.directory);
                if !d.is_empty() {
                    slot.folders.entry(folder_key(&d)).or_insert(d);
                }
            }
        }
        keep.insert(t.server.clone());
    }

    let (routed_exact, routed_root) = match host.route() {
        McpRoute::Session { server: route_srv, id: sid } if host.same_server(route_srv, &active) => {
            let root = host.root_of(sid).to_owned();
            open_roots.insert(sid.to_owned());
            open_roots.insert(root.clone());
            (Some(sid.to_owned()), Some(root))
        }
        _ => (None, None),
    };

    let mut retired = Vec::new();
    let (known_parents, _) = parents::resolve(host, &active, server.endpoint_key(), Some(&keep), &mut retired);
    let entry = WindowEntry {
        runtime: active,
        server: Some(server),
        folders,
        routed_exact,
        routed_root,
        open_roots,
        known_parents,
        tx: mcp.tx.clone(),
        waker: mcp.waker.clone(),
    };
    mcp.hub.update_window(mcp.window_id, entry, &keep, &parked, |a, b| host.same_server(a, b), retired);
}
