//! Every server the app knows, as Desktop's registry lists them (`runtime/server/registry.tsx`):
//! the app's own (`"sidecar"`), the servers added by address (`servers.json`), then the plugins'
//! listed servers, ready or not (a WSL distro starting, an SSH host waiting for its sign-in), so
//! Home and the health checks see them all. The runtime connects to the ones with an endpoint
//! (`servers::runtime`); what lists call each is [`label`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use opencode_kit::servers::{HttpBase, ServerKey};
use opencode_plugin_runtime::server_sources::ServerRec;
use opencode_plugin_spec::ServerState;
use opencode_servers::ServerConn;
use opencode_servers::plugin_server::{PluginStage, PluginStatus};
use opencode_servers::registry::{server_hint, server_label};

pub use super::adapter::{
    registry_can_hide as can_hide, registry_is_hidden as is_hidden,
    registry_label_of as label_of, registry_list as list, registry_tag_of as tag_of,
    registry_visible as visible,
};
use super::host::{CellVer, ServerRuntimeHost};

/// A listed server and the name its source gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub conn: ServerConn,
    pub name: String,
}

impl Entry {
    pub fn key(&self) -> ServerKey {
        self.conn.key()
    }
}

/// Exact canonical `scheme://host[:port][/trimmed-path]` identity for transport deduplication:
/// lowercases scheme & ASCII host and strips default `:80`/`:443` and trailing `/`, while keeping
/// distinct base paths and distinct ports/hosts strictly separate.
pub(super) fn canonical_endpoint_url(url: &str) -> Option<String> {
    let norm = opencode_kit::servers::key::normalize_server_url(url)?;
    let (scheme, rest) = norm.split_once("://")?;
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let authority_lc = authority.to_ascii_lowercase();
    let authority_norm = match (scheme, authority_lc.strip_suffix(":80"), authority_lc.strip_suffix(":443")) {
        ("http", Some(host), _) if !host.contains(':') || host.ends_with(']') => host,
        ("https", _, Some(host)) if !host.contains(':') || host.ends_with(']') => host,
        _ => authority_lc.as_str(),
    };
    Some(format!("{scheme}://{authority_norm}{path}"))
}

/// Whether two resolved [`opencode_kit::client::Server`] transports target the exact same
/// `(canonical_endpoint_url, auth_header)` endpoint (used to deduplicate sidebar server views and,
/// on `wasm32`, to alias duplicate health probes and SSE streams without dropping logical
/// `servers.json` entries from Settings/tabs).
pub(super) fn same_server_endpoint(a: &opencode_kit::client::Server, b: &opencode_kit::client::Server) -> bool {
    a.auth_header() == b.auth_header()
        && canonical_endpoint_url(&a.base).is_some_and(|ca| canonical_endpoint_url(&b.base).as_deref() == Some(ca.as_str()))
}

fn resolve_listed<'a>(
    listed: &'a [super::runtime::Listed],
    own: Option<&'a opencode_kit::client::Server>,
    key: &ServerKey,
) -> Option<&'a opencode_kit::client::Server> {
    listed
        .iter()
        .find(|l| l.key == *key)
        .map(|l| &l.server)
        .or_else(|| if key.is_sidecar() { own } else { None })
}

/// Drops duplicate server keys in `keys` that resolve to the same `(canonical_endpoint_url,
/// auth_header)` endpoint (for example, the built-in `sidecar` alongside a discovered or manually
/// added HTTP entry for the same local service). Prefers `preferred` when it is present in `keys`
/// so the active server's live state and selection stay aligned; otherwise keeps the first key in
/// `keys` (registry order, where `sidecar` leads).
pub(crate) fn dedup_endpoint_keys(keys: &mut Vec<ServerKey>, preferred: &ServerKey) {
    if keys.len() < 2 {
        return;
    }
    super::runtime::with_runtime_listed(|listed, own| {
        let preferred_srv = keys
            .iter()
            .any(|k| k == preferred)
            .then(|| resolve_listed(listed, own, preferred))
            .flatten();
        let mut kept: Vec<&opencode_kit::client::Server> = Vec::with_capacity(keys.len());
        keys.retain(|key| {
            let Some(srv) = resolve_listed(listed, own, key) else {
                return true;
            };
            if key != preferred && preferred_srv.is_some_and(|p| same_server_endpoint(p, srv)) {
                return false;
            }
            if kept.iter().any(|k| same_server_endpoint(k, srv)) {
                return false;
            }
            kept.push(srv);
            true
        });
    });
}

