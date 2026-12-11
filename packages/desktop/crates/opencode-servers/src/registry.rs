//! The servers the app knows, as plain values (`runtime/server/registry.tsx`, `persistence.ts`):
//! each [`ServerConn`]'s key, endpoint and credentials, which of them is this computer's, the
//! names lists show, and how saved HTTP servers serialize.

use opencode_kit::servers::key::{ServerKey, normalize_server_url};
pub use opencode_kit::servers::{HttpBase, loopback_origin};
use serde_json::{Value, json};

use crate::plugin_server::PluginStatus;

/// One server (`ServerConnection.Any`, `registry.tsx:151-188`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ServerConn {
    /// The app's own local service (`ServerConnection.Sidecar`, `variant: "base"`).
    Sidecar { http: HttpBase, display_name: Option<String>, label: Option<String> },
    /// A server added by address (`ServerConnection.Http`, `persistence.ts:11-17`).
    Http { http: HttpBase, auth_token: Option<bool>, display_name: Option<String>, label: Option<String> },
    /// A server a plugin contributes (`ServerConnection.Plugin`, `registry.tsx:168-183`).
    Plugin { key: ServerKey, plugin: String, status: PluginStatus, managed: bool, display_name: Option<String>, label: Option<String> },
}

impl ServerConn {
    pub fn http_server(url: &str) -> Option<ServerConn> {
        Some(ServerConn::Http { http: HttpBase::new(normalize_server_url(url)?), auth_token: None, display_name: None, label: None })
    }

    /// `ServerConnection.key` (`registry.tsx:190-199`).
    pub fn key(&self) -> ServerKey {
        match self {
            ServerConn::Sidecar { .. } => ServerKey::sidecar(),
            ServerConn::Http { http, .. } => ServerKey::new(&http.url),
            ServerConn::Plugin { key, .. } => key.clone(),
        }
    }

    /// `ServerConnection.builtin` (`registry.tsx:204`).
    pub fn builtin(&self) -> bool {
        matches!(self, ServerConn::Sidecar { .. })
    }

    /// The endpoint to probe, show or call; None while a contributed server isn't ready
    /// (`ServerConnection.http`, `registry.tsx:209-214`).
    pub fn http(&self) -> Option<&HttpBase> {
        match self {
            ServerConn::Sidecar { http, .. } | ServerConn::Http { http, .. } => Some(http),
            ServerConn::Plugin { status: PluginStatus::Ready { http }, .. } => Some(http),
            ServerConn::Plugin { .. } => None,
        }
    }

    pub fn display_name(&self) -> Option<&str> {
        match self {
            ServerConn::Sidecar { display_name, .. } | ServerConn::Http { display_name, .. } | ServerConn::Plugin { display_name, .. } => display_name.as_deref(),
        }
    }

    /// The badge a row shows beside the name (`WSL`, `SSH`).
    pub fn label(&self) -> Option<&str> {
        match self {
            ServerConn::Sidecar { label, .. } | ServerConn::Http { label, .. } | ServerConn::Plugin { label, .. } => label.as_deref(),
        }
    }

    /// The plugin re-resolves the endpoint (a tunnel), so the connection may drop and return.
    pub fn managed(&self) -> bool {
        matches!(self, ServerConn::Plugin { managed: true, .. })
    }

    /// Whether this connection is the app's own local ("This computer") server: a built-in
    /// sidecar whose endpoint is empty (fixture) or loopback. False when `--server` or
    /// `OPENCODE_SERVER_URL` binds the primary slot to a remote host.
    pub fn is_local_builtin(&self) -> bool {
        matches!(self, ServerConn::Sidecar { http, .. } if http.url.is_empty() || loopback_origin(&http.url).is_some())
    }

    /// `ServerConnection.local(conn, ownUrl)` (`registry.tsx:216-227`): the local sidecar, or an
    /// HTTP server on the same loopback port as the app's own. A primary slot pointed at a remote
    /// host (`--server`, `OPENCODE_SERVER_URL`) is never local; other loopback ports may be a WSL
    /// server, a tunnel or a container with its own filesystem, so they aren't.
    pub fn local(&self, own_url: Option<&str>) -> bool {
        if self.is_local_builtin() {
            return true;
        }
        let (ServerConn::Http { http, .. }, Some(own)) = (self, own_url) else { return false };
        loopback_origin(&http.url).is_some_and(|origin| Some(origin) == loopback_origin(own))
    }

