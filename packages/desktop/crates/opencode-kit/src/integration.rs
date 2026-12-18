//! The server's integrations (`/api/integration`): model providers and services that connect
//! with an API key, a browser sign-in, a command or an external login, the accounts they hold
//! (`/api/credential`), and the MCP servers of a location (`/api/mcp`). Requests here keep the
//! server's own error message (`{ message }`), as Desktop's `formatServerError` shows it.

use std::time::Duration;

use serde_json::{Value, json};

use crate::client::{Server, encode_component};

/// One integration as the server lists it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Integration {
    pub id: String,
    pub name: String,
    pub methods: Vec<Method>,
    pub connections: Vec<Connection>,
    /// `metadata.source`: `"mcp"` for an MCP server's sign-in.
    pub source: Option<String>,
    /// Experimental (`experimental.status`): a sign-in the integration needs while it has no
    /// connection to carry the status, such as a company identity nobody has signed in to yet.
    pub status: Option<Box<ConnectionStatus>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodKind {
    Env,
    Key,
    Oauth,
    Command,
    External,
}

/// A way to connect (`IntegrationMethod`).
#[derive(Clone, Debug, PartialEq)]
pub struct Method {
    pub kind: MethodKind,
    /// None for a key method and environment variables.
    pub id: Option<String>,
    pub label: Option<String>,
    pub form: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    String,
    Number,
    Integer,
    Boolean,
    Multiselect,
    /// A link to open in the browser, finished by "I finished".
    External { url: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct FieldOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

/// One condition of a field's `when`: the field applies while every condition holds.
#[derive(Clone, Debug, PartialEq)]
pub struct When {
    pub key: String,
    pub equal: bool,
    pub value: Value,
}

/// One question of a method's form (`FormField`).
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub key: String,
    pub kind: FieldKind,
    pub title: Option<String>,
    pub description: Option<String>,
    pub required: bool,
    pub hidden: bool,
    pub custom: bool,
    pub placeholder: Option<String>,
    pub default: Option<Value>,
    pub options: Vec<FieldOption>,
    pub when: Vec<When>,
    pub min_items: Option<usize>,
    pub max_items: Option<usize>,
}

/// A connection the integration has: a stored credential (an account) or an environment variable.
#[derive(Clone, Debug, PartialEq)]
pub struct Connection {
    pub credential: bool,
    /// The credential's id, or the variable's name.
    pub id: String,
    /// The account's label, or `$NAME` for a variable.
    pub label: String,
    /// `key`, `oauth` or `external` for a credential.
    pub method: String,
    /// Set when the connection needs a fresh sign-in.
    pub status: Option<ConnectionStatus>,
    /// Experimental: the configured identity this sign-in belongs to (`experimental.identity`),
    /// shared by every provider and MCP server that uses it.
    pub identity: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionStatus {
    pub message: String,
    pub url: Option<String>,
}

/// A browser sign-in the server opened (`IntegrationAttempt`).
#[derive(Clone, Debug, PartialEq)]
pub struct Authorization {
    pub attempt: String,
    pub url: String,
    pub instructions: String,
    /// The browser hands back a code to paste, rather than finishing on its own.
    pub code: bool,
    /// The sign-in also takes the redirect URL pasted from the browser.
    pub paste: bool,
    /// A note the provider wants shown while the user signs in, such as terms that apply.
    pub notice: Option<String>,
    pub created: i64,
    pub expires: i64,
}

/// How a browser sign-in or a command stands (`IntegrationAttemptStatus`).
#[derive(Clone, Debug, PartialEq)]
pub enum AttemptStatus {
    /// A command's latest output comes with it.
    Pending(String),
    Complete,
    Failed(String),
    Expired,
}

/// An MCP server of a location (`McpServer`).
#[derive(Clone, Debug, PartialEq)]
pub struct McpServer {
    pub name: String,
    pub status: McpStatus,
    pub integration: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum McpStatus {
    Connected,
    Pending,
    Disabled,
    Failed(String),
    NeedsAuth(String),
}

impl McpStatus {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Pending => "pending",
            Self::Disabled => "disabled",
            Self::Failed(_) => "failed",
            Self::NeedsAuth(_) => "needs_auth",
        }
    }
}

impl Integration {
    /// The methods the dialog offers, as the TUI orders them: sign-ins first, API keys last
    /// (`connectMethods`). Environment variables connect nothing from here.
    pub fn connect_methods(&self) -> Vec<Method> {
        let count = self.methods.iter().filter(|m| m.kind != MethodKind::Env).count();
        let mut out = Vec::with_capacity(count);
        out.extend(
            self.methods
                .iter()
                .filter(|m| !matches!(m.kind, MethodKind::Env | MethodKind::Key))
                .cloned(),
        );
        out.extend(self.methods.iter().filter(|m| m.kind == MethodKind::Key).cloned());
        out
    }

