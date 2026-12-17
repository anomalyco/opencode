//! What a prompt carries and how it goes on the wire: `POST …/prompt`'s body, or a command's.

use std::fmt::Write as _;

use serde_json::Value;
use serde::{Deserialize, Serialize};

use crate::model::{self, Delivery};

/// A prompt to send. With `id` (see [`message_id`]) the server's user message takes that id,
/// so a local copy shown before the server's arrives is replaced rather than doubled.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    pub id: Option<String>,
    pub text: String,
    pub files: Vec<FileInput>,
    /// How to deliver it while the session is busy; None lets the server steer.
    pub delivery: Option<Delivery>,
    /// One-shot request to compact before this prompt leaves the inbox. Kept on outbox retries.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compact: bool,
    /// `@agent` mentions (`PromptInput.AgentAttachment`).
    pub agents: Vec<AgentInput>,
    /// `@skill` mentions (`PromptInput.SkillAttachment`).
    pub skills: Vec<SkillInput>,
    /// `metadata.displayText`: the text as typed when `text` differs (session mentions go out as
    /// `@session:ses_…` tokens but read as their titles).
    pub display_text: Option<String>,
    /// Files the server reads by path, which reach the model as `Attached file:` lines in
    /// `text` and the message view through `metadata.attachments`.
    pub attachments: Vec<PathAttachment>,
    /// A slash command to run with `text` as its arguments (`POST …/command`) instead of a
    /// prompt.
    pub command: Option<String>,
    /// Text quoted from the conversation and comments on lines of files. `text` already
    /// carries each one's [`PromptComment::prompt_text`](crate::quote::PromptComment::prompt_text),
    /// and `files` a file comment's lines; these go in `metadata.comments`.
    #[serde(alias = "quotes")]
    pub comments: Vec<crate::quote::PromptComment>,
    /// The agent to switch the session to first (`POST …/agent`), as Desktop applies the
    /// composer's choice; None leaves it as it is. Also kept in `metadata.agent`.
    pub agent: Option<String>,
    /// The model and effort (its `variant`, empty for the model's default) to switch the session
    /// to first (`POST …/model`, which takes them together); None leaves them as they are. Also
    /// kept in `metadata.model`.
    pub model: Option<model::ModelRef>,
    /// Write-only environment secrets attached to this prompt (`metadata.secrets`, names + scopes only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<model::AttachedSecret>,
}

/// MIME type used by OpenCode for directory mentions and path-referenced folders
/// (`opencode#68426`).
pub const DIRECTORY_MIME: &str = "application/x-directory";

/// A file or directory attached by its path on the server (`PromptAttachmentReference`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PathAttachment {
    pub name: String,
    pub mime: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<Mention>,
}

impl PathAttachment {
    /// Serialized `PromptAttachmentReference` JSON for `metadata.attachments`.
    pub fn json(&self) -> Value {
        let mut v = serde_json::json!({ "name": self.name, "mime": self.mime, "path": self.path });
        if !self.mentions.is_empty() {
            v["mentions"] = self.mentions.iter().map(Mention::json).collect();
        }
        v
    }
}

/// One `PromptInput.FileAttachment`: `uri` is a `data:` URL (see [`data_url`]), `file://`, or a
/// `media:<hash>` ref the server sent, which it re-admits from its stored bytes; empty when the
/// file's bytes go `inline`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FileInput {
    pub uri: String,
    pub name: String,
    pub mime: Option<String>,
    pub mention: Option<Mention>,
    /// The file's own bytes. The request carries them as a `data:` URL, encoded when its body is
    /// built on the write lane, so the thread that makes the prompt never encodes or copies them.
    #[serde(skip)]
    pub inline: Option<Inline>,
}

impl FileInput {
    /// A file sent by its bytes (a pasted image, an attached file read in full).
    pub fn inline(name: &str, mime: &str, bytes: std::sync::Arc<[u8]>) -> FileInput {
        FileInput { name: name.to_owned(), inline: Some(Inline { mime: mime.to_owned(), bytes }), ..Default::default() }
    }
}

/// A file's bytes and their type, shared with the attachment they came from.
#[derive(Clone, PartialEq)]
pub struct Inline {
    pub mime: String,
    pub bytes: std::sync::Arc<[u8]>,
}

impl std::fmt::Debug for Inline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Inline({}, {} bytes)", self.mime, self.bytes.len())
    }
}

/// Where a mention sits in the prompt's text: UTF-16 offsets, as the server's JavaScript
/// counts them, and the mention's text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mention {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentInput {
    pub name: String,
    pub mention: Option<Mention>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillInput {
    pub id: String,
    pub name: String,
    pub mention: Option<Mention>,
}

