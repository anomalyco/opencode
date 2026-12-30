//! What a prompt carries and how it goes on the wire: `POST …/prompt`'s body, or a command's.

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
    /// `@agent` mentions (`PromptInput.AgentAttachment`).
    pub agents: Vec<AgentInput>,
    /// `@skill` mentions (`PromptInput.SkillAttachment`).
    pub skills: Vec<SkillInput>,
    /// `metadata.displayText`: the text as typed when `text` differs (session mentions go out as
    /// `@session:ses_…` tokens but read as their titles).
    pub display_text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalog_mentions: Vec<crate::mention::CatalogMention>,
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

    /// [`Prompt::body`] as the request's bytes. Streams directly into a pre-sized buffer from
    /// borrowed `Serialize` views and encodes each inline file's `data:` URL in place, avoiding
    /// intermediate `Value` nodes, cloned text, and sentinel-marker splicing.
    pub fn body_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(estimated_body_bytes(self));
        if write_prompt_body(self, &mut out).is_ok() { return out; }
        self.body().to_string().into_bytes()
    }

    fn body_with(&self, inline: &dyn Fn(usize, &Inline) -> String) -> Value {
        let mut body = self.input(inline);
        if let Some(id) = &self.id {
            body["id"] = id.clone().into();
        }
        let display = self.display_text.as_ref().filter(|d| **d != self.text);
        let mut metadata = serde_json::Map::new();
        if !self.catalog_mentions.is_empty() || display.is_some() || !self.attachments.is_empty() || !self.comments.is_empty() {
            // Desktop reads `displayText` only beside a `comments` list.
            let attachments: Vec<Value> = self.attachments.iter().map(PathAttachment::json).collect();
            let comments: Vec<Value> = self.comments.iter().map(crate::quote::PromptComment::json).collect();
            metadata.insert("displayText".into(), display.unwrap_or(&self.text).clone().into());
            metadata.insert("comments".into(), comments.into());
            metadata.insert("attachments".into(), attachments.into());
            if !self.catalog_mentions.is_empty() {
                metadata.insert("catalogMentions".into(), serde_json::json!(self.catalog_mentions));
            }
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
        if !metadata.is_empty() {
            body["metadata"] = Value::Object(metadata);
        }
        if let Some(d) = self.delivery {
            body["delivery"] = d.as_str().into();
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
        if !self.comments.is_empty() {
            let context = crate::quote::model_text("", &self.comments);
            let context = context.trim();
            let comments: Vec<Value> = self.comments.iter().map(crate::quote::PromptComment::json).collect();
            let mut experimental = serde_json::Map::new();
            if !context.is_empty() {
                experimental.insert("context".into(), context.into());
            }
            let mut metadata = serde_json::Map::new();
            metadata.insert("comments".into(), comments.into());
            experimental.insert("metadata".into(), Value::Object(metadata));
            body["experimental"] = Value::Object(experimental);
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

#[derive(Serialize)]
struct FileRef<'a> {
    uri: &'a str, name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")] mime: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")] mention: Option<&'a Mention>,
}
#[derive(Serialize)] struct AgentRef<'a> { name: &'a str, #[serde(skip_serializing_if = "Option::is_none")] mention: Option<&'a Mention> }
#[derive(Serialize)] struct SkillRef<'a> { id: &'a str, name: &'a str, #[serde(skip_serializing_if = "Option::is_none")] mention: Option<&'a Mention> }
#[derive(Serialize)]
struct ModelWire<'a> {
    #[serde(rename = "providerID")] provider_id: &'a str, #[serde(rename = "modelID")] model_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")] variant: Option<&'a str>,
}
#[derive(Serialize)]
struct QuoteRef<'a> {
    #[serde(rename = "type")] kind: &'static str, text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")] comment: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")] source: Option<&'a Value>,
}
#[derive(Serialize)]
struct SelectionRef {
    #[serde(rename = "startLine")] start_line: u32, #[serde(rename = "endLine")] end_line: u32,
    #[serde(rename = "startChar")] start_char: u32, #[serde(rename = "endChar")] end_char: u32,
    #[serde(skip_serializing_if = "Option::is_none")] side: Option<crate::quote::DiffSide>,
    #[serde(rename = "endSide", skip_serializing_if = "Option::is_none")] end_side: Option<crate::quote::DiffSide>,
}
#[derive(Serialize)]
struct FileCommentRef<'a> {
    path: &'a str, #[serde(skip_serializing_if = "Option::is_none")] selection: Option<SelectionRef>, comment: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")] preview: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")] origin: Option<crate::quote::CommentOrigin>,
}
#[derive(Serialize)]
struct NoteCommentRef<'a> {
    #[serde(rename = "type")] kind: &'static str, origin: &'a str, label: &'a str, subject: &'a str, comment: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")] title: Option<&'a str>, #[serde(skip_serializing_if = "Option::is_none")] subtitle: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")] icon: Option<&'a str>, #[serde(skip_serializing_if = "Option::is_none")] href: Option<&'a str>,
}