    /// The stored credentials, the active one first, as the server lists them.
    pub fn accounts(&self) -> Vec<&Connection> {
        self.connections.iter().filter(|c| c.credential).collect()
    }

    /// The sign-in of an identity among the accounts, if any: an identity has only that one.
    pub fn identity_account(&self) -> Option<&Connection> {
        self.connections
            .iter()
            .find(|c| c.credential && c.identity.as_deref().is_some_and(|id| !id.is_empty()))
    }
}

impl Method {
    /// The key method's label, or "API key" when the server names it nothing.
    pub fn title(&self) -> String {
        self.label.clone().unwrap_or_else(|| if self.kind == MethodKind::Key { "API key".into() } else { String::new() })
    }
}

fn s(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().map(str::to_owned)
}

fn list(v: &Value) -> &[Value] {
    v["data"].as_array().or_else(|| v.as_array()).map_or(&[], Vec::as_slice)
}

pub fn parse_integration(v: &Value) -> Integration {
    Integration {
        id: s(v, "id").unwrap_or_default(),
        name: s(v, "name").unwrap_or_default(),
        methods: v["methods"].as_array().into_iter().flatten().filter_map(parse_method).collect(),
        connections: v["connections"].as_array().into_iter().flatten().map(parse_connection).collect(),
        source: s(&v["metadata"], "source"),
        status: connection_status(&v["experimental"]["status"]).map(Box::new),
    }
}

pub fn parse_integrations(v: &Value) -> Vec<Integration> {
    list(v).iter().map(parse_integration).collect()
}

fn parse_method(v: &Value) -> Option<Method> {
    let kind = match v["type"].as_str()? {
        "env" => MethodKind::Env,
        "key" => MethodKind::Key,
        "oauth" => MethodKind::Oauth,
        "command" => MethodKind::Command,
        "external" => MethodKind::External,
        _ => return None,
    };
    let form = v["form"].as_array().into_iter().flatten().filter_map(parse_field).collect();
    Some(Method { kind, id: s(v, "id"), label: s(v, "label"), form })
}

fn parse_field(v: &Value) -> Option<Field> {
    let kind = match v["type"].as_str()? {
        "string" => FieldKind::String,
        "number" => FieldKind::Number,
        "integer" => FieldKind::Integer,
        "boolean" => FieldKind::Boolean,
        "multiselect" => FieldKind::Multiselect,
        "external" => FieldKind::External { url: s(v, "url").unwrap_or_default() },
        _ => return None,
    };
    let options = v["options"].as_array().into_iter().flatten()
        .map(|o| FieldOption { value: s(o, "value").unwrap_or_default(), label: s(o, "label").unwrap_or_default(), description: s(o, "description") })
        .collect();
    let when = v["when"].as_array().into_iter().flatten()
        .map(|w| When { key: s(w, "key").unwrap_or_default(), equal: w["op"].as_str() != Some("neq"), value: w["value"].clone() })
        .collect();
    Some(Field {
        key: s(v, "key")?,
        kind,
        title: s(v, "title"),
        description: s(v, "description"),
        required: v["required"].as_bool().unwrap_or(false),
        hidden: v["hidden"].as_bool().unwrap_or(false),
        custom: v["custom"].as_bool().unwrap_or(false),
        placeholder: s(v, "placeholder"),
        default: v.get("default").filter(|d| !d.is_null()).cloned(),
        options,
        when,
        min_items: v["minItems"].as_u64().map(|n| n as usize),
        max_items: v["maxItems"].as_u64().map(|n| n as usize),
    })
}

fn parse_connection(v: &Value) -> Connection {
    let credential = v["type"].as_str() == Some("credential");
    let status = connection_status(&v["status"]);
    if credential {
        let identity = s(&v["experimental"], "identity").filter(|id| !id.is_empty());
        return Connection { credential, id: s(v, "id").unwrap_or_default(), label: s(v, "label").unwrap_or_default(), method: s(v, "method").unwrap_or_default(), status, identity };
    }
    let name = s(v, "name").unwrap_or_default();
    Connection { credential, label: format!("${name}"), id: name, method: String::new(), status, identity: None }
}

fn connection_status(v: &Value) -> Option<ConnectionStatus> {
    v.is_object().then(|| ConnectionStatus { message: s(v, "message").unwrap_or_default(), url: s(v, "url") })
}

pub fn parse_authorization(v: &Value) -> Authorization {
    let d = if v["data"].is_object() { &v["data"] } else { v };
    Authorization {
        attempt: s(d, "attemptID").unwrap_or_default(),
        url: s(d, "url").unwrap_or_default(),
        instructions: s(d, "instructions").unwrap_or_default(),
        code: d["mode"].as_str() == Some("code"),
        paste: d["paste"].as_bool().unwrap_or(false),
        notice: s(d, "notice").filter(|n| !n.is_empty()),
        created: d["time"]["created"].as_i64().unwrap_or(0),
        expires: d["time"]["expires"].as_i64().unwrap_or(0),
    }
}

fn parse_status(v: &Value) -> AttemptStatus {
    let d = if v["data"].is_object() { &v["data"] } else { v };
    match d["status"].as_str() {
        Some("complete") => AttemptStatus::Complete,
        Some("failed") => AttemptStatus::Failed(s(d, "message").unwrap_or_default()),
        Some("expired") => AttemptStatus::Expired,
        _ => AttemptStatus::Pending(s(d, "message").unwrap_or_default()),
    }
}

pub fn parse_mcp(v: &Value) -> Vec<McpServer> {
    list(v).iter().map(|m| {
        let st = &m["status"];
        let error = s(st, "error").unwrap_or_default();
        let status = match st["status"].as_str() {
            Some("connected") => McpStatus::Connected,
            Some("disabled") => McpStatus::Disabled,
            Some("failed") => McpStatus::Failed(error),
            Some("needs_auth") => McpStatus::NeedsAuth(error),
            _ => McpStatus::Pending,
        };
        McpServer { name: s(m, "name").unwrap_or_default(), status, integration: s(m, "integrationID") }
    }).collect()
}

/// `?location[directory]=…`, or nothing for the server's default location.
pub fn location_query(dir: Option<&str>) -> String {
    dir.filter(|d| !d.is_empty()).map_or_else(String::new, |d| format!("?location%5Bdirectory%5D={}", encode_component(d)))
}

/// Appends `location[directory]=…` to `path` unless it is already present or `dir` is empty.
pub fn with_location_query(path: &str, dir: Option<&str>) -> String {
    let Some(dir) = dir.filter(|d| !d.is_empty()) else {
        return path.to_owned();
    };
    if path.contains("location[directory]=") || path.contains("location%5Bdirectory%5D=") {
        return path.to_owned();
    }
    let sep = if path.contains('?') { '&' } else { '?' };
    format!("{path}{sep}location%5Bdirectory%5D={}", encode_component(dir))
}

impl Server {
    /// A request whose failure says what the server said (`{ message }`), else its status.
    pub async fn call(&self, method: &'static str, path: &str, body: Option<Value>) -> Result<Value, String> {
        self.call_within(method, path, body, Duration::from_secs(30)).await
    }