/// Invalidation key for the unfiltered registry list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ListStamp {
    /// `!host.is_live() && own_server().is_none()`: single sidecar entry from `host.server_base()`.
    /// Keyed by `(Tracked::id, Tracked::version)` so distinct or recreated hosts never alias.
    Fixture { sidecar_gen: u64, source_cell: CellVer },
    /// Live host or populated `runtime::own_server()`.
    Full {
        has_own: bool,
        sidecar_gen: u64,
        has_sidecar: bool,
        local_ver: u64,
        list_ver: u64,
        sources_ver: u64,
        /// Present only when `!has_own && has_sidecar`, the sole `Full` branch reading
        /// `host.server_base()`.
        source_cell: Option<CellVer>,
    },
}

/// Combined invalidation key for the filtered registry snapshot and per-server metadata.
#[derive(Clone, Copy, PartialEq, Eq)]
struct RegistryStamp {
    list: ListStamp,
    hidden_gen: u64,
}

/// Precomputed visibility flags and index into `CachedVisible::all` for one `ServerKey`.
#[derive(Clone, Copy)]
struct CachedServerMeta {
    all_index: Option<usize>,
    hidden: bool,
    can_hide: bool,
    is_local_builtin: bool,
}

/// Cached `home::hidden()` set keyed by `home::store_version()` (SipHash `HashSet` because
/// `ServerKey` carries user-configured server URLs and plugin IDs).
struct HiddenCache {
    store_ver: u64,
    keys: HashSet<ServerKey>,
}

/// Cached unfiltered registry entries plus a SipHash first-index lookup table.
struct CachedList {
    stamp: Option<ListStamp>,
    all: Rc<[Entry]>,
    index: HashMap<ServerKey, usize>,
}

impl CachedList {
    fn new(stamp: Option<ListStamp>, entries: Vec<Entry>) -> Self {
        let all: Rc<[Entry]> = Rc::from(entries);
        let mut index = HashMap::with_capacity(all.len());
        for (idx, entry) in all.iter().enumerate() {
            index.entry(entry.key()).or_insert(idx);
        }
        Self { stamp, all, index }
    }
}

/// Cached visible registry snapshot and SipHash per-server metadata sharing `all` via `Rc`.
struct CachedVisible {
    stamp: Option<RegistryStamp>,
    all: Rc<[Entry]>,
    visible: Rc<[Entry]>,
    meta: HashMap<ServerKey, CachedServerMeta>,
}

struct RegistryCache {
    hidden_gen: u64,
    hidden: Option<HiddenCache>,
    list: Option<Rc<CachedList>>,
    visible: Option<Rc<CachedVisible>>,
}

thread_local! {
    static CACHE: RefCell<RegistryCache> = const {
        RefCell::new(RegistryCache {
            hidden_gen: 0,
            hidden: None,
            list: None,
            visible: None,
        })
    };
}

fn sidecar_enabled() -> bool {
    if cfg!(target_arch = "wasm32") {
        super::has_explicit_server()
    } else {
        !super::local_server_disabled()
    }
}

fn sidecar_entry(http: HttpBase) -> Entry {
    Entry {
        conn: ServerConn::Sidecar { http, display_name: None, label: None },
        name: String::new(),
    }
}

