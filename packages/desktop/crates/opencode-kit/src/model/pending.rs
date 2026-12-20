//! What a session waits on a person for: permission requests and forms.

mod wire;

use super::*;
pub use wire::parse_permission;

/// Shell command, script, or prompt authorized up front to run unattended
/// (`packages/core/src/automation/{shell,code}.ts`).
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionAutomation {
    pub name: String,
    pub trigger: Option<AutomationTrigger>,
    pub code: String,
    pub command: String,
    pub prompt: String,
}

/// Something a session is waiting on a person for.
#[derive(Clone, Debug, PartialEq)]
pub enum Pending {
    /// A tool wants to run: `action` on `resources`. `input` is the tool's arguments as
    /// `key: value` lines, when the request carries them (`metadata.input`, an MCP tool's).
    /// `can_save` reflects a non-empty `save` list (`session-permission-dock.tsx:55`), and
    /// `required` reflects `metadata.required === true` (`opencode#67687`).
    Permission {
        id: String,
        session: String,
        action: String,
        resources: Vec<String>,
        message: String,
        input: Vec<String>,
        can_save: bool,
        automation: Option<Arc<PermissionAutomation>>,
        required: bool,
    },
    /// A form, such as the question tool's or a global MCP elicitation (`session == "global"`).
    /// `directory` preserves `eventLocation.directory` (or the queried `GET /api/form` directory)
    /// so replies to global forms send `x-opencode-directory` (`packages/client/src/solid/data.ts:2320-2352`).
    Form {
        id: String,
        session: String,
        directory: Option<String>,
        title: String,
        fields: Vec<Field>,
        secret: Option<SecretRequestMeta>,
        /// `metadata.kind` (`"question"`, `"mcp-elicitation"`, `"websearch.provider"`, `"env-secret"`, ...).
        kind: Option<String>,
    },
}

impl Pending {
    pub fn id(&self) -> &str {
        match self {
            Pending::Permission { id, .. } | Pending::Form { id, .. } => id,
        }
    }
    pub fn session(&self) -> &str {
        match self {
            Pending::Permission { session, .. } | Pending::Form { session, .. } => session,
        }
    }
    pub fn directory(&self) -> Option<&str> {
        match self {
            Pending::Permission { .. } => None,
            Pending::Form { directory, .. } => directory.as_deref(),
        }
    }

    /// Streams `GET /api/session/:id/permission` JSON bytes directly into `Vec<Pending>` without
    /// building an intermediate `serde_json::Value` DOM.
    pub fn parse_permissions_bytes(bytes: &[u8]) -> Result<Vec<Pending>, String> {
        wire::parse_permissions_bytes(bytes)
    }

    /// Streams `GET /api/session/:id/form` JSON bytes directly into `Vec<Pending>` without
    /// building an intermediate `serde_json::Value` DOM.
    pub fn parse_forms_bytes(bytes: &[u8]) -> Result<Vec<Pending>, String> {
        wire::parse_forms_bytes(bytes)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    /// Free text, or one of `options` (plus free text when `custom`).
    Text,
    /// A string answered only through a secure editor, never a notification.
    Sensitive,
    Number,
    Boolean,
    /// Any number of `options`.
    Multi,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FieldOption {
    pub value: String,
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub key: String,
    pub title: String,
    pub description: String,
    pub kind: FieldKind,
    pub options: Vec<FieldOption>,
    pub custom: bool,
    pub required: bool,
    pub min_items: Option<usize>,
    pub max_items: Option<usize>,
}

/// `form.created`'s `form` or one entry of `GET /session/:id/form` / `GET /api/form`.
pub fn parse_form(v: &Value) -> Option<Pending> {
    let event_dir = v["eventLocation"]["directory"]
        .as_str()
        .or_else(|| v["location"]["directory"].as_str())
        .filter(|d| !d.is_empty())
        .map(str::to_owned);
    let v = if v["form"].is_object() { &v["form"] } else { v };
    let id = s(&v["id"]);
    if id.is_empty() || v["state"]["status"].as_str().is_some_and(|st| st != "pending") {
        return None;
    }
    let directory = event_dir.or_else(|| {
        v["location"]["directory"]
            .as_str()
            .or_else(|| v["directory"].as_str())
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
    });
    let fields: Vec<Field> = v["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["hidden"].as_bool() != Some(true) && f["type"] != "external")
        .map(|f| Field {
            key: s(&f["key"]),
            title: s(&f["title"]),
            description: s(&f["description"]),
            kind: match f["type"].as_str().unwrap_or("") {
                "boolean" => FieldKind::Boolean,
                "number" | "integer" => FieldKind::Number,
                "multiselect" => FieldKind::Multi,
                "string" if f["experimental"]["sensitive"] == true => FieldKind::Sensitive,
                _ => FieldKind::Text,
            },
            options: f["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| FieldOption { value: s(&o["value"]), label: s(&o["label"]), description: s(&o["description"]) })
                .collect(),
            custom: f["custom"].as_bool().unwrap_or(false),
            required: f["required"].as_bool().unwrap_or(false),
            min_items: (f["type"].as_str() == Some("multiselect"))
                .then(|| f["minItems"].as_u64().and_then(|n| usize::try_from(n).ok()))
                .flatten(),
            max_items: (f["type"].as_str() == Some("multiselect"))
                .then(|| f["maxItems"].as_u64().and_then(|n| usize::try_from(n).ok()))
                .flatten(),
        })
        .collect();
    let secret = match fields.as_slice() {
        [field] if field.key == "value" && field.kind == FieldKind::Sensitive => parse_secret_request_meta(&v["metadata"]),
        _ => None,
    };
    let kind = v["metadata"]["kind"].as_str().filter(|k| !k.is_empty()).map(str::to_owned);
    Some(Pending::Form { id, session: s(&v["sessionID"]), directory, title: s(&v["title"]), fields, secret, kind })
}

/// Display metadata only. The value belongs to the pending form, never the transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretRequestMeta {
    pub name: String,
    pub reason: Option<String>,
    pub destination: String,
    pub call_id: Option<String>,
}

fn parse_secret_request_meta(meta: &Value) -> Option<SecretRequestMeta> {
    if meta.get("kind").and_then(Value::as_str) != Some("env-secret") {
        return None;
    }
    let name = meta.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())?.to_owned();
    let reason = meta.get("reason").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let destination = meta["destination"]["label"].as_str().filter(|d| !d.is_empty())?.to_owned();
    let call_id = meta.get("tool").and_then(|t| t.get("id")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    Some(SecretRequestMeta { name, reason, destination, call_id })
}
