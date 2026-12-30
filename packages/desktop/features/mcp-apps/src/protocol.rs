//! MCP Apps (`io.modelcontextprotocol/ui`) wire decoding, CSP construction, and JSON-RPC 2.0
//! helpers, matching the pre-migration `packages/session-ui/src/tools/mcp-app.ts` contract.

use std::rc::Rc;
use std::sync::Arc;

use base64::Engine as _;
use opencode_kit::model::{ToolPayload, ToolStatus};
use serde_json::{Map, Value, json};

/// Protocol version OpenCode speaks to MCP App views (extension stable spec).
pub const MCP_APP_PROTOCOL: &str = "2026-01-26";
/// Initial inline view height before the view reports `ui/notifications/size-changed`.
pub const MCP_APP_INITIAL_HEIGHT: f32 = 160.0;
/// Maximum inline view height before the view scrolls inside its own frame.
pub const MCP_APP_MAX_HEIGHT: f32 = 640.0;
/// Upper bound on a decoded MCP App HTML document (8 MiB).
pub const MAX_DOC_BYTES: usize = 8 * 1024 * 1024;
/// Upper bound on a single incoming JSON-RPC message body (1 MiB).
pub const MAX_MSG_BYTES: usize = 1024 * 1024;

/// A tool call's `metadata.mcpApp` record written by the server.
#[derive(Clone, Debug, PartialEq)]
pub struct McpAppCall {
    pub server: String,
    pub resource_uri: String,
    pub content: Vec<Map<String, Value>>,
    pub structured_content: Option<Value>,
    pub meta: Option<Map<String, Value>>,
}

impl McpAppCall {
    pub fn tool_result_json(&self) -> Value {
        let mut out = Map::new();
        out.insert(
            "content".into(),
            Value::Array(self.content.iter().cloned().map(Value::Object).collect()),
        );
        if let Some(sc) = &self.structured_content {
            out.insert("structuredContent".into(), sc.clone());
        }
        if let Some(meta) = &self.meta {
            out.insert("_meta".into(), Value::Object(meta.clone()));
        }
        Value::Object(out)
    }

    #[cfg(feature = "perf-monitor")]
    pub fn estimated_bytes(&self) -> usize {
        self.server.capacity()
            + self.resource_uri.capacity()
            + self.content.capacity() * std::mem::size_of::<Map<String, Value>>()
            + self.content.iter().map(map_bytes).sum::<usize>()
            + self.structured_content.as_ref().map_or(0, value_bytes)
            + self.meta.as_ref().map_or(0, map_bytes)
    }
}

/// One extracted view slot on a tool call (index `0` for direct calls, 0-based `toolCalls` row
/// index for Code Mode `execute` calls).
#[derive(Clone, Debug)]
pub struct ExtractedView {
    pub index: usize,
    pub call: Rc<McpAppCall>,
    pub input: Rc<Value>,
}

/// Declared and validated CSP allow-list lists from a resource's `_meta.ui.csp`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpAppCsp {
    pub connect_domains: Vec<String>,
    pub resource_domains: Vec<String>,
    pub frame_domains: Vec<String>,
    pub base_uri_domains: Vec<String>,
}

impl McpAppCsp {
    pub fn to_json(&self) -> Value {
        json!({
            "connectDomains": self.connect_domains,
            "resourceDomains": self.resource_domains,
            "frameDomains": self.frame_domains,
            "baseUriDomains": self.base_uri_domains,
        })
    }

    #[cfg(feature = "perf-monitor")]
    pub fn estimated_bytes(&self) -> usize {
        let list = |v: &[String]| std::mem::size_of_val(v) + v.iter().map(String::capacity).sum::<usize>();
        list(&self.connect_domains)
            + list(&self.resource_domains)
            + list(&self.frame_domains)
            + list(&self.base_uri_domains)
    }
}

/// A validated view document ready to load into a sandboxed `srcdoc` iframe.
#[derive(Clone, Debug)]
pub struct McpAppDocument {
    pub html: Arc<str>,
    pub border: bool,
    pub csp: McpAppCsp,
}

impl McpAppDocument {
    #[cfg(feature = "perf-monitor")]
    pub fn estimated_bytes(&self) -> usize {
        self.html.len() + self.csp.estimated_bytes()
    }
}