fn plugin_entry(key: String, rec: ServerRec) -> Entry {
    let status = match rec.state {
        ServerState::Ready if !rec.url.is_empty() => {
            let mut http = HttpBase::new(&rec.url);
            if !rec.password.is_empty() {
                http = http.with_password(&rec.password);
            }
            PluginStatus::Ready { http }
        }
        ServerState::Starting => PluginStatus::Stage(PluginStage::Starting),
        ServerState::Auth => PluginStatus::Stage(PluginStage::Auth),
        ServerState::Incompatible => PluginStatus::Stage(PluginStage::Incompatible),
        ServerState::Failed | ServerState::Ready => PluginStatus::Stage(PluginStage::Failed),
        ServerState::Stopped => PluginStatus::Stage(PluginStage::Stopped),
    };
    let label = (!rec.label.is_empty()).then_some(rec.label);
    let plugin = key.split(':').next().unwrap_or_default().to_owned();
    let conn = ServerConn::Plugin {
        key: ServerKey::new(&key),
        plugin,
        status,
        managed: rec.managed,
        display_name: Some(rec.name.clone()),
        label,
    };
    Entry { conn, name: rec.name }
}

fn current_list_stamp(
    is_live: bool,
    has_own: bool,
    sidecar_gen: u64,
    source_cell: CellVer,
) -> ListStamp {
    if !is_live && !has_own {
        return ListStamp::Fixture { sidecar_gen, source_cell };
    }
    let has_sidecar = sidecar_enabled();
    ListStamp::Full {
        has_own,
        sidecar_gen,
        has_sidecar,
        local_ver: super::local_server_version(),
        list_ver: super::version(),
        sources_ver: (super::adapter::server_env().server_sources_version)(),
        source_cell: (!has_own && has_sidecar).then_some(source_cell),
    }
}

fn build_full_entries(
    host: &dyn ServerRuntimeHost,
    own: Option<&opencode_kit::client::Server>,
    has_sidecar: bool,
) -> (Vec<Entry>, u64, u64) {
    let mut out = Vec::new();
    if has_sidecar {
        let own_base = own.map_or_else(|| host.server_base(), |o| o.base.as_str());
        let mut own_http = HttpBase::new(own_base);
        if let Some(auth) = own.and_then(|o| o.auth_header()) {
            own_http = own_http.with_password(auth);
        }
        out.push(sidecar_entry(own_http));
    }
    for x in super::list() {
        let name = x.label();
        out.push(Entry { conn: x.into_conn(), name });
    }
    let list_ver = super::version();
    for (key, rec) in host.contributed_plugin_servers() {
        out.push(plugin_entry(key, rec));
    }
    let sources_ver = (super::adapter::server_env().server_sources_version)();
    (out, list_ver, sources_ver)
}

fn finish_list(cached_stamp: Option<ListStamp>, entries: Vec<Entry>) -> Rc<CachedList> {
    let snap = Rc::new(CachedList::new(cached_stamp, entries));
    if cached_stamp.is_some() {
        CACHE.with_borrow_mut(|c| {
            c.list = Some(Rc::clone(&snap));
            c.visible = None;
        });
    }
    snap
}

/// Returns the cached unfiltered registry snapshot for `host`, always calling `host.is_live()`
/// first so reactive callers keep their `source` subscription on cache hits.
fn get_list(host: &dyn ServerRuntimeHost) -> Rc<CachedList> {
    let is_live = host.is_live();
    let has_own = super::runtime::with_runtime_listed(|_, own| own.is_some());
    let sidecar_gen = super::runtime::sidecar_stamp();
    let Some(source_cell) = host.registry_source_cell_untracked() else {
        let own = super::runtime::own_server();
        let entries = if !is_live && own.is_none() {
            vec![sidecar_entry(HttpBase::new(host.server_base()))]
        } else {
            build_full_entries(host, own.as_ref(), sidecar_enabled()).0
        };
        return Rc::new(CachedList::new(None, entries));
    };
    let stamp = current_list_stamp(is_live, has_own, sidecar_gen, source_cell);
    if let Some(hit) =
        CACHE.with_borrow(|c| c.list.as_ref().filter(|l| l.stamp == Some(stamp)).cloned())
    {
        return hit;
    }
    if !is_live && !has_own {
        let entries = vec![sidecar_entry(HttpBase::new(host.server_base()))];
        let cached_stamp = (super::runtime::sidecar_stamp() == sidecar_gen
            && host.registry_source_cell_untracked() == Some(source_cell))
            .then_some(stamp);
        return finish_list(cached_stamp, entries);
    }
    let own = super::runtime::own_server();
    let has_sidecar = sidecar_enabled();
    let local_ver = super::local_server_version();
    let (entries, list_ver, sources_ver) = build_full_entries(host, own.as_ref(), has_sidecar);
    let cached_stamp = (own.is_some() == has_own
        && super::runtime::sidecar_stamp() == sidecar_gen
        && super::local_server_version() == local_ver
        && sidecar_enabled() == has_sidecar
        && super::version() == list_ver
        && host.registry_source_cell_untracked() == Some(source_cell))
        .then_some(ListStamp::Full {
            has_own,
            sidecar_gen,
            has_sidecar,
            local_ver,
            list_ver,
            sources_ver,
            source_cell: (!has_own && has_sidecar).then_some(source_cell),
        });
    finish_list(cached_stamp, entries)
}