impl Mention {
    fn json(&self) -> Value {
        serde_json::json!({ "start": self.start, "end": self.end, "text": self.text })
    }
}

impl Prompt {
    pub fn body(&self) -> Value {
        self.body_with(&|_, i| crate::client::data_url(&i.mime, &i.bytes))
    }

    /// [`Prompt::body`] as the request's bytes. An inline file's `data:` URL is encoded straight
    /// into them, one pass over its bytes: no string of its own, no copy of it in a JSON value.
    pub fn body_bytes(&self) -> Vec<u8> {
        let inline: Vec<&Inline> = self.files.iter().filter_map(|f| f.inline.as_ref()).collect();
        if inline.is_empty() {
            return self.body().to_string().into_bytes();
        }
        // Each inline file's URL is a marker here (control characters, which JSON escapes, so
        // nothing a user typed can look like one); the bytes go where the markers are.
        let json = self.body_with(&|n, _| format!("\u{1}inline{n}\u{1}")).to_string();
        let size = inline.iter().map(|i| i.bytes.len().div_ceil(3) * 4 + i.mime.len() + 16).sum::<usize>();
        let mut out = Vec::with_capacity(json.len() + size);
        let mut rest = json.as_str();
        let mut marker = String::with_capacity(24);
        for (n, i) in inline.iter().enumerate() {
            marker.clear();
            write!(marker, "\\u0001inline{n}\\u0001").ok();
            let Some(at) = rest.find(marker.as_str()) else { break };
            out.extend_from_slice(&rest.as_bytes()[..at]);
            out.extend_from_slice(b"data:");
            let mime_start = out.len();
            if serde_json::to_writer(&mut out, &i.mime).is_ok() && out.len() >= mime_start + 2 {
                // Strip the surrounding quotes written by `serde_json::to_writer` in place.
                out.pop();
                out.copy_within(mime_start + 1.., mime_start);
                out.pop();
            } else {
                out.truncate(mime_start);
            }
            out.extend_from_slice(b";base64,");
            crate::client::base64_into(&i.bytes, &mut out);
            rest = &rest[at + marker.len()..];
        }
        out.extend_from_slice(rest.as_bytes());
        out
    }

    fn body_with(&self, inline: &dyn Fn(usize, &Inline) -> String) -> Value {
        let mut body = self.input(inline);
        if let Some(id) = &self.id {
            body["id"] = id.clone().into();
        }
        let display = self.display_text.as_ref().filter(|d| **d != self.text);
        let mut metadata = serde_json::Map::new();
        if display.is_some() || !self.attachments.is_empty() || !self.comments.is_empty() {
            // Desktop reads `displayText` only beside a `comments` list.
            let attachments: Vec<Value> = self.attachments.iter().map(PathAttachment::json).collect();
            let comments: Vec<Value> = self.comments.iter().map(crate::quote::PromptComment::json).collect();
            metadata.insert("displayText".into(), display.unwrap_or(&self.text).clone().into());
            metadata.insert("comments".into(), comments.into());
            metadata.insert("attachments".into(), attachments.into());
        }
        // The choice the prompt was sent with, as Desktop records it: a queued prompt runs with
        // the session's choice when it's delivered, so only here does it say what was meant.
        if let Some(agent) = &self.agent {
            metadata.insert("agent".into(), agent.clone().into());
        }
        if let Some(m) = &self.model {
            let mut v = serde_json::json!({ "providerID": m.provider, "modelID": m.id });
            if !m.variant.is_empty() && m.variant != "default" {
                v["variant"] = m.variant.clone().into();
            }
            metadata.insert("model".into(), v);
        }
        if !self.secrets.is_empty() {
            let list: Vec<Value> = self
                .secrets
                .iter()
                .map(|s| serde_json::json!({ "name": s.name, "scope": s.scope.as_str() }))
                .collect();
            metadata.insert("secrets".into(), list.into());
        }
        if !metadata.is_empty() {
            body["metadata"] = Value::Object(metadata);
        }
        if let Some(d) = self.delivery {
            body["delivery"] = d.as_str().into();
        }
        if self.compact {
            body["experimental"] = serde_json::json!({ "compact": true });
        }
        body
    }

    /// `POST …/command`'s body: the command's name, with `text` as its arguments.
    pub fn command_body(&self) -> Value {
        let mut body = self.input(&|_, i| crate::client::data_url(&i.mime, &i.bytes));
        body["name"] = self.command.clone().unwrap_or_default().into();
        if let Some(d) = self.delivery {
            body["delivery"] = d.as_str().into();
        }
        body
    }