/// JSON-RPC 2.0 request identifier (`string` or finite `number`).
#[derive(Clone, Debug, PartialEq)]
pub enum RpcId {
    Str(String),
    Num(serde_json::Number),
}

impl RpcId {
    fn from_value(v: &Value) -> Option<Self> {
        match v {
            Value::String(s) => Some(Self::Str(s.clone())),
            Value::Number(n) if n.as_f64().is_none_or(f64::is_finite) => Some(Self::Num(n.clone())),
            _ => None,
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Str(s) => Value::String(s.clone()),
            Self::Num(n) => Value::Number(n.clone()),
        }
    }
}

/// Decoded JSON-RPC 2.0 message arriving from an MCP App iframe.
#[derive(Clone, Debug)]
pub struct RpcMessage {
    pub id: Option<RpcId>,
    pub method: String,
    pub params: Option<Value>,
}

/// Parses a `metadata.mcpApp` object leniently (wrong-typed optional fields decode as `None`),
/// moving strings, content maps, and metadata out of the owned JSON tree without cloning.
pub fn decode_call(value: Value) -> Option<McpAppCall> {
    let Value::Object(mut obj) = value else {
        return None;
    };
    let Value::String(server) = obj.remove("server")? else {
        return None;
    };
    let Value::String(resource_uri) = obj.remove("resourceUri")? else {
        return None;
    };
    let Value::Array(raw_content) = obj.remove("content")? else {
        return None;
    };
    let mut content = Vec::with_capacity(raw_content.len());
    for item in raw_content {
        let Value::Object(map) = item else {
            return None;
        };
        content.push(map);
    }
    let structured_content = obj.remove("structuredContent").filter(|v| !v.is_null());
    let meta = match obj.remove("meta") {
        Some(Value::Object(map)) => Some(map),
        _ => None,
    };
    Some(McpAppCall {
        server,
        resource_uri,
        content,
        structured_content,
        meta,
    })
}

/// Extracts all MCP App views attached to a tool call.
///
/// Direct calls expose a view only once `Completed`. Code Mode `execute` calls expose each
/// `toolCalls[index]` row whose own `status` is `"completed"`, even while the script still runs.
pub fn extract_views(name: &str, status: &ToolStatus, payload: &ToolPayload) -> Vec<ExtractedView> {
    if !payload.summary().has_mcp_app() {
        return Vec::new();
    }
    if name != "execute" && *status != ToolStatus::Completed {
        return Vec::new();
    }
    // `raw_metadata()` matches `ToolPayload::metadata()` for `mcpApp` and `toolCalls` while
    // skipping re-attachment of spliced-out `output` / `opencode-kit.*` fields.
    let Ok(Value::Object(mut meta)) =
        opencode_kit::json::from_str::<Value>(&payload.raw_metadata())
    else {
        return Vec::new();
    };
    if name != "execute" {
        let Some(call) = meta.remove("mcpApp").and_then(decode_call) else {
            return Vec::new();
        };
        let input = match payload.input() {
            Value::Object(map) => Value::Object(map),
            _ => Value::Object(Map::new()),
        };
        return vec![ExtractedView {
            index: 0,
            call: Rc::new(call),
            input: Rc::new(input),
        }];
    }
    let Some(Value::Array(rows)) = meta.remove("toolCalls") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (index, row) in rows.into_iter().enumerate() {
        let Value::Object(mut obj) = row else {
            continue;
        };
        if obj.get("status").and_then(Value::as_str) != Some("completed") {
            continue;
        }
        let Some(call) = obj
            .get_mut("metadata")
            .and_then(Value::as_object_mut)
            .and_then(|m| m.remove("mcpApp"))
            .and_then(decode_call)
        else {
            continue;
        };
        let input = match obj.remove("input") {
            Some(Value::Object(map)) => Value::Object(map),
            _ => Value::Object(Map::new()),
        };
        out.push(ExtractedView {
            index,
            call: Rc::new(call),
            input: Rc::new(input),
        });
    }
    out
}