    /// `serverCredentials` (`runtime/server/machine.ts:96-103`).
    pub fn credentials(&self) -> Credentials {
        match self {
            ServerConn::Plugin { status, .. } => Credentials { controller: String::new(), auth: status.http().map(HttpBase::credentials) },
            ServerConn::Http { http, .. } => Credentials { controller: http.credentials(), auth: Some(http.credentials()) },
            ServerConn::Sidecar { http, .. } => Credentials { controller: String::new(), auth: Some(http.credentials()) },
        }
    }
}

/// What a server's controller is bound to (`ServerCredentials`, `machine.ts:4-13`). An HTTP
/// controller keeps the endpoint it started with (`controller` is its credentials), so new
/// credentials need a new one; the sidecar and contributed servers move their transport in place
/// (`controller` is empty). `auth` is what health checks probe; None while a plugin server isn't
/// ready.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Credentials {
    pub controller: String,
    pub auth: Option<String>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("controller", &if self.controller.is_empty() { "" } else { "[REDACTED]" })
            .field("auth", &self.auth.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// `serverName` (`registry.tsx:21-27`): the custom name, else the address without its scheme.
pub fn server_name(conn: &ServerConn, ignore_display_name: bool) -> String {
    if let Some(name) = conn.display_name().filter(|_| !ignore_display_name) {
        return name.to_owned();
    }
    let url = conn.http().map(|h| h.url.as_str()).unwrap_or("");
    url.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_owned()
}

/// What switchers and titles call a server (`serverLabel`, `registry.tsx:29-39`, and
/// `servers.label`, `:325-331`): its custom name; for the app's own server, the hostname it last
/// reported or `this_computer`; for others, the address.
pub fn server_label(conn: &ServerConn, current: bool, hostname: Option<&str>, this_computer: &str) -> String {
    if let Some(name) = conn.display_name() {
        return name.to_owned();
    }
    if current {
        return hostname.filter(|h| !h.is_empty()).unwrap_or(this_computer).to_owned();
    }
    server_name(conn, false)
}

/// The name a list row shows beside its item: none for the app's own server or when it is the
/// only one (`servers.tag`, `registry.tsx:356-359`).
pub fn server_tag(all: usize, current: bool, label: impl FnOnce() -> String) -> Option<String> {
    (all >= 2 && !current).then(label)
}

/// "This computer" beside the app's own server, unless its name already says it
/// (`servers.hint`, `registry.tsx:360-365`).
pub fn server_hint(current: bool, label: &str, this_computer: &str) -> Option<String> {
    (current && label != this_computer).then(|| this_computer.to_owned())
}

/// A saved HTTP server as `server.list` keeps it (`ServerHttp`, `persistence.ts:11-30`): a bare
/// address and a bare `{ url, password }` from older builds read as one too.
pub fn http_from_json(v: &Value) -> Option<ServerConn> {
    if let Some(url) = v.as_str() {
        return ServerConn::http_server(url);
    }
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let nonempty = |v: &Value| v.as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
    let http = if v.get("http").is_some() { &v["http"] } else { v };
    let url = normalize_server_url(http["url"].as_str()?)?;
    let http = HttpBase { url, username: nonempty(&http["username"]), password: text(&http["password"]) };
    Some(ServerConn::Http { http, auth_token: v["authToken"].as_bool(), display_name: text(&v["displayName"]), label: text(&v["label"]) })
}

/// The inverse of [`http_from_json`] for an HTTP server; None for the others, which no file keeps.
pub fn http_to_json(conn: &ServerConn) -> Option<Value> {
    let ServerConn::Http { http, auth_token, display_name, label } = conn else { return None };
    Some(saved_http_json(&http.url, http.username.as_deref(), http.password.as_deref(), display_name.as_deref(), label.as_deref(), *auth_token))
}

/// The saved HTTP record shared by the desktop list and the connection registry.
pub fn saved_http_json(url: &str, username: Option<&str>, password: Option<&str>, display_name: Option<&str>, label: Option<&str>, auth_token: Option<bool>) -> Value {
    let mut base = json!({ "url": url });
    if let Some(u) = username.map(str::trim).filter(|u| !u.is_empty()) {
        base["username"] = json!(u);
    }
    if let Some(p) = password {
        base["password"] = json!(p);
    }
    let mut v = json!({ "type": "http", "http": base });
    if let Some(t) = auth_token {
        v["authToken"] = json!(t);
    }
    if let Some(n) = display_name {
        v["displayName"] = json!(n);
    }
    if let Some(l) = label {
        v["label"] = json!(l);
    }
    v
}