    /// `PromptInput.Prompt`'s fields: text, files, agents and skills; `inline` gives the n-th inline
    /// file's `uri`.
    fn input(&self, inline: &dyn Fn(usize, &Inline) -> String) -> Value {
        let mut body = serde_json::json!({ "text": self.text });
        if !self.files.is_empty() {
            let mut n = 0;
            body["files"] = self
                .files
                .iter()
                .map(|f| {
                    let uri = match &f.inline {
                        Some(i) => {
                            n += 1;
                            inline(n - 1, i)
                        }
                        None => f.uri.clone(),
                    };
                    let mut v = serde_json::json!({ "uri": uri, "name": f.name });
                    if let Some(mime) = &f.mime {
                        v["mime"] = mime.clone().into();
                    }
                    if let Some(m) = &f.mention {
                        v["mention"] = m.json();
                    }
                    v
                })
                .collect();
        }
        if !self.agents.is_empty() {
            body["agents"] = self
                .agents
                .iter()
                .map(|a| {
                    let mut v = serde_json::json!({ "name": a.name });
                    if let Some(m) = &a.mention {
                        v["mention"] = m.json();
                    }
                    v
                })
                .collect();
        }
        if !self.skills.is_empty() {
            body["skills"] = self
                .skills
                .iter()
                .map(|s| {
                    let mut v = serde_json::json!({ "id": s.id, "name": s.name });
                    if let Some(m) = &s.mention {
                        v["mention"] = m.json();
                    }
                    v
                })
                .collect();
        }
        body
    }
}

/// Formats one path-referenced attachment for the model's prompt text
/// (`formatAttachmentReference`, `packages/app/src/composer/comment-note.ts`, `opencode#68157`).
pub fn format_attachment_reference(r: &PathAttachment) -> String {
    if let Some(label) = r.mentions.first().map(|m| m.text.as_str()) {
        let name = label.strip_prefix('@').unwrap_or(label);
        if !name.is_empty() && name != r.path && name != crate::path::basename(&r.path) {
            return format!("Attached file ({label}): `{}`", r.path);
        }
    }
    format!("Attached file: `{}`", r.path)
}

/// Appends `Attached file:` lines for path-referenced attachments.
pub fn path_lines(text: &str, refs: &[PathAttachment]) -> String {
    let lines = refs.iter().map(format_attachment_reference);
    (!text.trim().is_empty())
        .then(|| text.to_owned())
        .into_iter()
        .chain(lines)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Stable composer-side identity key for an inline [`model::Attachment`] used by `@` attachment
/// mention pills (`attachment:<key>`, `opencode#68157`): survives `Vec` reallocation and clones.
pub fn inline_attachment_key(f: &model::Attachment) -> String {
    match &f.media {
        Some(hash) => format!("media:{hash}"),
        None => format!("bytes:{:x}:{}", f.bytes.as_ptr().addr(), f.bytes.len()),
    }
}

/// Stable composer-side identity key for a path-referenced attachment (`path:<path>`).
pub fn path_attachment_key(path: &str) -> String {
    format!("path:{path}")
}

/// Inline [`model::Attachment`]s as `PromptInput.FileAttachment` values: a `media:` ref, or the
/// bytes themselves, shared, which go as a `data:` URL when the request is built on the write lane.
pub fn attachment_inputs(files: &[model::Attachment]) -> Vec<FileInput> {
    attachment_inputs_with_mentions(files, &std::collections::HashMap::new())
}

/// Like [`attachment_inputs`], attaching inline `@` mention metadata from `mentions` (keyed by
/// [`inline_attachment_key`]) so each mentioned attachment emits one `FileInput` per mention
/// (`packages/app/src/composer/request.ts`, `opencode#68157`).
pub fn attachment_inputs_with_mentions(
    files: &[model::Attachment],
    mentions: &std::collections::HashMap<String, Vec<Mention>>,
) -> Vec<FileInput> {
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        let base = match &f.media {
            Some(hash) => FileInput {
                uri: format!("media:{hash}"),
                name: f.name.clone(),
                mime: Some(f.mime.clone()),
                ..Default::default()
            },
            None => FileInput::inline(&f.name, &f.mime, f.bytes.clone()),
        };
        let key = inline_attachment_key(f);
        match mentions.get(&key).filter(|list| !list.is_empty()) {
            Some(list) => {
                for m in list {
                    let mut entry = base.clone();
                    entry.mention = Some(m.clone());
                    out.push(entry);
                }
            }
            None => out.push(base),
        }
    }
    out
}