/// Builds a sanitized tab id with no `:` delimiter (panel keys use `mcp-app:<tab_id>`).
pub fn tab_id(call_id: &str, view_index: usize) -> String {
    let mut out = String::with_capacity(call_id.len() + 8);
    for ch in call_id.chars() {
        out.push(if ch == ':' { '_' } else { ch });
    }
    out.push('-');
    out.push_str(&view_index.to_string());
    out
}

/// Extracts and wraps the HTML document from a `resources/read` response's `data` object.
/// Returns `Ok(None)` when the server sent no HTML for this view, or `Err` on decode/size failure.
pub fn build_document(content: &Value, uri: &str) -> Result<Option<McpAppDocument>, String> {
    let Some(parts) = content.get("contents").and_then(Value::as_array) else {
        return Ok(None);
    };
    let part = parts
        .iter()
        .find(|p| p.get("uri").and_then(Value::as_str) == Some(uri))
        .or_else(|| parts.first());
    let Some(part) = part.and_then(Value::as_object) else {
        return Ok(None);
    };
    if let Some(mime) = part.get("mimeType").and_then(Value::as_str)
        && !mime.starts_with("text/html")
    {
        return Ok(None);
    }
    let raw_html = if let Some(text) = part.get("text").and_then(Value::as_str) {
        if text.len() > MAX_DOC_BYTES {
            return Err("MCP App document exceeds maximum size.".into());
        }
        text.to_owned()
    } else if let Some(blob) = part.get("blob").and_then(Value::as_str) {
        if blob.len() > MAX_DOC_BYTES.saturating_mul(2) {
            return Err("MCP App document exceeds maximum size.".into());
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(blob.trim())
            .map_err(|e| format!("Invalid base64 document: {e}"))?;
        if decoded.len() > MAX_DOC_BYTES {
            return Err("MCP App document exceeds maximum size.".into());
        }
        String::from_utf8(decoded).map_err(|e| format!("Invalid UTF-8 document: {e}"))?
    } else {
        return Ok(None);
    };

    let ui = part
        .get("_meta")
        .and_then(Value::as_object)
        .and_then(|m| m.get("ui"))
        .and_then(Value::as_object);
    let csp_obj = ui.and_then(|u| u.get("csp")).and_then(Value::as_object);
    let csp = McpAppCsp {
        connect_domains: filter_sources(csp_obj.and_then(|c| c.get("connectDomains"))),
        resource_domains: filter_sources(csp_obj.and_then(|c| c.get("resourceDomains"))),
        frame_domains: filter_sources(csp_obj.and_then(|c| c.get("frameDomains"))),
        base_uri_domains: filter_sources(csp_obj.and_then(|c| c.get("baseUriDomains"))),
    };
    // Left out, the choice is the host's: views usually draw their own card, so a border here doubles it.
    let border = ui.and_then(|u| u.get("prefersBorder")).and_then(Value::as_bool) == Some(true);
    let html = with_policy(&raw_html, &policy(&csp));
    Ok(Some(McpAppDocument {
        html: Arc::from(html),
        border,
        csp,
    }))
}

fn filter_sources(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(Value::as_str)
        .filter(|s| valid_csp_source(s))
        .map(str::to_owned)
        .collect()
}

/// Matches `^(?:https?|wss?)://(?:\*\.)?[a-z0-9-]+(?:\.[a-z0-9-]+)*(?::(?:\d+|\*))?(?:/[\w\-./~%]*)?$`
/// (ASCII case-insensitive), preventing CSP directive injection.
pub fn valid_csp_source(value: &str) -> bool {
    let rest = if let Some(r) = strip_prefix_ci(value, "https://") {
        r
    } else if let Some(r) = strip_prefix_ci(value, "http://") {
        r
    } else if let Some(r) = strip_prefix_ci(value, "wss://") {
        r
    } else if let Some(r) = strip_prefix_ci(value, "ws://") {
        r
    } else {
        return false;
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };
    let (host_raw, port) = match authority.find(':') {
        Some(idx) => (&authority[..idx], Some(&authority[idx + 1..])),
        None => (authority, None),
    };
    let host = host_raw.strip_prefix("*.").unwrap_or(host_raw);
    if host.is_empty() {
        return false;
    }
    for label in host.split('.') {
        if label.is_empty() || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return false;
        }
    }
    if let Some(p) = port
        && p != "*"
        && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    if let Some(p) = path
        && !p
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'~' | b'%'))
    {
        return false;
    }
    true
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let b = s.as_bytes();
    let p = prefix.as_bytes();
    (b.len() >= p.len() && b[..p.len()].eq_ignore_ascii_case(p)).then(|| &s[p.len()..])
}

