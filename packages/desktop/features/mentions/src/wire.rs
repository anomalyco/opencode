//! The pure half of sending pills: the prompt text, its `agents`, `skills` and `files`, and the
//! path encoding file mentions use.

use std::collections::HashMap;
use std::ops::Range;

use opencode_kit::client::{AgentInput, FileInput, Mention, SkillInput};
use opencode_kit::json::lenient::{
    DataList, KeyStr, SeqItem, StrictIgnored, StrictLenientBool, StrictLenientString, strict_map,
};
use opencode_kit::mention::{MentionKind, UserMention};
pub use opencode_kit::path::{absolute, encode_path};
use opencode_search::query::percent_encode;

/// `parseSessionMention`: an id the server turns back into a session.
pub fn session_id_ok(id: &str) -> bool {
    id.strip_prefix("ses_").is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// `getFilename`: the last segment, ignoring trailing separators.
pub fn filename(path: &str) -> &str {
    opencode_kit::path::basename(path)
}

/// Resolves `path` against `directory` using the server's path flavor so POSIX names containing
/// `\` or `C:` stay inside `directory` rather than being misread as Windows paths.
fn server_absolute(directory: &str, path: &str) -> String {
    if opencode_kit::path::windows(directory) || (directory.is_empty() && opencode_kit::path::windows(path)) {
        return absolute(directory, path);
    }
    if path.starts_with('/') {
        return path.to_owned();
    }
    let root = directory.trim_end_matches('/');
    if root.is_empty() { format!("/{path}") } else { format!("{root}/{path}") }
}

/// Server-flavor-aware `file://` URI encoder: handles POSIX (keeping literal `\` percent-encoded
/// as `%5C`), Windows drive paths (`file:///C:/...`), and Windows UNC shares (`file://host/share/...`).
fn file_uri(path: &str) -> String {
    let bytes = path.as_bytes();
    let is_unc = path.starts_with("\\\\") || (path.starts_with("//") && !path.starts_with("///"));
    if is_unc {
        let normalized = path.replace('\\', "/");
        let rest = &normalized[2..];
        let (host, tail) = rest.split_once('/').unwrap_or((rest, ""));
        let mut out = format!("file://{host}");
        if tail.is_empty() {
            out.push('/');
            return out;
        }
        for seg in tail.split('/') {
            out.push('/');
            out.push_str(&percent_encode(seg));
        }
        return out;
    }
    let is_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if is_drive {
        let mut out = String::with_capacity(path.len() + 8);
        out.push_str("file:///");
        for (i, seg) in path.split(['/', '\\']).enumerate() {
            if i > 0 {
                out.push('/');
            }
            if i == 0 {
                out.push_str(seg);
            } else {
                out.push_str(&percent_encode(seg));
            }
        }
        return out;
    }
    let mut out = String::with_capacity(path.len() + 7);
    out.push_str("file://");
    for (i, seg) in path.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(&percent_encode(seg));
    }
    out
}

fn server_filename(path: &str) -> &str {
    if opencode_kit::path::windows(path) {
        return filename(path);
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed.rsplit('/').next().unwrap_or(trimmed) }
}

/// A file's lines sent as context without a mention (`request.ts:187-196`):
/// `file://<path>?start=<a>&end=<b>`.
pub fn context_input(directory: &str, path: &str, start: u32, end: u32) -> FileInput {
    let abs = server_absolute(directory, path);
    FileInput {
        uri: format!("{}?start={start}&end={end}", file_uri(&abs)),
        name: server_filename(&abs).to_owned(),
        mime: Some("text/plain".into()),
        ..Default::default()
    }
}

/// What a prompt sends for its pills.
#[derive(Debug, Default, PartialEq)]
pub struct Wire {
    pub text: String,
    /// The text as typed (session pills show titles).
    pub display: String,
    pub agents: Vec<AgentInput>,
    pub skills: Vec<SkillInput>,
    /// File mentions as `file://` references the server reads.
    pub files: Vec<FileInput>,
    /// Inline `@` mentions targeting attached prompt media (keyed by attachment key, `opencode#68157`).
    pub attachment_mentions: HashMap<String, Vec<Mention>>,
    /// The badges a local echo of `text` shows until the server's copy lands, as bytes of
    /// `text`. Session mentions aren't here: the bubble finds their `@session:` tokens itself.
    pub marks: Vec<UserMention>,
}

/// `text`'s trimmed span as byte offsets, and the pills inside it (empty ones and ones spanning
/// an edge dropped).
pub fn inside_trimmed<'a, S>(text: &str, pills: &'a [(Range<usize>, S)]) -> (usize, usize, impl Iterator<Item = &'a (Range<usize>, S)>) {
    let lead = text.len() - text.trim_start().len();
    let end = lead + text.trim().len();
    (lead, end, pills.iter().filter(move |(r, _)| r.start >= lead && r.end <= end && r.start < r.end))
}

