//! The servers the app knows, as plain values (`runtime/server/registry.tsx`, `persistence.ts`):
//! each [`ServerConn`]'s key, endpoint and credentials, which of them is this computer's, the
//! names lists show, and how saved HTTP servers serialize.

use std::collections::HashSet;

use opencode_kit::json::__serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientBool, StrictLenientString, lenient_arms, strict_drain_map,
    strict_drain_seq,
};
use opencode_kit::servers::key::{ServerKey, normalize_server_url};
use opencode_kit::servers::redact_url_userinfo;
pub use opencode_kit::servers::{HttpBase, loopback_origin};
use serde_json::{Value, json};

use crate::plugin_server::PluginStatus;

/// One server (`ServerConnection.Any`, `registry.tsx:151-188`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ServerConn {
    /// The app's own local service (`ServerConnection.Sidecar`, `variant: "base"`).
    Sidecar { http: HttpBase, display_name: Option<String>, label: Option<String> },
    /// A server added by address or paired over `blood-p2p` (`ServerConnection.Http`, `persistence.ts:11-17`).
    Http {
        http: HttpBase,
        auth_token: Option<bool>,
        display_name: Option<String>,
        label: Option<String>,
        worker_enabled: Option<bool>,
        relays: Option<Vec<String>>,
        p2p_device_id: Option<String>,
        worker_server_pub: Option<String>,
    },
    /// A server a plugin contributes (`ServerConnection.Plugin`, `registry.tsx:168-183`).
    Plugin { key: ServerKey, plugin: String, status: PluginStatus, managed: bool, display_name: Option<String>, label: Option<String> },
}

impl ServerConn {
    pub fn http_server(url: &str) -> Option<ServerConn> {
        Some(ServerConn::Http {
            http: HttpBase::new(normalize_server_url(url)?),
            auth_token: None,
            display_name: None,
            label: None,
            worker_enabled: None,
            relays: None,
            p2p_device_id: None,
            worker_server_pub: None,
        })
    }

    pub fn is_p2p(&self) -> bool {
        self.p2p_pub().is_some()
    }

    pub fn p2p_pub(&self) -> Option<[u8; 32]> {
        self.http().and_then(|h| opencode_kit::client::parse_p2p_url(&h.url))
    }

    pub fn relays(&self) -> &[String] {
        match self {
            ServerConn::Http { relays: Some(r), .. } => r.as_slice(),
            _ => &[],
        }
    }