fn estimated_body_bytes(prompt: &Prompt) -> usize {
    let display = prompt.display_text.as_deref().filter(|&d| d != prompt.text.as_str());
    let has_text_meta = !prompt.catalog_mentions.is_empty() || display.is_some() || !prompt.attachments.is_empty() || !prompt.comments.is_empty();
    let files_cap = prompt.files.iter().fold(0usize, |acc, f| {
        let base = acc.saturating_add(f.name.len()).saturating_add(f.mime.as_ref().map_or(0, |m| m.len().saturating_add(10))).saturating_add(32);
        match &f.inline {
            Some(i) => base.saturating_add(i.bytes.len().div_ceil(3).saturating_mul(4)).saturating_add(i.mime.len()).saturating_add(24),
            None => base.saturating_add(f.uri.len()),
        }
    });
    128usize.saturating_add(prompt.text.len()).saturating_add(files_cap)
        .saturating_add(prompt.id.as_ref().map_or(0, |s| s.len().saturating_add(8)))
        .saturating_add(if has_text_meta { display.unwrap_or(&prompt.text).len().saturating_add(48) } else { 0 })
        .saturating_add(prompt.agents.len().saturating_mul(32)).saturating_add(prompt.skills.len().saturating_mul(48))
        .saturating_add(prompt.attachments.len().saturating_mul(96)).saturating_add(prompt.comments.len().saturating_mul(128))
        .saturating_add(prompt.agent.as_ref().map_or(0, |s| s.len().saturating_add(12)))
        .saturating_add(if prompt.model.is_some() { 64 } else { 0 })
}

fn write_field<T: Serialize + ?Sized>(out: &mut Vec<u8>, prefix: &[u8], value: &T) -> serde_json::Result<()> {
    out.extend_from_slice(prefix); crate::json::to_writer_dyn(out, value)
}

fn write_seq<T>(out: &mut Vec<u8>, prefix: &[u8], items: &[T], write: fn(&T, &mut Vec<u8>) -> serde_json::Result<()>) -> serde_json::Result<()> {
    out.extend_from_slice(prefix);
    for (idx, item) in items.iter().enumerate() { if idx > 0 { out.push(b','); } write(item, out)?; }
    out.push(b']');
    Ok(())
}

fn write_json_str_contents(value: &str, out: &mut Vec<u8>) -> serde_json::Result<()> {
    // Matches `serde_json`'s `CompactFormatter` escape table (only `< 0x20`, `"`, and `\`).
    if value.bytes().all(|b| b >= 0x20 && b != b'"' && b != b'\\') { out.extend_from_slice(value.as_bytes()); return Ok(()); }
    let start = out.len();
    crate::json::to_writer_dyn(&mut *out, value)?;
    if out.len() >= start + 2 { out.pop(); out.copy_within(start + 1.., start); out.pop(); }
    Ok(())
}

fn write_file_input(file: &FileInput, out: &mut Vec<u8>) -> serde_json::Result<()> {
    // Destructure exhaustively so adding a field to `FileInput` updates this serializer.
    let FileInput { uri, name, mime, mention, inline } = file;
    let Some(Inline { mime: inline_mime, bytes }) = inline else {
        return crate::json::to_writer_dyn(out, &FileRef { uri, name, mime: mime.as_deref(), mention: mention.as_ref() });
    };
    out.extend_from_slice(b"{\"uri\":\"data:");
    write_json_str_contents(inline_mime, out)?;
    out.extend_from_slice(b";base64,");
    crate::client::base64_into(bytes, out);
    write_field(out, b"\",\"name\":", name.as_str())?;
    if let Some(mime) = mime { write_field(out, b",\"mime\":", mime.as_str())?; }
    if let Some(mention) = mention { write_field(out, b",\"mention\":", mention)?; }
    out.push(b'}');
    Ok(())
}

fn write_comment(comment: &crate::quote::PromptComment, out: &mut Vec<u8>) -> serde_json::Result<()> {
    use crate::quote::{FileComment, NoteComment, PromptComment, Quote};
    match comment {
        PromptComment::Quote(q) => {
            let Quote { text, comment: _, source } = q;
            crate::json::to_writer_dyn(out, &QuoteRef { kind: "quote", text, comment: q.comment(), source: source.as_ref() })
        }
        PromptComment::File(FileComment { path, lines, side, end_side, comment, preview, origin, id: _ }) => {
            let selection = lines.map(|(start_line, end_line)| SelectionRef { start_line, end_line, start_char: 0, end_char: 0, side: *side, end_side: *end_side });
            crate::json::to_writer_dyn(out, &FileCommentRef { path, selection, comment: comment.trim(), preview: preview.as_deref(), origin: *origin })
        }
        PromptComment::Note(NoteComment { origin, label, title, subtitle, icon, subject, comment, href, live_subject: _, live_href: _ }) =>
            crate::json::to_writer_dyn(out, &NoteCommentRef { kind: "note", origin, label, subject, comment: comment.trim(), title: title.as_deref(), subtitle: subtitle.as_deref(), icon: icon.as_deref(), href: href.as_deref() }),
    }
}

