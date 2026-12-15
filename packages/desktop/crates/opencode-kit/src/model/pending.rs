//! What a session waits on a person for: permission requests and forms.

use super::*;

/// Maximum hunk content lines kept per file preview in permission requests, precomputed at parse
/// time so rendering never re-scans oversized patches.
pub const PERMISSION_PREVIEW_MAX_LINES: usize = 200;
/// Maximum raw UTF-8 bytes kept per file preview in permission requests so single-line minified or
/// generated files cannot stall the UI thread.
pub const PERMISSION_PREVIEW_MAX_BYTES: usize = 64 * 1024;

/// One file diff preview attached to a permission request (`metadata.files`, e.g. ACP edit approvals).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PermissionFile {
    pub file: String,
    pub patch: String,
    pub status: Option<FileChangeStatus>,
    pub additions: u64,
    pub deletions: u64,
    /// Byte offset into `patch` ending the first `PERMISSION_PREVIEW_MAX_LINES` hunk content lines.
    pub preview_end: usize,
    /// Number of hunk content lines omitted past `preview_end` (precomputed once at parse time).
    pub preview_omitted: usize,
}

impl PermissionFile {
    /// Pre-bounded patch prefix (`<= PERMISSION_PREVIEW_MAX_LINES` hunk content lines).
    #[inline]
    pub fn preview_patch(&self) -> &str {
        &self.patch[..self.preview_end.min(self.patch.len())]
    }
}

/// Computes `(byte_end, omitted_lines)` bounded by both `max_lines` hunk content lines and
/// `PERMISSION_PREVIEW_MAX_BYTES`, cutting only on complete line boundaries so truncated previews
/// never split a line in half or expose a trailing content `\r` to downstream diff parsing.
pub fn compute_patch_preview_bounds(patch: &str, max_lines: usize) -> (usize, usize) {
    let mut in_hunk = false;
    let mut kept = 0usize;
    let mut omitted = 0usize;
    let mut cut_at: Option<usize> = (max_lines == 0).then_some(0);
    let mut offset = 0usize;
    for line in patch.split_inclusive('\n') {
        let next_offset = offset + line.len();
        let trimmed = line.strip_suffix('\n').unwrap_or(line);
        let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
        if trimmed.starts_with("@@ ") {
            in_hunk = true;
            if cut_at.is_none() && next_offset > PERMISSION_PREVIEW_MAX_BYTES {
                cut_at = Some(offset);
            }
        } else if in_hunk && trimmed.starts_with('\\') {
            if cut_at.is_none() && next_offset > PERMISSION_PREVIEW_MAX_BYTES {
                cut_at = Some(offset);
            }
        } else if in_hunk && matches!(trimmed.as_bytes().first(), Some(b'+' | b'-' | b' ')) {
            let content_end = offset + trimmed.len();
            let fits_bytes = next_offset <= PERMISSION_PREVIEW_MAX_BYTES
                || (content_end <= PERMISSION_PREVIEW_MAX_BYTES && !trimmed.ends_with('\r'));
            if cut_at.is_none() && kept < max_lines && fits_bytes {
                kept += 1;
                if next_offset > PERMISSION_PREVIEW_MAX_BYTES {
                    cut_at = Some(content_end);
                }
            } else {
                if cut_at.is_none() {
                    cut_at = Some(offset);
                }
                omitted += 1;
            }
        } else if cut_at.is_none() && next_offset > PERMISSION_PREVIEW_MAX_BYTES {
            cut_at = Some(offset);
        }
        offset = next_offset;
    }
    (cut_at.unwrap_or(patch.len()), omitted)
}

/// Immutable, `Arc`-shared edit diff previews for [`Pending::Permission`] with a precomputed
/// structural stamp so cloning `Pending` is O(1) and per-frame dock hashing never re-hashes patch text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionFiles {
    items: Arc<[PermissionFile]>,
    stamp: u64,
}

impl Default for PermissionFiles {
    fn default() -> Self {
        Self::empty()
    }
}

impl PermissionFiles {
    pub fn empty() -> Self {
        static EMPTY: OnceLock<Arc<[PermissionFile]>> = OnceLock::new();
        Self {
            items: Arc::clone(EMPTY.get_or_init(|| Arc::from(Vec::new()))),
            stamp: 0,
        }
    }

    pub fn from_vec(mut files: Vec<PermissionFile>) -> Self {
        if files.is_empty() {
            return Self::empty();
        }
        use std::hash::{DefaultHasher, Hash, Hasher};
        for f in &mut files {
            f.file.shrink_to_fit();
            f.patch.shrink_to_fit();
        }
        let mut h = DefaultHasher::new();
        files.hash(&mut h);
        Self { items: Arc::from(files), stamp: h.finish() }
    }

