//! The pure half of sending pills: the prompt text, its `agents`, `skills` and `files`, and the
//! path encoding file mentions use.

use std::collections::HashMap;
use std::ops::Range;

use opencode_kit::client::{AgentInput, FileInput, Mention, SkillInput};
use opencode_kit::mention::{MentionKind, UserMention};
pub use opencode_kit::path::{absolute, encode_path};

/// `parseSessionMention`: an id the server turns back into a session.
pub fn session_id_ok(id: &str) -> bool {
    id.strip_prefix("ses_").is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// `getFilename`: the last segment, ignoring trailing separators.
pub fn filename(path: &str) -> &str {
    opencode_kit::path::basename(path)
}

/// A file's lines sent as context without a mention (`request.ts:187-196`):
/// `file://<path>?start=<a>&end=<b>`.
pub fn context_input(directory: &str, path: &str, start: u32, end: u32) -> FileInput {
    FileInput {
        uri: format!("file://{}?start={start}&end={end}", encode_path(&absolute(directory, path))),
        name: filename(path).to_owned(),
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
            "file" => out.files.push(FileInput {
                uri: format!("file://{}", encode_path(&absolute(directory, value))),
                name: filename(value).to_owned(),
                mime: Some("text/plain".into()),
                mention,
                ..Default::default()
            }),
            // A reference is its folder, named as it was picked (`composer/model.ts:190-198`).
            "reference" => out.files.push(FileInput {
                uri: format!("file://{}", encode_path(&absolute(directory, value))),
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