    /// [`Self::call`], waiting up to `timeout` for the answer (a model's reply can take minutes).
    pub async fn call_within(&self, method: &'static str, path: &str, body: Option<Value>, timeout: Duration) -> Result<Value, String> {
        // A DELETE here never carries a body.
        let body = body.filter(|_| method != "DELETE").map(|b| b.to_string().into_bytes());
        let answer = self.exchange(method, path, body.as_deref(), Some(timeout), &[]).await.and_then(|a| a.json(method, path));
        answer.map(|(v, ..)| v).map_err(|e| match e.kind {
            crate::wire_error::WireKind::Status { message: Some(m), .. } => m,
            _ => e.to_string(),
        })
    }

    /// Sends a plugin API request (`Server:RequestAsync`, `Server:RpcAsync`, `Server:PairAsync`)
    /// with optional workspace directory scope, filtered custom headers, and explicit timeout.
    /// Returns `Ok((status, json, text))` for any HTTP response (including non-2xx statuses) or
    /// `Err(message)` on transport failure.
    pub async fn plugin_request(
        &self,
        method: &'static str,
        path: &str,
        body: Option<Value>,
        directory: Option<&str>,
        headers: &[(String, String)],
        timeout: Option<Duration>,
    ) -> Result<(u16, Option<Value>, String), String> {
        let path = with_location_query(path, directory);
        // Match `session_ops.rs` (`write_form`), `packages/client/src/solid/data.ts:201`, and
        // `packages/server/src/location.ts:94`: percent-encode `x-opencode-directory` so Unicode
        // and `%`-containing project paths survive HTTP header transport on both Web and native.
        let encoded_dir = directory.filter(|d| !d.is_empty()).map(encode_component);
        let mut extra: Vec<(&str, &str)> = Vec::with_capacity(headers.len() + usize::from(encoded_dir.is_some()));
        if let Some(dir) = encoded_dir.as_deref() {
            extra.push(("x-opencode-directory", dir));
        }
        for (k, v) in headers {
            let name = k.trim();
            if name.is_empty()
                || name.bytes().any(|b| b <= 0x20 || b >= 0x7f || b == b':')
                || v.bytes().any(|b| b < 0x20 && b != b'\t' || b == 0x7f)
            {
                continue;
            }
            // Never let plugins overwrite auth, cookies, host, hop-by-hop framing, internal
            // x-opencode-* headers, or content-type on JSON-sending methods (avoiding duplicates).
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("x-opencode-")
                || matches!(
                    lower.as_str(),
                    "authorization"
                        | "proxy-authorization"
                        | "cookie"
                        | "host"
                        | "content-length"
                        | "transfer-encoding"
                        | "connection"
                        | "proxy-connection"
                        | "keep-alive"
                        | "te"
                        | "trailer"
                        | "upgrade"
                        | "expect"
                )
            {
                continue;
            }
            let sends_json_ct = matches!(method, "POST" | "PUT" | "PATCH") || (method == "DELETE" && body.is_some());
            if sends_json_ct && lower == "content-type" {
                continue;
            }
            extra.push((name, v.as_str()));
        }
        let body_bytes = body.filter(|_| method != "GET" && method != "HEAD").map(|b| b.to_string().into_bytes());
        let base_path = path.split('?').next().unwrap_or(&path);
        // `/btw` (`POST /api/session/:id/generate`, `opencode#67674`) relies on the server/provider
        // timeouts rather than a fixed client deadline unless the caller passed one explicitly.
        let effective_timeout = match timeout {
            Some(d) => Some(d),
            None if method == "POST" && base_path.starts_with("/api/session/") && base_path.ends_with("/generate") => None,
            None if method == "GET" => Some(Duration::from_secs(30)),
            None => Some(Duration::from_secs(600)),
        };
        let answer = self
            .exchange(method, &path, body_bytes.as_deref(), effective_timeout, &extra)
            .await
            .map_err(|e| e.to_string())?;
        let status = answer.status;
        let text = String::from_utf8_lossy(&answer.body).into_owned();
        let json = crate::json::from_slice::<Value>(&answer.body).ok();
        Ok((status, json, text))
    }