/// The prompt for `text` (trimmed) and its pills (byte range, id). Session pills become
/// `@session:<id>`, moving the mentions after them; offsets count UTF-16 units. File paths
/// resolve against `directory`.
#[inline]
pub fn wire<S: AsRef<str>>(text: &str, pills: &[(Range<usize>, S)], directory: &str, skill_name: impl Fn(&str) -> String) -> Wire {
    wire_with(text, pills, directory, skill_name, |_| false)
}

/// Like [`wire`], resolving `attachment:<key>` pills whose mime is `image/*` via `is_image`.
#[inline]
pub fn wire_with<S: AsRef<str>>(
    text: &str,
    pills: &[(Range<usize>, S)],
    directory: &str,
    skill_name: impl Fn(&str) -> String,
    is_image: impl Fn(&str) -> bool,
) -> Wire {
    wire_resolved(text, pills, directory, skill_name, |id| is_image(id).then_some(MentionKind::Image))
}

#[inline]
fn wire_resolved<S: AsRef<str>>(
    text: &str,
    pills: &[(Range<usize>, S)],
    directory: &str,
    skill_name: impl Fn(&str) -> String,
    resolve_attachment: impl Fn(&str) -> Option<MentionKind>,
) -> Wire {
    let (lead, end, inside) = inside_trimmed(text, pills);
    let mut flat: Vec<(usize, &Range<usize>, &str)> = inside.enumerate().map(|(i, (r, s))| (i, r, s.as_ref())).collect();
    wire_resolved_inner(text, lead..end, &mut flat, directory, &skill_name, &resolve_attachment)
}

fn wire_resolved_inner(
    text: &str,
    span: Range<usize>,
    pills: &mut [(usize, &Range<usize>, &str)],
    directory: &str,
    skill_name: &dyn Fn(&str) -> String,
    resolve_attachment: &dyn Fn(&str) -> Option<MentionKind>,
) -> Wire {
    let trimmed = text.trim();
    pills.sort_unstable_by_key(|&(idx, r, _)| (r.start, idx));
    let mut out = Wire { display: trimmed.to_owned(), ..Default::default() };
    let utf16 = |s: &str| s.encode_utf16().count();
    let mut at = span.start;
    for &(_, range, id) in &*pills {
        if range.start < at {
            continue;
        }
        out.text.push_str(&text[at..range.start]);
        let shown = &text[range.clone()];
        let (kind, value) = id.split_once(':').unwrap_or(("", id));
        let content = match kind {
            "session" if session_id_ok(value) => format!("@session:{value}"),
            _ => shown.to_owned(),
        };
        let start = utf16(&out.text);
        let at_byte = out.text.len();
        out.text.push_str(&content);
        if kind != "session"
            && let Some(mut k) = super::badge::kind_for(id, shown)
        {
            if kind == "attachment"
                && let Some(resolved) = resolve_attachment(value)
            {
                k = resolved;
            }
            out.marks.push(UserMention { range: at_byte..out.text.len(), kind: k });
        }
        let mention = Some(Mention { start, end: start + utf16(&content), text: content.clone() });
        match kind {
            "agent" => out.agents.push(AgentInput { name: value.to_owned(), mention }),
            "skill" => out.skills.push(SkillInput { id: value.to_owned(), name: skill_name(value), mention }),
            "file" => {
                let abs = server_absolute(directory, value);
                out.files.push(FileInput {
                    uri: file_uri(&abs),
                    name: server_filename(&abs).to_owned(),
                    mime: Some("text/plain".into()),
                    mention,
                    ..Default::default()
                });
            }
            // A reference is its folder, named as it was picked (`composer/model.ts:190-198`).
            "reference" => out.files.push(FileInput {
                uri: file_uri(&server_absolute(directory, value)),
                name: shown.trim_start_matches('@').to_owned(),
                mime: Some("application/x-directory".into()),
                mention,
                ..Default::default()
            }),
            // Attached prompt media mentions attach to their inline or path attachment on send (`opencode#68157`).
            "attachment" => {
                if let Some(m) = mention {
                    out.attachment_mentions.entry(value.to_owned()).or_default().push(m);
                }
            }
            // Session mentions are already encoded inline as `@session:<id>` in `out.text` above.
            "session" => {}
            // Official decodes a closed `ContentPart` schema union and leaves non-matching parts
            // as plain text in `text` (`packages/app/src/composer/request.ts:126-154`); log any
            // unrecognized pill kind here so a malformed/unprefixed pill never vanishes silently.
            other => {
                eprintln!("opencode-mentions: unrecognized mention pill kind {other:?} (id={id:?}, text={shown:?}); sent as plain text");
            }
        }
        at = range.end;
    }
    out.text.push_str(&text[at..span.end]);
    out
}