    pub fn p2p_device_id(&self) -> Option<&str> {
        match self {
            ServerConn::Http { p2p_device_id, .. } => p2p_device_id.as_deref(),
            _ => None,
        }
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
            ServerConn::Sidecar { display_name, .. } | ServerConn::Http { display_name, .. } | ServerConn::Plugin { display_name, .. } => {
                display_name.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }

    /// The badge a row shows beside the name (`WSL`, `SSH`).
    pub fn label(&self) -> Option<&str> {
        match self {
            ServerConn::Sidecar { label, .. } | ServerConn::Http { label, .. } | ServerConn::Plugin { label, .. } => {
                label.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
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
    /// HTTP server on the same loopback endpoint as the app's own. A primary slot pointed at a
    /// remote host (`--server`, `OPENCODE_SERVER_URL`) is never local; other loopback ports or
    /// subpaths may be a WSL server, a tunnel or a container with its own filesystem, so they
    /// aren't.
    pub fn local(&self, own_url: Option<&str>) -> bool {
        if self.is_local_builtin() {
            return true;
        }
        let (ServerConn::Http { http, .. }, Some(own)) = (self, own_url) else { return false };
        same_loopback_endpoint(&http.url, own)
    }

    /// `serverCredentials` (`runtime/server/machine.ts:96-103`).
    pub fn credentials(&self) -> Credentials {
        match self {
            ServerConn::Plugin { status, .. } => Credentials { controller: String::new(), auth: status.http().map(HttpBase::credentials) },
            ServerConn::Http { http, relays, .. } => {
                let mut cred = http.credentials();
                if let Some(list) = relays.as_deref().filter(|r| !r.is_empty()) {
                    cred.push('\0');
                    cred.push_str(&list.join(","));
                }
                Credentials { controller: cred.clone(), auth: Some(cred) }
            }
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

/// Whether two server URLs share the same loopback origin and post-authority suffix (path, query,
/// and fragment), keeping distinct subpaths on one loopback port isolated.
pub(crate) fn same_loopback_endpoint(a: &str, b: &str) -> bool {
    let (Some(na), Some(nb)) = (normalize_server_url(a), normalize_server_url(b)) else {
        return false;
    };
    fn suffix(url: &str) -> &str {
        let Some((_, rest)) = url.split_once("://") else { return "" };
        rest.find(['/', '?', '#']).map_or("", |i| &rest[i..])
    }
    suffix(&na) == suffix(&nb)
        && loopback_origin(&na).is_some_and(|origin| Some(origin) == loopback_origin(&nb))
}

/// `serverName` (`registry.tsx:21-27`): the custom name, else the redacted address (or key)
/// without its scheme.
pub fn server_name(conn: &ServerConn, ignore_display_name: bool) -> String {
    if !ignore_display_name
        && let Some(name) = conn.display_name()
    {
        return name.to_owned();
    }
    let key;
    let raw = match conn.http() {
        Some(h) => h.url.as_str(),
        None => {
            key = conn.key();
            key.as_str()
        }
    };
    if let Some(hex) = raw.strip_prefix("p2p://") {
        let short = hex.get(..8).unwrap_or(hex);
        return format!("p2p · {short}");
    }
    let redacted = redact_url_userinfo(raw);
    let stripped: &str = match redacted.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") => rest,
        _ => &redacted,
    };
    stripped.trim_end_matches('/').to_owned()
}

/// What switchers and titles call a server (`serverLabel`, `registry.tsx:29-39`, and
/// `servers.label`, `:325-331`): its custom name; for the app's own server, the hostname it last
/// reported or `this_computer`; for others, the address.
pub fn server_label(conn: &ServerConn, current: bool, hostname: Option<&str>, this_computer: &str) -> String {
    if let Some(name) = conn.display_name() {
        return name.to_owned();
    }
    if current {
        return hostname.map(str::trim).filter(|h| !h.is_empty()).unwrap_or(this_computer).to_owned();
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

/// A saved HTTP or `p2p://` server as `server.list` keeps it (`ServerHttp`, `persistence.ts:11-30`):
/// a bare address and a bare `{ url, password }` from older builds read as one too.
pub fn http_from_json(v: &Value) -> Option<ServerConn> {
    if let Some(url) = v.as_str() {
        return ServerConn::http_server(url);
    }
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let nonempty = |v: &Value| v.as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
    let http = if v.get("http").is_some() { &v["http"] } else { v };
    let url = normalize_server_url(http["url"].as_str()?)?;
    let http = HttpBase { url, username: nonempty(&http["username"]), password: text(&http["password"]) };
    let relays = v.get("relays").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    }).filter(|r| !r.is_empty());
    Some(ServerConn::Http {
        http,
        auth_token: v["authToken"].as_bool(),
        display_name: text(&v["displayName"]),
        label: text(&v["label"]),
        worker_enabled: v["workerEnabled"].as_bool(),
        relays,
        p2p_device_id: nonempty(&v["p2pDeviceId"]),
        worker_server_pub: nonempty(&v["workerServerPub"]),
    })
}

/// The inverse of [`http_from_json`] for an HTTP or `p2p://` server; None for the others, which no file keeps.
pub fn http_to_json(conn: &ServerConn) -> Option<Value> {
    let ServerConn::Http {
        http,
        auth_token,
        display_name,
        label,
        worker_enabled,
        relays,
        p2p_device_id,
        worker_server_pub,
    } = conn
    else {
        return None;
    };
    Some(saved_http_json(
        &http.url,
        http.username.as_deref(),
        http.password.as_deref(),
        display_name.as_deref(),
        label.as_deref(),
        *auth_token,
        *worker_enabled,
        relays.as_deref(),
        p2p_device_id.as_deref(),
        worker_server_pub.as_deref(),
    ))
}

/// The saved HTTP / `p2p://` record shared by the desktop list and the connection registry.
#[allow(clippy::too_many_arguments)]
pub fn saved_http_json(
    url: &str,
    username: Option<&str>,
    password: Option<&str>,
    display_name: Option<&str>,
    label: Option<&str>,
    auth_token: Option<bool>,
    worker_enabled: Option<bool>,
    relays: Option<&[String]>,
    p2p_device_id: Option<&str>,
    worker_server_pub: Option<&str>,
) -> Value {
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
    if let Some(w) = worker_enabled {
        v["workerEnabled"] = json!(w);
    }
    if let Some(r) = relays.filter(|r| !r.is_empty()) {
        v["relays"] = json!(r);
    }
    if let Some(id) = p2p_device_id.map(str::trim).filter(|s| !s.is_empty()) {
        v["p2pDeviceId"] = json!(id);
    }
    if let Some(pub_hex) = worker_server_pub.map(str::trim).filter(|s| !s.is_empty()) {
        v["workerServerPub"] = json!(pub_hex);
    }
    v
}

#[derive(Default)]
struct WireHttpBase {
    url: Option<String>,
    username: Option<String>,
    password: Option<String>,
}

struct StrictOptHttpBase(Option<WireHttpBase>);

impl<'de> Deserialize<'de> for StrictOptHttpBase {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictOptHttpBase, StrictOptHttpBase(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(StrictOptHttpBase(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut base = WireHttpBase::default();
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "url" => base.url = map.next_value::<StrictLenientString>()?.0,
                        "username" => base.username = map.next_value::<StrictLenientString>()?.0,
                        "password" => base.password = map.next_value::<StrictLenientString>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                Ok(StrictOptHttpBase(Some(base)))
            }
        }
        d.deserialize_any(V)
    }
}

struct StrictOptStringVec(Option<Vec<String>>);

impl<'de> Deserialize<'de> for StrictOptStringVec {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictOptStringVec, StrictOptStringVec(None));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(StrictOptStringVec(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element::<StrictLenientString>()? {
                    if let Some(s) = item.0.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        out.push(s.to_owned());
                    }
                }
                Ok(StrictOptStringVec((!out.is_empty()).then_some(out)))
            }
        }
        d.deserialize_any(V)
    }
}

struct WireHttpServer(Option<ServerConn>);

impl<'de> Deserialize<'de> for WireHttpServer {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireHttpServer;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireHttpServer(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireHttpServer(None)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(WireHttpServer(None)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(WireHttpServer(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(WireHttpServer(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(WireHttpServer(None)) }
            fn visit_str<E: de::Error>(self, url: &str) -> Result<Self::Value, E> {
                Ok(WireHttpServer(ServerConn::http_server(url)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireHttpServer(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut has_http_key = false;
                let mut nested_http = None;
                let mut top_base = WireHttpBase::default();
                let mut auth_token = None;
                let mut display_name = None;
                let mut label = None;
                let mut worker_enabled = None;
                let mut relays = None;
                let mut p2p_device_id = None;
                let mut worker_server_pub = None;
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "http" => {
                            has_http_key = true;
                            nested_http = map.next_value::<StrictOptHttpBase>()?.0;
                        }
                        "url" => top_base.url = map.next_value::<StrictLenientString>()?.0,
                        "username" => top_base.username = map.next_value::<StrictLenientString>()?.0,
                        "password" => top_base.password = map.next_value::<StrictLenientString>()?.0,
                        "authToken" => auth_token = map.next_value::<StrictLenientBool>()?.0,
                        "displayName" => display_name = map.next_value::<StrictLenientString>()?.0,
                        "label" => label = map.next_value::<StrictLenientString>()?.0,
                        "workerEnabled" => worker_enabled = map.next_value::<StrictLenientBool>()?.0,
                        "relays" => relays = map.next_value::<StrictOptStringVec>()?.0,
                        "p2pDeviceId" => p2p_device_id = map.next_value::<StrictLenientString>()?.0,
                        "workerServerPub" => worker_server_pub = map.next_value::<StrictLenientString>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                let base = if has_http_key {
                    let Some(nested) = nested_http else {
                        return Ok(WireHttpServer(None));
                    };
                    nested
                } else {
                    top_base
                };
                let Some(url) = base.url.as_deref().and_then(normalize_server_url) else {
                    return Ok(WireHttpServer(None));
                };
                let username = base
                    .username
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned);
                let p2p_device_id = p2p_device_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned);
                let worker_server_pub = worker_server_pub
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned);
                let http = HttpBase { url, username, password: base.password };
                Ok(WireHttpServer(Some(ServerConn::Http {
                    http,
                    auth_token,
                    display_name,
                    label,
                    worker_enabled,
                    relays,
                    p2p_device_id,
                    worker_server_pub,
                })))
            }
        }
        d.deserialize_any(V)
    }
}

struct WireServerList(Vec<ServerConn>);

impl<'de> Deserialize<'de> for WireServerList {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireServerList, WireServerList(Vec::new()));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(WireServerList(Vec::new()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                let mut seen = HashSet::new();
                while let Some(WireHttpServer(conn)) = seq.next_element::<WireHttpServer>()? {
                    if let Some(conn) = conn
                        && seen.insert(conn.key())
                    {
                        out.push(conn);
                    }
                }
                Ok(WireServerList(out))
            }
        }
        d.deserialize_any(V)
    }
}

/// Streams `opencode.global.dat`'s `"server"` row directly into saved HTTP [`ServerConn`] entries
/// from its `"list"` array without building an intermediate `serde_json::Value` DOM.
pub fn parse_server_list_str(raw: &str) -> Vec<ServerConn> {
    struct V;
    impl<'de> Visitor<'de> for V {
        lenient_arms!(Vec<ServerConn>, Vec::new());
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            strict_drain_seq(seq)?;
            Ok(Vec::new())
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut list = Vec::new();
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                if &*key == "list" {
                    list = map.next_value::<WireServerList>()?.0;
                } else {
                    map.next_value::<StrictIgnored>()?;
                }
            }
            Ok(list)
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(V) {
        Ok(list) if de.end().is_ok() => list,
        _ => Vec::new(),
    }
}