    pub async fn integrations(&self, dir: Option<&str>) -> Result<Vec<Integration>, String> {
        self.call("GET", &format!("/api/integration{}", location_query(dir)), None).await.map(|v| parse_integrations(&v))
    }

    pub async fn integration(&self, id: &str, dir: Option<&str>) -> Result<Integration, String> {
        self.call("GET", &format!("/api/integration/{}{}", encode_component(id), location_query(dir)), None).await.map(|v| parse_integration(&v["data"]))
    }

    fn connect_path(id: &str, tail: &str, dir: Option<&str>) -> String {
        format!("/api/integration/{}/connect/{tail}{}", encode_component(id), location_query(dir))
    }

    /// Saves an API key (`connect/key`), with the method form's answer.
    pub async fn connect_key(&self, id: &str, dir: Option<&str>, key: &str, answer: Option<&Value>) -> Result<(), String> {
        let mut body = json!({ "key": key });
        if let Some(a) = answer { body["answer"] = a.clone(); }
        self.call("POST", &Self::connect_path(id, "key", dir), Some(body)).await.map(|_| ())
    }

    /// Records an external login (`connect/external`), which the server checks itself.
    pub async fn connect_external(&self, id: &str, dir: Option<&str>, method: &str, answer: Option<&Value>) -> Result<(), String> {
        let mut body = json!({ "methodID": method });
        if let Some(a) = answer { body["answer"] = a.clone(); }
        self.call("POST", &Self::connect_path(id, "external", dir), Some(body)).await.map(|_| ())
    }

