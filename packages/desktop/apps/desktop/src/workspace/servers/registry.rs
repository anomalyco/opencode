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

use crate::App;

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
pub fn list(s: &App) -> Vec<Entry> {
    let own = crate::servers::runtime::own_server();
    if !s.live() && own.is_none() {
        let own_http = HttpBase::new(s.server_base());
        return vec![Entry { conn: ServerConn::Sidecar { http: own_http, display_name: None, label: None }, name: String::new() }];
    }
    let mut out = Vec::new();
    let has_sidecar = if cfg!(target_arch = "wasm32") {
        crate::servers::has_explicit_server()
    } else {
        !crate::servers::local_server_disabled()
    };
    if has_sidecar {
        let own_base = own.as_ref().map(|o| o.base.clone()).unwrap_or_else(|| s.server_base().to_owned());
        let mut own_http = HttpBase::new(&own_base);
        if let Some(auth) = own.as_ref().and_then(|o| o.auth_header()) {
            own_http = own_http.with_password(auth);
        }
        out.push(Entry { conn: ServerConn::Sidecar { http: own_http, display_name: None, label: None }, name: String::new() });
    }
    for x in crate::servers::list() {
        let name = x.label();
        out.push(Entry { conn: x.into_conn(), name });
    }
    for c in crate::plugin_host::contributed_servers(s).into_iter().filter(|c| !c.by_address() && c.rec.listed) {
        let status = match c.rec.state {
            ServerState::Ready if !c.rec.url.is_empty() => {
                let mut http = HttpBase::new(&c.rec.url);
                if !c.rec.password.is_empty() {
                    http = http.with_password(&c.rec.password);
                }
                PluginStatus::Ready { http }
            }
            ServerState::Starting => PluginStatus::Stage(PluginStage::Starting),
            ServerState::Auth => PluginStatus::Stage(PluginStage::Auth),
            ServerState::Incompatible => PluginStatus::Stage(PluginStage::Incompatible),
            ServerState::Failed | ServerState::Ready => PluginStatus::Stage(PluginStage::Failed),
            ServerState::Stopped => PluginStatus::Stage(PluginStage::Stopped),
        };
        let label = (!c.rec.label.is_empty()).then(|| c.rec.label.clone());
        let plugin = c.key.split(':').next().unwrap_or_default().to_owned();
        let conn = ServerConn::Plugin { key: ServerKey::new(&c.key), plugin, status, managed: c.rec.managed, display_name: Some(c.rec.name.clone()), label };
        out.push(Entry { conn, name: c.rec.name.clone() });
    }
    out
}

/// The servers Home, tabs, inbox, and sidebars show: those not hidden, falling back to the
/// app's own when every server is hidden (`resolveVisibleServers`).
pub fn visible(s: &App) -> Vec<Entry> {
    let mut all = list(s);
    let hidden = crate::projects::home::hidden();
    // Every server hidden (or none listed): keep the first, without cloning the rest.
    if all.iter().all(|e| hidden.contains(&e.key())) {
        all.truncate(1);
        return all;
    }
    all.retain(|e| !hidden.contains(&e.key()));
    all
}

/// Whether server `key` is currently hidden (`servers.isHidden`, `opencode#67520`).
pub fn is_hidden(s: &App, key: &ServerKey) -> bool {
    let hidden = crate::projects::home::hidden();
    hidden.contains(key) && !visible(s).iter().any(|e| e.key() == *key)
}

/// Whether server `key` can be hidden: any non-hidden server when at least one other visible
/// server remains (`canHideServer`, `packages/app/src/servers/registry/controller.ts:26-34`,
/// `opencode#67520`).
pub fn can_hide(s: &App, key: &ServerKey) -> bool {
    if is_hidden(s, key) {
        return false;
    }
    visible(s).iter().any(|e| e.key() != *key)
}

/// What lists call `conn` (`servers.label`): its own name; the app's own local server by the
/// hostname it last reported, else "This computer"; another (including a remote primary server) by
/// its address.
pub fn label(conn: &ServerConn) -> String {
    let local = conn.is_local_builtin();
    let hostname = local.then(|| crate::servers::health::hostname(&conn.key())).flatten();
    server_label(conn, local, hostname.as_deref(), opencode_i18n::t!("server.thisComputer"))
}

/// "This computer" beside the app's own local server, unless its name says it (`servers.hint`).
pub fn hint(conn: &ServerConn) -> Option<String> {
    server_hint(conn.is_local_builtin(), &label(conn), opencode_i18n::t!("server.thisComputer"))
}

/// `label` for the server keyed `key`.
pub fn label_of(s: &App, key: &ServerKey) -> String {
    list(s).into_iter().find(|e| e.key() == *key).map_or_else(|| crate::servers::runtime::label(key), |e| label(&e.conn))
}

/// `servers.tag(conn)` (`registry.tsx:346-348`, `tab-nav.tsx:202-207`, `opencode#67520`): the
/// server's label when two or more visible servers are listed and `key` isn't the local built-in
/// server.
pub fn tag_of(s: &App, key: &ServerKey) -> Option<String> {
    if visible(s).len() < 2 {
        return None;
    }
    list(s).into_iter().find(|e| e.key() == *key).filter(|e| !e.conn.is_local_builtin()).map(|e| label(&e.conn))
}

/// The connection to `conn`'s server the probes and the folder picker use: the app's own as
/// launch found it, another with its password.
pub fn server_for(conn: &ServerConn) -> Option<opencode_kit::client::Server> {
    let key = conn.key();
    if conn.builtin() {
        return crate::servers::runtime::own_server().map(|s| s.with_scope(key.as_str()));
    }
    let http = conn.http()?;
    let expected = http.apply_auth(opencode_kit::client::Server::anonymous(&http.url));
    let (reused, local) = crate::servers::runtime::with_runtime_listed(|listed, own| {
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