fn write_prompt_body(prompt: &Prompt, out: &mut Vec<u8>) -> serde_json::Result<()> {
    // Destructure exhaustively so adding a field to `Prompt` updates this serializer.
    let Prompt { id, text, files, delivery, agents, skills, display_text, catalog_mentions, attachments, command: _, comments, agent, model } = prompt;
    let text = text.as_str();
    write_field(out, b"{\"text\":", text)?;
    if !files.is_empty() { write_seq(out, b",\"files\":[", files, write_file_input)?; }
    if !agents.is_empty() {
        write_seq(out, b",\"agents\":[", agents, |a: &AgentInput, out: &mut Vec<u8>| { let AgentInput { name, mention } = a; crate::json::to_writer_dyn(out, &AgentRef { name, mention: mention.as_ref() }) })?;
    }
    if !skills.is_empty() {
        write_seq(out, b",\"skills\":[", skills, |s: &SkillInput, out: &mut Vec<u8>| { let SkillInput { id, name, mention } = s; crate::json::to_writer_dyn(out, &SkillRef { id, name, mention: mention.as_ref() }) })?;
    }
    if let Some(id) = id { write_field(out, b",\"id\":", id.as_str())?; }
    let display = display_text.as_deref().filter(|&d| d != text);
    let has_text_meta = !catalog_mentions.is_empty() || display.is_some() || !attachments.is_empty() || !comments.is_empty();
    let model_wire = model.as_ref().map(|m| {
        let model::ModelRef { id, provider, variant } = m;
        let variant = variant.as_str();
        ModelWire { provider_id: provider, model_id: id, variant: (!variant.is_empty() && variant != "default").then_some(variant) }
    });
    if has_text_meta || agent.is_some() || model_wire.is_some() {
        out.extend_from_slice(b",\"metadata\":{");
        let mut sep = false;
        if has_text_meta {
            write_field(out, b"\"displayText\":", display.unwrap_or(text))?;
            write_seq(out, b",\"comments\":[", comments, write_comment)?;
            write_field(out, b",\"attachments\":", attachments)?;
            if !catalog_mentions.is_empty() {
                write_field(out, b",\"catalogMentions\":", catalog_mentions)?;
            }
            sep = true;
        }
        if let Some(agent) = agent { if sep { out.push(b','); } write_field(out, b"\"agent\":", agent.as_str())?; sep = true; }
        if let Some(m) = model_wire { if sep { out.push(b','); } write_field(out, b"\"model\":", &m)?; }
        out.push(b'}');
    }
    if let Some(d) = *delivery { write_field(out, b",\"delivery\":", d.as_str())?; }
    out.push(b'}');
    Ok(())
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

/// The comments in `metadata["comments"]` (parsed on its own for command messages, which carry
/// no `displayText`).
pub(crate) fn metadata_comments(metadata: &Value) -> Vec<crate::quote::PromptComment> {
    metadata["comments"]
        .as_array()
        .map(|list| list.iter().filter_map(crate::quote::PromptComment::parse).collect())
        .unwrap_or_default()
}

/// `text` without the quote/comment context appended to a slash command's invocation.
pub(crate) fn strip_command_context<'a>(text: &'a str, comments: &[crate::quote::PromptComment]) -> &'a str {
    let raw = crate::quote::model_text("", comments);
    let ctx = raw.trim();
    if ctx.is_empty() {
        return text;
    }
    if text == ctx {
        return "";
    }
    if let Some(head) = text.strip_suffix(ctx).and_then(|head| head.strip_suffix("\n\n")) {
        return head;
    }
    text
}

/// Stores command-message comments (when `displayText` is absent) and strips their appended
/// context from `text`.
pub(crate) fn apply_command_comments(id: &str, text: &mut String, metadata: &Value) {
    let comments = metadata_comments(metadata);
    if comments.is_empty() {
        return;
    }
    let stripped = strip_command_context(text, &comments);
    if stripped.len() != text.len() {
        text.truncate(stripped.len());
    }
    crate::model::set_user_comments(id, comments);
}

/// Path-referenced [`PathAttachment`]s as `file://` `PromptInput.FileAttachment` values for
/// `POST …/command`, which accepts `files` rather than `metadata.attachments`.
pub fn path_attachment_inputs(
    directory: &str,
    paths: &[PathAttachment],
    mentions: &std::collections::HashMap<String, Vec<Mention>>,
) -> Vec<FileInput> {
    let mut out = Vec::with_capacity(paths.len());
    for r in paths {
        let base = FileInput {
            uri: format!("file://{}", crate::path::encode_path(&crate::path::absolute(directory, &r.path))),
            name: r.name.clone(),
            mime: (!r.mime.is_empty()).then(|| r.mime.clone()),
            ..Default::default()
        };
        let key = path_attachment_key(&r.path);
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