    /// Starts a browser sign-in (`connect/oauth`).
    pub async fn oauth_connect(&self, id: &str, dir: Option<&str>, method: &str, answer: Option<&Value>) -> Result<Authorization, String> {
        let mut body = json!({ "methodID": method });
        if let Some(a) = answer { body["answer"] = a.clone(); }
        self.call("POST", &Self::connect_path(id, "oauth", dir), Some(body)).await.map(|v| parse_authorization(&v))
    }

    pub async fn oauth_status(&self, id: &str, attempt: &str, dir: Option<&str>) -> Result<AttemptStatus, String> {
        self.call("GET", &Self::connect_path(id, &format!("oauth/{}", encode_component(attempt)), dir), None).await.map(|v| parse_status(&v))
    }

    /// Finishes a sign-in with the code the browser gave (`…/complete`).
    pub async fn oauth_complete(&self, id: &str, attempt: &str, dir: Option<&str>, code: &str) -> Result<(), String> {
        self.call("POST", &Self::connect_path(id, &format!("oauth/{}/complete", encode_component(attempt)), dir), Some(json!({ "code": code }))).await.map(|_| ())
    }

    pub async fn oauth_cancel(&self, id: &str, attempt: &str, dir: Option<&str>) -> Result<(), String> {
        self.call("DELETE", &Self::connect_path(id, &format!("oauth/{}", encode_component(attempt)), dir), None).await.map(|_| ())
    }

    /// Runs a sign-in command on the server (`connect/command`); its attempt id comes back.
    pub async fn command_connect(&self, id: &str, dir: Option<&str>, method: &str) -> Result<String, String> {
        self.call("POST", &Self::connect_path(id, "command", dir), Some(json!({ "methodID": method })))
            .await
            .map(|v| v["data"]["attemptID"].as_str().unwrap_or_default().to_owned())
    }