/// Refreshes the cached `home::hidden()` set only when `home::store_version()` advances, and
/// bumps `hidden_gen` only when the hidden-key membership itself changes (ignoring collapse and
/// selection updates in Home's store).
fn ensure_hidden(probe: Option<&ServerKey>) -> (u64, bool) {
    let env = super::adapter::server_env();
    let store_ver = (env.hidden_servers_version)();
    if let Some(hit) = CACHE.with_borrow(|c| {
        let hidden = c.hidden.as_ref()?;
        if hidden.store_ver != store_ver {
            return None;
        }
        Some((c.hidden_gen, probe.is_some_and(|k| hidden.keys.contains(k))))
    }) {
        return hit;
    }
    let next = (env.hidden_servers)();
    let present = probe.is_some_and(|k| next.contains(k));
    let hidden_gen = CACHE.with_borrow_mut(|c| {
        let unchanged = c.hidden.as_ref().is_some_and(|prev| {
            prev.keys.len() == next.len() && next.iter().all(|k| prev.keys.contains(k))
        });
        if !unchanged {
            c.hidden_gen = c.hidden_gen.wrapping_add(1);
        }
        if let Some(prev) = c.hidden.as_mut() {
            prev.store_ver = store_ver;
            if !unchanged {
                prev.keys = next.into_iter().collect();
            }
        } else {
            c.hidden = Some(HiddenCache {
                store_ver,
                keys: next.into_iter().collect(),
            });
        }
        c.hidden_gen
    });
    (hidden_gen, present)
}

