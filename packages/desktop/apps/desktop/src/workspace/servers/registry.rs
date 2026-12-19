//! Every server the app knows, as Desktop's registry lists them (`runtime/server/registry.tsx`):
//! the app's own (`"sidecar"`), the servers added by address (`servers.json`), then the plugins'
//! listed servers, ready or not (a WSL distro starting, an SSH host waiting for its sign-in), so
//! Home and the health checks see them all. The runtime connects to the ones with an endpoint
//! (`servers::runtime`); what lists call each is [`label`].

use opencode_kit::servers::{HttpBase, ServerKey};
use opencode_servers::ServerConn;
use opencode_servers::plugin_server::{PluginStage, PluginStatus};
use opencode_servers::registry::{server_hint, server_label};
use opencode_plugin_spec::ServerState;

pub use super::adapter::{
    registry_can_hide as can_hide, registry_is_hidden as is_hidden,
    registry_label_of as label_of, registry_list as list, registry_tag_of as tag_of,
    registry_visible as visible,
};
use super::host::ServerRuntimeHost;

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
#[cfg(target_arch = "wasm32")]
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
/// `(canonical_endpoint_url, auth_header)` endpoint (used on `wasm32` to alias duplicate health
/// probes and SSE streams without dropping logical `servers.json` entries from Settings/tabs).
#[cfg(target_arch = "wasm32")]
pub(super) fn same_server_endpoint(a: &opencode_kit::client::Server, b: &opencode_kit::client::Server) -> bool {
    a.auth_header() == b.auth_header()
        && canonical_endpoint_url(&a.base).is_some_and(|ca| canonical_endpoint_url(&b.base).as_deref() == Some(ca.as_str()))
}

/// The registry in Desktop's order (`resolveServerList`): the app's own server first, then the
/// servers added by address, then the plugins'. A run without a server (a fixture, a story) lists
/// only its own.
pub(super) fn list_host(host: &dyn ServerRuntimeHost) -> Vec<Entry> {
    let own = super::runtime::own_server();
    if !host.is_live() && own.is_none() {
        let own_http = HttpBase::new(host.server_base());
        return vec![Entry { conn: ServerConn::Sidecar { http: own_http, display_name: None, label: None }, name: String::new() }];
    }
    let mut out = Vec::new();
    let has_sidecar = if cfg!(target_arch = "wasm32") {
        super::has_explicit_server()
    } else {
        !super::local_server_disabled()
    };
    if has_sidecar {
        let own_base = own.as_ref().map(|o| o.base.clone()).unwrap_or_else(|| host.server_base().to_owned());
        let mut own_http = HttpBase::new(&own_base);
        if let Some(auth) = own.as_ref().and_then(|o| o.auth_header()) {
            own_http = own_http.with_password(auth);
        }
        out.push(Entry { conn: ServerConn::Sidecar { http: own_http, display_name: None, label: None }, name: String::new() });
    }
    for x in super::list() {
        let name = x.label();
        out.push(Entry { conn: x.into_conn(), name });
    }
    for (key, rec) in host.contributed_plugin_servers() {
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
        let conn = ServerConn::Plugin { key: ServerKey::new(&key), plugin, status, managed: rec.managed, display_name: Some(rec.name.clone()), label };
        out.push(Entry { conn, name: rec.name });
    }
    out
}

/// The servers Home, tabs, inbox, and sidebars show: those not hidden, falling back to the
/// app's own when every server is hidden (`resolveVisibleServers`).
pub(super) fn visible_host(host: &dyn ServerRuntimeHost) -> Vec<Entry> {
    let mut all = list_host(host);
    let hidden = (super::adapter::server_env().hidden_servers)();
    // Every server hidden (or none listed): keep the first, without cloning the rest.
    if all.iter().all(|e| hidden.contains(&e.key())) {
        all.truncate(1);
        return all;
    }
    all.retain(|e| !hidden.contains(&e.key()));
    all
}

/// Whether server `key` is currently hidden (`servers.isHidden`, `opencode#67520`).
pub(super) fn is_hidden_host(host: &dyn ServerRuntimeHost, key: &ServerKey) -> bool {
    let hidden = (super::adapter::server_env().hidden_servers)();
    hidden.contains(key) && !visible_host(host).iter().any(|e| e.key() == *key)
}

/// Whether server `key` can be hidden: any non-hidden server when at least one other visible
/// server remains (`canHideServer`, `packages/app/src/servers/registry/controller.ts:26-34`,
/// `opencode#67520`).
pub(super) fn can_hide_host(host: &dyn ServerRuntimeHost, key: &ServerKey) -> bool {
    if is_hidden_host(host, key) {
        return false;
    }
    visible_host(host).iter().any(|e| e.key() != *key)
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
    list_host(host).into_iter().find(|e| e.key() == *key).map_or_else(|| super::runtime::label(key), |e| label(&e.conn))
}

/// `servers.tag(conn)` (`registry.tsx:346-348`, `tab-nav.tsx:202-207`, `opencode#67520`): the
/// server's label when two or more visible servers are listed and `key` isn't the local built-in
/// server.
pub(super) fn tag_of_host(host: &dyn ServerRuntimeHost, key: &ServerKey) -> Option<String> {
    if visible_host(host).len() < 2 {
        return None;
    }
    list_host(host).into_iter().find(|e| e.key() == *key).filter(|e| !e.conn.is_local_builtin()).map(|e| label(&e.conn))
}

/// The connection to `conn`'s server the probes and the folder picker use: the app's own as
/// launch found it, another with its password.
pub fn server_for(conn: &ServerConn) -> Option<opencode_kit::client::Server> {
    let key = conn.key();
    if conn.builtin() {
        return super::runtime::own_server().map(|s| s.with_scope(key.as_str()));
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