    pub async fn command_status(&self, id: &str, attempt: &str, dir: Option<&str>) -> Result<AttemptStatus, String> {
        self.call("GET", &Self::connect_path(id, &format!("command/{}", encode_component(attempt)), dir), None).await.map(|v| parse_status(&v))
    }

    pub async fn command_cancel(&self, id: &str, attempt: &str, dir: Option<&str>) -> Result<(), String> {
        self.call("DELETE", &Self::connect_path(id, &format!("command/{}", encode_component(attempt)), dir), None).await.map(|_| ())
    }

    /// Forgets a stored credential (`DELETE /api/credential/:id`).
    pub async fn credential_remove(&self, credential: &str) -> Result<(), String> {
        self.call("DELETE", &format!("/api/credential/{}", encode_component(credential)), None).await.map(|_| ())
    }

    /// Makes a stored credential its integration's active account.
    pub async fn credential_activate(&self, credential: &str) -> Result<(), String> {
        self.call("POST", &format!("/api/credential/{}/activate", encode_component(credential)), None).await.map(|_| ())
    }

    pub async fn credential_rename(&self, credential: &str, label: &str) -> Result<(), String> {
        self.call("PATCH", &format!("/api/credential/{}", encode_component(credential)), Some(json!({ "label": label }))).await.map(|_| ())
    }

    pub async fn mcp_app_resource(&self, server: &str, dir: Option<&str>, session_id: &str, uri: &str) -> Result<Value, String> {
        let path = format!("/api/experimental/mcp/{}/app/resource{}", encode_component(server), location_query(dir));
        let body = json!({"sessionID": session_id, "uri": uri});
        // Only the app's own document bypasses interactive resource permissions.
        let timeout = if uri.starts_with("ui://") { 30 } else { 1800 };
        self.call_within("POST", &path, Some(body), Duration::from_secs(timeout)).await.map(|mut v| v["data"].take())
    }

    pub async fn mcp_app_call(&self, server: &str, dir: Option<&str>, session_id: &str, name: &str, arguments: Value) -> Result<Value, String> {
        let path = format!("/api/experimental/mcp/{}/app/call{}", encode_component(server), location_query(dir));
        let body = json!({"sessionID": session_id, "name": name, "arguments": arguments});
        self.call_within("POST", &path, Some(body), Duration::from_secs(1800)).await.map(|mut v| v["data"].take())
    }

    pub async fn mcp_servers(&self, dir: Option<&str>) -> Result<Vec<McpServer>, String> {
        self.call("GET", &format!("/api/mcp{}", location_query(dir)), None).await.map(|v| parse_mcp(&v))
    }

    /// Connects (`enabled`) or disconnects an MCP server of a location
    /// (`MCP_TOGGLE_TIMEOUT_MS = 60_000`, `packages/app/src/providers/connect/mcp-machine.ts:2`).
    /// Searches the server's bundled/cached models.dev catalog for chat model autocomplete
    /// (`GET /api/experimental/model/catalog`).
    pub async fn search_model_catalog(&self, query: &str) -> Result<Vec<CatalogModel>, String> {
        let q = query.trim();
        let path = if q.is_empty() {
            "/api/experimental/model/catalog".to_owned()
        } else {
            format!("/api/experimental/model/catalog?q={}", encode_component(q))
        };
        let value = self.call("GET", &path, None).await?;
        let Some(arr) = value.as_array() else { return Ok(Vec::new()) };
        Ok(arr
            .iter()
            .filter_map(|item| {
                Some(CatalogModel {
                    id: item["id"].as_str()?.to_owned(),
                    name: item["name"].as_str()?.to_owned(),
                    provider: item["provider"].as_str()?.to_owned(),
                    context: u32::try_from(item["context"].as_u64()?).ok()?,
                    output: u32::try_from(item["output"].as_u64()?).ok()?,
                    tools: item["tools"].as_bool().unwrap_or(false),
                    images: item["images"].as_bool().unwrap_or(false),
                    reasoning: item["reasoning"].as_bool().unwrap_or(false),
                })
            })
            .collect())
    }