fn build_visible(
    stamp: Option<RegistryStamp>,
    list: &CachedList,
    hidden: &HashSet<ServerKey>,
) -> CachedVisible {
    let all = &list.all;
    if hidden.is_empty() {
        let distinct_visible = list.index.len();
        let mut meta = HashMap::with_capacity(list.index.len());
        for (key, &idx) in &list.index {
            let is_local_builtin = all.get(idx).is_some_and(|e| e.conn.is_local_builtin());
            meta.insert(
                key.clone(),
                CachedServerMeta {
                    all_index: Some(idx),
                    hidden: false,
                    can_hide: distinct_visible >= 2,
                    is_local_builtin,
                },
            );
        }
        return CachedVisible { stamp, all: Rc::clone(all), visible: Rc::clone(all), meta };
    }
    let mut keys = Vec::with_capacity(all.len());
    let mut any_hidden = false;
    let mut all_hidden = true;
    for entry in all.iter() {
        let key = entry.key();
        if hidden.contains(&key) {
            any_hidden = true;
        } else {
            all_hidden = false;
        }
        keys.push(key);
    }
    // Every server hidden (or none listed): keep the first entry, matching `visible_host`.
    let visible: Rc<[Entry]> = if !any_hidden {
        Rc::clone(all)
    } else if all_hidden {
        match all.first() {
            Some(first) => Rc::from([first.clone()]),
            None => Rc::clone(all),
        }
    } else {
        let kept: Vec<Entry> = all
            .iter()
            .zip(&keys)
            .filter(|(_, key)| !hidden.contains(*key))
            .map(|(entry, _)| entry.clone())
            .collect();
        Rc::from(kept)
    };
    let visible_keys: HashSet<ServerKey> = if !any_hidden {
        list.index.keys().cloned().collect()
    } else if all_hidden {
        keys.first().cloned().into_iter().collect()
    } else {
        keys.iter().filter(|key| !hidden.contains(*key)).cloned().collect()
    };
    let distinct_visible = visible_keys.len();
    let mut meta = HashMap::with_capacity(list.index.len() + hidden.len());
    for (key, &idx) in &list.index {
        let in_visible = visible_keys.contains(key);
        let is_hidden = hidden.contains(key) && !in_visible;
        let min_visible = if in_visible { 2 } else { 1 };
        let is_local_builtin = all.get(idx).is_some_and(|e| e.conn.is_local_builtin());
        meta.insert(
            key.clone(),
            CachedServerMeta {
                all_index: Some(idx),
                hidden: is_hidden,
                can_hide: !is_hidden && distinct_visible >= min_visible,
                is_local_builtin,
            },
        );
    }
    for key in hidden {
        meta.entry(key.clone()).or_insert(CachedServerMeta {
            all_index: None,
            hidden: true,
            can_hide: false,
            is_local_builtin: false,
        });
    }
    CachedVisible { stamp, all: Rc::clone(all), visible, meta }
}

fn get_visible_for_list(list: &CachedList, hidden_gen: u64) -> Rc<CachedVisible> {
    let stamp = list.stamp.map(|list_stamp| RegistryStamp { list: list_stamp, hidden_gen });
    if let Some(stamp) = stamp
        && let Some(hit) = CACHE.with_borrow(|c| {
            if c.hidden_gen != hidden_gen {
                return None;
            }
            c.visible.as_ref().filter(|v| v.stamp == Some(stamp)).cloned()
        })
    {
        return hit;
    }
    let built = CACHE.with_borrow_mut(|c| {
        if c.hidden_gen != hidden_gen {
            return None;
        }
        let hidden = c.hidden.as_ref()?;
        let snap = Rc::new(build_visible(stamp, list, &hidden.keys));
        if stamp.is_some() {
            c.visible = Some(Rc::clone(&snap));
        }
        Some(snap)
    });
    if let Some(snap) = built {
        return snap;
    }
    let hidden_set: HashSet<ServerKey> =
        (super::adapter::server_env().hidden_servers)().into_iter().collect();
    Rc::new(build_visible(None, list, &hidden_set))
}

fn get_visible(host: &dyn ServerRuntimeHost) -> Rc<CachedVisible> {
    let list = get_list(host);
    let (hidden_gen, _) = ensure_hidden(None);
    get_visible_for_list(&list, hidden_gen)
}

/// The registry in Desktop's order (`resolveServerList`): the app's own server first, then the
/// servers added by address, then the plugins'. A run without a server (a fixture, a story) lists
/// only its own.
pub(super) fn list_host(host: &dyn ServerRuntimeHost) -> Vec<Entry> {
    get_list(host).all.to_vec()
}

/// The servers Home, tabs, inbox, and sidebars show: those not hidden, falling back to the
/// app's own when every server is hidden (`resolveVisibleServers`).
pub(super) fn visible_host(host: &dyn ServerRuntimeHost) -> Vec<Entry> {
    get_visible(host).visible.to_vec()
}

/// Whether server `key` is currently hidden (`servers.isHidden`, `opencode#67520`).
pub(super) fn is_hidden_host(host: &dyn ServerRuntimeHost, key: &ServerKey) -> bool {
    let (hidden_gen, in_hidden) = ensure_hidden(Some(key));
    if !in_hidden {
        return false;
    }
    let list = get_list(host);
    let snap = get_visible_for_list(&list, hidden_gen);
    snap.meta.get(key).is_some_and(|m| m.hidden)
}