/// The prompt's text and mentions for what's in the composer.
pub fn mention_wire(host: &dyn crate::MentionsHost) -> Wire {
    let composer = host.composer();
    let pills: Vec<_> = composer.pills().collect();
    let directory = host.active_directory();
    let server = host.server_key();
    let skills = host.mentions().skills(&server);
    let attached = if pills.iter().any(|(_, pid)| pid.starts_with("attachment:")) {
        host.mention_attachments()
    } else {
        Vec::new()
    };
    wire_resolved(
        &composer.text,
        &pills,
        &directory,
        |id| skills.iter().find(|s| s.id == id).map_or_else(|| id.to_owned(), |s| s.name.clone()),
        |att_id| attached.iter().find(|a| a.id == att_id).and_then(|a| super::badge::attached_kind(&a.mime)),
    )
}

// ---------------------------------------------------------------------------------------------
// Zero-DOM streaming catalog decoders (`/api/agent`, `/api/skill`, `/api/reference`)

struct WireSubagent(Option<(String, String)>);

impl SeqItem for WireSubagent {
    type Out = (String, String);
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WireSubagent, WireSubagent(None), |map| {
    let mut hidden = false;
    let mut mode: Option<String> = None;
    let mut id: Option<String> = None;
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "hidden" => hidden = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            "mode" => mode = map.next_value::<StrictLenientString>()?.0,
            "id" => id = map.next_value::<StrictLenientString>()?.0,
            "name" => name = map.next_value::<StrictLenientString>()?.0,
            "description" => description = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }

    if hidden || mode.as_deref() == Some("primary") {
        return Ok(WireSubagent(None));
    }
    let Some(agent_id) = id.or(name) else {
        return Ok(WireSubagent(None));
    };
    Ok(WireSubagent(Some((agent_id, description.unwrap_or_default()))))
});

/// Streams `GET /api/agent` JSON bytes directly into `(id_or_name, description)` subagents,
/// draining unread agent `"prompt"` and `"permission"` payloads via [`StrictIgnored`].
pub fn parse_subagents_bytes(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    opencode_kit::json::from_slice::<DataList<WireSubagent>>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

struct WireSkill(Option<crate::Skill>);

impl SeqItem for WireSkill {
    type Out = crate::Skill;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WireSkill, WireSkill(None), |map| {
    let mut id: Option<String> = None;
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => id = map.next_value::<StrictLenientString>()?.0,
            "name" => name = map.next_value::<StrictLenientString>()?.0,
            "description" => description = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }

    let Some(id) = id else {
        return Ok(WireSkill(None));
    };
    let name = name.unwrap_or_else(|| id.clone());
    Ok(WireSkill(Some(crate::Skill { id, name, description: description.unwrap_or_default() })))
});

/// Streams `GET /api/skill` JSON bytes directly into [`crate::Skill`] entries, draining multi-20 KiB
/// `SKILL.md` `"content"` strings via [`StrictIgnored`].
pub fn parse_skills_bytes(bytes: &[u8]) -> Result<Vec<crate::Skill>, String> {
    opencode_kit::json::from_slice::<DataList<WireSkill>>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

#[derive(Default)]
struct WireRefSource {
    ty: Option<String>,
    repository: Option<String>,
    path: Option<String>,
}

strict_map!('de, WireRefSource, WireRefSource::default(), |map| {
    let mut out = WireRefSource::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => out.ty = map.next_value::<StrictLenientString>()?.0,
            "repository" => out.repository = map.next_value::<StrictLenientString>()?.0,
            "path" => out.path = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

struct WireReference(Option<crate::Reference>);

impl SeqItem for WireReference {
    type Out = crate::Reference;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WireReference, WireReference(None), |map| {
    let mut hidden = false;
    let mut name: Option<String> = None;
    let mut path: Option<String> = None;
    let mut description: Option<String> = None;
    let mut source = WireRefSource::default();

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "hidden" => hidden = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            "name" => name = map.next_value::<StrictLenientString>()?.0,
            "path" => path = map.next_value::<StrictLenientString>()?.0,
            "description" => description = map.next_value::<StrictLenientString>()?.0,
            "source" => source = map.next_value::<WireRefSource>()?,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }

    if hidden {
        return Ok(WireReference(None));
    }
    let (Some(name), Some(path)) = (name, path) else {
        return Ok(WireReference(None));
    };
    let from = if source.ty.as_deref() == Some("git") { source.repository } else { source.path };
    Ok(WireReference(Some(crate::Reference {
        name,
        path,
        description: description.or(from).unwrap_or_default(),
    })))
});

/// Streams `GET /api/reference` JSON bytes directly into [`crate::Reference`] entries while draining
/// unread fields via [`StrictIgnored`].
pub fn parse_references_bytes(bytes: &[u8]) -> Result<Vec<crate::Reference>, String> {
    opencode_kit::json::from_slice::<DataList<WireReference>>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}