    /// Adds a custom OpenAI- or Anthropic-compatible provider to global config and stores its
    /// optional API key as a credential (`POST /api/experimental/provider/custom`).
    pub async fn create_custom_provider(&self, dir: Option<&str>, input: &CustomProviderInput) -> Result<(), String> {
        let mut body = serde_json::Map::with_capacity(8);
        body.insert("id".into(), Value::String(input.id.clone()));
        body.insert("name".into(), Value::String(input.name.clone()));
        body.insert("package".into(), Value::String(input.package.to_owned()));
        body.insert("baseURL".into(), Value::String(input.base_url.clone()));
        if let Some(key) = &input.api_key {
            body.insert("apiKey".into(), Value::String(key.clone()));
        }
        if !input.headers.is_empty() {
            let mut headers = serde_json::Map::with_capacity(input.headers.len());
            for (k, v) in &input.headers {
                headers.insert(k.clone(), Value::String(v.clone()));
            }
            body.insert("headers".into(), Value::Object(headers));
        }
        if let Some(discovery) = &input.discovery {
            let mut obj = serde_json::Map::with_capacity(2);
            obj.insert("format".into(), Value::String(discovery.format.to_owned()));
            if let Some(path) = &discovery.path {
                obj.insert("path".into(), Value::String(path.clone()));
            }
            body.insert("discovery".into(), Value::Object(obj));
        }
        if !input.models.is_empty() {
            let models = input
                .models
                .iter()
                .map(|m| {
                    let mut obj = serde_json::Map::with_capacity(7);
                    obj.insert("id".into(), Value::String(m.id.clone()));
                    if let Some(name) = &m.name { obj.insert("name".into(), Value::String(name.clone())); }
                    if let Some(v) = m.context { obj.insert("context".into(), Value::from(v)); }
                    if let Some(v) = m.output { obj.insert("output".into(), Value::from(v)); }
                    if let Some(v) = m.tools { obj.insert("tools".into(), Value::Bool(v)); }
                    if let Some(v) = m.images { obj.insert("images".into(), Value::Bool(v)); }
                    if let Some(v) = m.reasoning { obj.insert("reasoning".into(), Value::Bool(v)); }
                    Value::Object(obj)
                })
                .collect();
            body.insert("models".into(), Value::Array(models));
        }
        let path = format!("/api/experimental/provider/custom{}", location_query(dir));
        self.call("POST", &path, Some(Value::Object(body))).await.map(|_| ())
    }

    pub async fn mcp_toggle(&self, name: &str, dir: Option<&str>, enabled: bool) -> Result<(), String> {
        let verb = if enabled { "connect" } else { "disconnect" };
        let path = format!("/api/experimental/mcp/{}/{verb}{}", encode_component(name), location_query(dir));
        self.call_within("POST", &path, None, Duration::from_secs(60)).await.map(|_| ())
    }
}

/// One deduplicated chat model entry returned by [`Server::search_model_catalog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub context: u32,
    pub output: u32,
    pub tools: bool,
    pub images: bool,
    pub reasoning: bool,
}

/// Gateway model discovery configuration for [`CustomProviderInput`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomDiscoveryInput {
    pub format: &'static str,
    pub path: Option<String>,
}

/// One model entry for [`Server::create_custom_provider`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomProviderModel {
    pub id: String,
    pub name: Option<String>,
    pub context: Option<u32>,
    pub output: Option<u32>,
    pub tools: Option<bool>,
    pub images: Option<bool>,
    pub reasoning: Option<bool>,
}

/// Payload for `POST /api/experimental/provider/custom`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomProviderInput {
    pub id: String,
    pub name: String,
    pub package: &'static str,
    pub base_url: String,
    pub api_key: Option<String>,
    pub headers: Vec<(String, String)>,
    pub discovery: Option<CustomDiscoveryInput>,
    pub models: Vec<CustomProviderModel>,
}