/// Whether server `key` can be hidden: any non-hidden server when at least one other visible
/// server remains (`canHideServer`, `packages/app/src/servers/registry/controller.ts:26-34`,
/// `opencode#67520`).
pub(super) fn can_hide_host(host: &dyn ServerRuntimeHost, key: &ServerKey) -> bool {
    let (hidden_gen, _) = ensure_hidden(None);
    let list = get_list(host);
    let snap = get_visible_for_list(&list, hidden_gen);
    snap.meta.get(key).map_or(!snap.visible.is_empty(), |m| m.can_hide)
}

/// What lists call `conn` (`servers.label`): its own name; the app's own local server by the
/// hostname it last reported, else "This computer"; another (including a remote primary server) by
/// its address.
pub fn label(conn: &ServerConn) -> String {
    let local = conn.is_local_builtin();
    let hostname = local.then(|| super::health::hostname(&conn.key())).flatten();
    server_label(conn, local, hostname.as_deref(), opencode_i18n::t!("server.thisComputer"))
}

/// "This computer" beside the app's own local server, unless its name says it (`servers.hint`).
pub fn hint(conn: &ServerConn) -> Option<String> {
    server_hint(conn.is_local_builtin(), &label(conn), opencode_i18n::t!("server.thisComputer"))
}

/// `label` for the server keyed `key`.
pub(super) fn label_of_host(host: &dyn ServerRuntimeHost, key: &ServerKey) -> String {
    let list = get_list(host);
    list.index
        .get(key)
        .and_then(|&idx| list.all.get(idx))
        .map_or_else(|| super::runtime::label(key), |e| label(&e.conn))
}

/// `servers.tag(conn)` (`registry.tsx:346-348`, `tab-nav.tsx:202-207`, `opencode#67520`): the
/// server's label when two or more visible servers are listed and `key` isn't the local built-in
/// server.
pub(super) fn tag_of_host(host: &dyn ServerRuntimeHost, key: &ServerKey) -> Option<String> {
    let snap = get_visible(host);
    if snap.visible.len() < 2 {
        return None;
    }
    let meta = snap.meta.get(key)?;
    if meta.is_local_builtin {
        return None;
    }
    snap.all.get(meta.all_index?).map(|e| label(&e.conn))
}

/// The connection to `conn`'s server the probes and the folder picker use: the app's own as
/// launch found it, a direct `blood-p2p` server, or another HTTP server with its password.
pub fn server_for(conn: &ServerConn) -> Option<opencode_kit::client::Server> {
    let key = conn.key();
    if conn.builtin() {
        return super::runtime::own_server().map(|s| s.with_scope(key.as_str()));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(p2p) = super::p2p_identity::client_server(conn) {
        let reused = super::runtime::with_runtime_listed(|listed, _| {
            listed.iter().find_map(|item| {
                (item.key == key && item.server.p2p_config() == p2p.p2p_config())
                    .then(|| item.server.clone().with_scope(key.as_str()).with_remote_files())
            })
        });
        return Some(reused.unwrap_or_else(|| p2p.with_scope(key.as_str()).with_remote_files()));
    }
    #[cfg(target_arch = "wasm32")]
    if conn.is_p2p() {
        return None;
    }
    let http = conn.http()?;
    let expected = http.apply_auth(opencode_kit::client::Server::anonymous(&http.url));
    let (reused, local) = super::runtime::with_runtime_listed(|listed, own| {
        let local = conn.local(own.map(|o| o.base.as_str()));
        let found = listed.iter().find_map(|item| {
            let s = &item.server;
            let same_local =
                s.is_local() == (local && opencode_kit::servers::loopback_origin(&s.base).is_some());
            (item.key == key && s.base == expected.base && s.auth_header() == expected.auth_header() && same_local)
                .then(|| {
                    let s = s.clone().with_scope(key.as_str());
                    if local { s } else { s.with_remote_files() }
                })
        });
        (found, local)
    });
    if let Some(server) = reused {
        return Some(server);
    }
    let server = expected.with_scope(key.as_str());
    Some(if local { server } else { server.with_remote_files() })
}