    #[inline]
    pub fn stamp(&self) -> u64 {
        self.stamp
    }

    #[inline]
    pub fn as_slice(&self) -> &[PermissionFile] {
        &self.items
    }

    pub fn heap_bytes(&self) -> usize {
        if self.items.is_empty() {
            return 0;
        }
        self.items
            .len()
            .saturating_mul(std::mem::size_of::<PermissionFile>())
            .saturating_add(
                self.items
                    .iter()
                    .fold(0usize, |acc, f| acc.saturating_add(f.file.capacity()).saturating_add(f.patch.capacity())),
            )
    }
}

impl std::ops::Deref for PermissionFiles {
    type Target = [PermissionFile];
    #[inline]
    fn deref(&self) -> &[PermissionFile] {
        &self.items
    }
}

/// Something a session is waiting on a person for.
#[derive(Clone, Debug, PartialEq)]
pub enum Pending {
    /// A tool wants to run: `action` on `resources`. `input` is the tool's arguments as
    /// `key: value` lines, when the request carries them (`metadata.input`, an MCP tool's).
    /// `files` holds any edit diff previews from `metadata.files` (ACP edit approvals).
    /// `can_save` reflects a non-empty `save` list (`session-permission-dock.tsx:55`), and
    /// `required` reflects `metadata.required === true` (`opencode#67687`).
    Permission {
        id: String,
        session: String,
        action: String,
        resources: Vec<String>,
        message: String,
        input: Vec<String>,
        files: PermissionFiles,
        can_save: bool,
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
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    /// Free text, or one of `options` (plus free text when `custom`).
    Text,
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

/// `permission.asked`'s payload or one entry of `GET /session/:id/permission`.
pub fn parse_permission(v: &Value) -> Option<Pending> {
    let id = s(&v["id"]);
    if id.is_empty() {
        return None;
    }
    Some(Pending::Permission {
        id,
        session: s(&v["sessionID"]),
        action: s(&v["action"]),
        resources: v["resources"].as_array().into_iter().flatten().filter_map(|r| r.as_str().map(str::to_owned)).collect(),
        message: s(&v["message"]),
        input: v["metadata"]["input"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, item)| format!("{k}: {}", item.as_str().map_or_else(|| item.to_string(), str::to_owned)))
            .collect(),
        files: parse_permission_files(&v["metadata"]["files"]),
        can_save: v["save"].as_array().is_some_and(|a| !a.is_empty()),
        required: v["metadata"]["required"].as_bool() == Some(true),
    })
}

fn parse_permission_files(v: &Value) -> PermissionFiles {
    let files: Vec<PermissionFile> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let file = s(&item["file"]);
            let patch = item["patch"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| item["diff"].as_str().filter(|s| !s.is_empty()))
                .unwrap_or("")
                .to_owned();
            if file.is_empty() || patch.is_empty() {
                return None;
            }
            let status = match item["status"].as_str() {
                Some("added") => Some(FileChangeStatus::Added),
                Some("deleted") => Some(FileChangeStatus::Deleted),
                Some("modified") => Some(FileChangeStatus::Modified),
                _ => None,
            };
            let (preview_end, preview_omitted) = compute_patch_preview_bounds(&patch, PERMISSION_PREVIEW_MAX_LINES);
            Some(PermissionFile {
                file,
                patch,
                status,
                additions: item["additions"].as_u64().unwrap_or(0),
                deletions: item["deletions"].as_u64().unwrap_or(0),
                preview_end,
                preview_omitted,
            })
        })
        .collect();
    PermissionFiles::from_vec(files)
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
    let fields = v["fields"]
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
    let secret = parse_secret_request_meta(&v["metadata"]);
    let kind = v["metadata"]["kind"].as_str().filter(|k| !k.is_empty()).map(str::to_owned);
    Some(Pending::Form { id, session: s(&v["sessionID"]), directory, title: s(&v["title"]), fields, secret, kind })
}

fn parse_secret_request_meta(meta: &Value) -> Option<SecretRequestMeta> {
    if meta.get("kind").and_then(Value::as_str) != Some("env-secret") {
        return None;
    }
    let name = meta.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())?.to_owned();
    let reason = meta.get("reason").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let project_id = meta.get("projectID").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let default_scope = match meta.get("defaultScope").and_then(Value::as_str) {
        Some("global") => EnvSecretScope::Global,
        Some("project") => EnvSecretScope::Project,
        _ if project_id.is_some() => EnvSecretScope::Project,
        _ => EnvSecretScope::Global,
    };
    let call_id = meta.get("tool").and_then(|t| t.get("id")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    Some(SecretRequestMeta { name, reason, project_id, default_scope, call_id })
}