/// Builds the CSP string matching `packages/session-ui/src/tools/mcp-app.ts::policy`.
pub fn policy(csp: &McpAppCsp) -> String {
    let resources = csp.resource_domains.join(" ");
    let dir = |name: &str, base: &str, extra: &str| -> String {
        if extra.is_empty() {
            format!("{name} {base}")
        } else {
            format!("{name} {base} {extra}")
        }
    };
    let list_or = |name: &str, items: &[String], fallback: &str| -> String {
        if items.is_empty() {
            format!("{name} {fallback}")
        } else {
            format!("{name} {}", items.join(" "))
        }
    };
    [
        "default-src 'none'".to_owned(),
        dir("script-src", "'self' 'unsafe-inline' 'unsafe-eval' blob: data:", &resources),
        dir("style-src", "'self' 'unsafe-inline' blob: data:", &resources),
        dir("img-src", "'self' data: blob:", &resources),
        dir("font-src", "'self' data: blob:", &resources),
        dir("media-src", "'self' data: blob:", &resources),
        dir("worker-src", "'self' blob:", &resources),
        list_or("connect-src", &csp.connect_domains, "'none'"),
        list_or("frame-src", &csp.frame_domains, "'none'"),
        "object-src 'none'".to_owned(),
        "form-action 'none'".to_owned(),
        list_or("base-uri", &csp.base_uri_domains, "'self'"),
    ]
    .join("; ")
}

/// Prepends our doctype and CSP `<meta>` ahead of everything the server sent so the parser hoists
/// it into the implied `<head>` before any script runs.
pub fn with_policy(html: &str, csp_policy: &str) -> String {
    let mut out = String::with_capacity(html.len() + csp_policy.len() + 72);
    out.push_str("<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"");
    out.push_str(csp_policy);
    out.push_str("\">");
    out.push_str(html);
    out
}

/// Decodes a JSON-RPC 2.0 request/notification sent by a view.
pub fn decode_rpc(value: &Value) -> Option<RpcMessage> {
    let obj = value.as_object()?;
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return None;
    }
    let method = obj.get("method")?.as_str()?.to_owned();
    let id = match obj.get("id") {
        None => None,
        Some(v) => Some(RpcId::from_value(v)?),
    };
    let params = obj.get("params").cloned();
    Some(RpcMessage { id, method, params })
}

pub fn rpc_result(id: &RpcId, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.to_value(), "result": result })
}

pub fn rpc_error(id: &RpcId, code: i32, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id.to_value(),
        "error": { "code": code, "message": message.into() }
    })
}

pub fn rpc_notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

/// Strips the tagged-union `"type"` discriminant from each item in a `resources/read` result,
/// matching `({ type: _, ...part }) => part`.
pub fn strip_resource_types(content: Value) -> Value {
    let items = content
        .get("contents")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let mut map = item.as_object()?.clone();
                    map.remove("type");
                    Some(Value::Object(map))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({ "contents": items })
}

pub fn clamp_height(height: f64) -> Option<f32> {
    if !height.is_finite() {
        return None;
    }
    Some((height.ceil() as f32).clamp(0.0, MCP_APP_MAX_HEIGHT))
}

pub fn validate_external_link(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    matches!(parsed.scheme(), "http" | "https" | "mailto").then(|| parsed.to_string())
}

#[cfg(feature = "perf-monitor")]
fn map_bytes(map: &Map<String, Value>) -> usize {
    map.iter().map(|(k, v)| k.len() + value_bytes(v) + 24).sum()
}

#[cfg(feature = "perf-monitor")]
fn value_bytes(v: &Value) -> usize {
    match v {
        Value::String(s) => s.capacity(),
        Value::Array(a) => a.capacity() * std::mem::size_of::<Value>() + a.iter().map(value_bytes).sum::<usize>(),
        Value::Object(m) => map_bytes(m),
        _ => 0,
    }
}