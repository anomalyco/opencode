//! What a prompt says about things other than its words, as Desktop sends it (`PromptComment`,
//! `composer/comment-note.ts`): text quoted from the conversation, and comments on lines of a
//! file. Each is lines in the prompt's `text` and an entry in `metadata.comments`; a file
//! comment also attaches its lines as a file.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use serde_json::Value;

/// One comment a prompt carries (Desktop's `PromptComment`: quote, file line comment, or note).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(untagged)]
pub enum PromptComment {
    Quote(Quote),
    File(FileComment),
    Note(NoteComment),
}

// Single-pass map decoder preserving `#[serde(untagged)]` variant order (`Quote`, `File`, `Note`)
// without monomorphizing Serde's `ContentDeserializer`.
impl<'de> serde::Deserialize<'de> for PromptComment {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{self, IgnoredAny, MapAccess, Visitor};

        const NO_MATCH: &str = "data did not match any variant of untagged enum PromptComment";

        #[derive(serde::Deserialize)]
        #[serde(field_identifier, rename_all = "snake_case")]
        enum Field {
            Text, Comment, Source, Path, Lines, Side, EndSide, Preview,
            Origin, Id, Label, Title, Subtitle, Icon, Subject, Href,
            #[serde(other)]
            Ignore,
        }

        #[derive(Default)]
        struct Fields {
            text: Option<String>,
            comment: Option<Option<String>>,
            source: Option<Option<Value>>,
            path: Option<String>,
            lines: Option<Option<(u32, u32)>>,
            side: Option<Option<DiffSide>>,
            end_side: Option<Option<DiffSide>>,
            preview: Option<Option<String>>,
            origin: Option<Option<String>>,
            id: Option<Option<String>>,
            label: Option<String>,
            title: Option<Option<String>>,
            subtitle: Option<Option<String>>,
            icon: Option<Option<String>>,
            subject: Option<String>,
            href: Option<Option<String>>,
        }

        fn take<'a, A: MapAccess<'a>, T: serde::Deserialize<'a>>(
            slot: &mut Option<T>,
            map: &mut A,
            name: &'static str,
        ) -> Result<(), A::Error> {
            if slot.is_some() { return Err(de::Error::duplicate_field(name)); }
            *slot = Some(map.next_value()?);
            Ok(())
        }

        struct PromptCommentVisitor;

        impl<'de> Visitor<'de> for PromptCommentVisitor {
            type Value = PromptComment;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a prompt comment object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut f = Fields::default();
                while let Some(field) = map.next_key::<Field>()? {
                    match field {
                        Field::Text => take(&mut f.text, &mut map, "text")?,
                        Field::Comment => take(&mut f.comment, &mut map, "comment")?,
                        Field::Source => take(&mut f.source, &mut map, "source")?,
                        Field::Path => take(&mut f.path, &mut map, "path")?,
                        Field::Lines => take(&mut f.lines, &mut map, "lines")?,
                        Field::Side => take(&mut f.side, &mut map, "side")?,
                        Field::EndSide => take(&mut f.end_side, &mut map, "end_side")?,
                        Field::Preview => take(&mut f.preview, &mut map, "preview")?,
                        Field::Origin => take(&mut f.origin, &mut map, "origin")?,
                        Field::Id => take(&mut f.id, &mut map, "id")?,
                        Field::Label => take(&mut f.label, &mut map, "label")?,
                        Field::Title => take(&mut f.title, &mut map, "title")?,
                        Field::Subtitle => take(&mut f.subtitle, &mut map, "subtitle")?,
                        Field::Icon => take(&mut f.icon, &mut map, "icon")?,
                        Field::Subject => take(&mut f.subject, &mut map, "subject")?,
                        Field::Href => take(&mut f.href, &mut map, "href")?,
                        Field::Ignore => { map.next_value::<IgnoredAny>()?; }
                    }
                }
                if let Some(text) = f.text {
                    return Ok(PromptComment::Quote(Quote {
                        text, comment: f.comment.flatten(), source: f.source.flatten(),
                    }));
                }
                let file_origin = match f.origin.as_ref().and_then(Option::as_deref) {
                    None => Some(None),
                    Some("review") => Some(Some(CommentOrigin::Review)),
                    Some("file") => Some(Some(CommentOrigin::File)),
                    Some(_) => None,
                };
                let comment = match (f.path, file_origin, f.comment) {
                    (Some(path), Some(origin), Some(Some(comment))) => {
                        return Ok(PromptComment::File(FileComment {
                            path, lines: f.lines.flatten(), side: f.side.flatten(), end_side: f.end_side.flatten(),
                            comment, preview: f.preview.flatten(), origin, id: f.id.flatten(),
                        }));
                    }
                    (_, _, comment) => comment,
                };
                if let (Some(Some(origin)), Some(label), Some(subject)) = (f.origin, f.label, f.subject) {
                    let comment = match comment {
                        None => String::new(),
                        Some(Some(c)) => c,
                        Some(None) => return Err(de::Error::custom(NO_MATCH)),
                    };
                    return Ok(PromptComment::Note(NoteComment {
                        origin, label, title: f.title.flatten(), subtitle: f.subtitle.flatten(),
                        icon: f.icon.flatten(), subject, comment, href: f.href.flatten(),
                        live_subject: None, live_href: None,
                    }));
                }
                Err(de::Error::custom(NO_MATCH))
            }
        }

        deserializer.deserialize_map(PromptCommentVisitor)
    }
}

impl From<Quote> for PromptComment { fn from(q: Quote) -> Self { Self::Quote(q) } }
impl From<FileComment> for PromptComment { fn from(f: FileComment) -> Self { Self::File(f) } }
impl From<NoteComment> for PromptComment { fn from(n: NoteComment) -> Self { Self::Note(n) } }

impl PromptComment {
    /// What the model reads (`formatQuoteComment`, `formatCommentNote`, `formatNoteComment`).
    pub fn prompt_text(&self) -> String { let mut out = String::new(); self.write_prompt_text(&mut out); out }
    fn write_prompt_text(&self, out: &mut String) {
        match self { Self::Quote(q) => q.write_prompt_text(out), Self::File(f) => f.write_prompt_text(out), Self::Note(n) => n.write_prompt_text(out) }
    }
    /// The trimmed comment, when there's one.
    pub fn comment(&self) -> Option<&str> {
        match self {
            Self::Quote(q) => q.comment(),
            Self::File(f) => Some(f.comment.trim()).filter(|c| !c.is_empty()),
            Self::Note(n) => Some(n.comment.trim()).filter(|c| !c.is_empty()),
        }
    }
    pub fn json(&self) -> Value {
        match self { Self::Quote(q) => q.json(), Self::File(f) => f.json(), Self::Note(n) => n.json() }
    }
    /// A `metadata.comments` entry (`decodePromptComment`): a note, quote, or file comment.
    pub fn parse(v: &Value) -> Option<PromptComment> {
        NoteComment::parse(v).map(Self::Note).or_else(|| Quote::parse(v).map(Self::Quote)).or_else(|| FileComment::parse(v).map(Self::File))
    }
    pub fn quote(&self) -> Option<&Quote> { match self { Self::Quote(q) => Some(q), _ => None } }
    pub fn quote_mut(&mut self) -> Option<&mut Quote> { match self { Self::Quote(q) => Some(q), _ => None } }
    pub fn file(&self) -> Option<&FileComment> { match self { Self::File(f) => Some(f), _ => None } }
    pub fn note(&self) -> Option<&NoteComment> { match self { Self::Note(n) => Some(n), _ => None } }
}

/// A note attached by a plugin (Desktop's `NoteComment`, `composer/schema.ts`, `browser/comment.ts`):
/// an element annotation or whole-page browser note with optional live ref subject kept in-process.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NoteComment {
    pub origin: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub subject: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    /// Live subject carrying an in-process browser `@eN` ref; never serialized to wire metadata.
    #[serde(skip)]
    pub live_subject: Option<String>,
    /// Live href (`<tabId>#<ref>`) for revealing/highlighting while live; never serialized.
    #[serde(skip)]
    pub live_href: Option<String>,
}

impl NoteComment {
    /// `formatNoteComment` (`packages/app/src/composer/comment-note.ts:55-58`).
    pub fn prompt_text(&self) -> String { let mut out = String::new(); self.write_prompt_text(&mut out); out }
    fn write_prompt_text(&self, out: &mut String) {
        if self.origin == "mcp-app" { out.push_str(&self.subject); return; }
        let subject = self.live_subject.as_deref().unwrap_or(&self.subject);
        let trimmed = self.comment.trim();
        if trimmed.is_empty() {
            out.reserve("The user referenced .".len() + subject.len());
            out.push_str("The user referenced "); out.push_str(subject); out.push('.');
        } else {
            out.reserve("The user made the following comment regarding : ".len() + subject.len() + trimmed.len());
            out.push_str("The user made the following comment regarding ");
            out.push_str(subject); out.push_str(": "); out.push_str(trimmed);
        }
    }

    /// Durable `metadata.comments` entry (omits process-local `live_*` fields).
    pub fn json(&self) -> Value {
        // One sized map in the wire's key order (`preserve_order`), no `json!` tree or lookups.
        let mut m = serde_json::Map::with_capacity(9);
        m.insert("type".into(), "note".into());
        m.insert("origin".into(), self.origin.as_str().into());
        m.insert("label".into(), self.label.as_str().into());
        m.insert("subject".into(), self.subject.as_str().into());
        m.insert("comment".into(), self.comment.trim().into());
        for (key, v) in [
            ("title", &self.title),
            ("subtitle", &self.subtitle),
            ("icon", &self.icon),
            ("href", &self.href),
        ] {
            if let Some(v) = v {
                m.insert(key.into(), v.as_str().into());
            }
        }
        Value::Object(m)
    }

    pub fn parse(v: &Value) -> Option<NoteComment> {
        if v["type"] != "note" { return None; }
        let opt = |k: &str| v[k].as_str().map(str::to_owned);
        Some(NoteComment {
            origin: v["origin"].as_str()?.to_owned(), label: v["label"].as_str()?.to_owned(),
            title: opt("title"), subtitle: opt("subtitle"), icon: opt("icon"),
            subject: v["subject"].as_str()?.to_owned(),
            comment: v["comment"].as_str().unwrap_or_default().to_owned(),
            href: opt("href"), live_subject: None, live_href: None,
        })
    }
}

/// Which view a file comment was written in (`commentOrigin`), whose plugin reveals it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommentOrigin {
    Review,
    File,
}

/// Which side of a diff a file comment's line refers to (`"deletions"` / `"additions"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DiffSide {
    #[serde(rename = "deletions")]
    Deletions,
    #[serde(rename = "additions")]
    Additions,
}

impl DiffSide {
    pub(crate) fn from_wire(s: &str) -> Option<Self> {
        match s { "deletions" => Some(Self::Deletions), "additions" => Some(Self::Additions), _ => None }
    }
    const fn as_wire(self) -> &'static str {
        match self { Self::Deletions => "deletions", Self::Additions => "additions" }
    }
    const fn label(self) -> &'static str {
        match self { Self::Deletions => "old version", Self::Additions => "new version" }
    }
}

/// A comment on lines of a file (Desktop's `PromptFileComment`, `comment-note.ts:8-15`): `path`
/// as the workspace names it, its 1-based lines, the comment, and the first two of the lines
/// (`previewSelectedLines`). `id` is the line comment it came from, which the composer's card
/// opens and which never goes on the wire.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FileComment {
    pub path: String,
    pub lines: Option<(u32, u32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<DiffSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_side: Option<DiffSide>,
    pub comment: String,
    pub preview: Option<String>,
    pub origin: Option<CommentOrigin>,
    #[serde(default)]
    pub id: Option<String>,
}

impl FileComment {
    /// Whether either end of the comment refers to the diff's removed (`deletions`) side.
    pub fn touches_deletions(&self) -> bool { self.side == Some(DiffSide::Deletions) || self.end_side == Some(DiffSide::Deletions) }
    /// `formatCommentNote`: the lines in order, or "this file".
    pub fn prompt_text(&self) -> String { let mut out = String::new(); self.write_prompt_text(&mut out); out }

    fn write_prompt_text(&self, out: &mut String) {
        use std::fmt::Write as _;

        let comment = self.comment.trim();
        out.reserve(108 + self.path.len() + comment.len());
        out.push_str("The user made the following comment regarding ");
        match self.lines {
            None => out.push_str("this file"),
            Some((a, b)) => {
                let (a, b, sa, sb) = if a <= b { (a, b, self.side, self.end_side) } else { (b, a, self.end_side, self.side) };
                match (sa, sb) {
                    (Some(s1), Some(s2)) if s1 != s2 => {
                        write!(out, "line {a} ({}) through line {b} ({})", s1.label(), s2.label()).ok();
                    }
                    _ => {
                        if a == b { write!(out, "line {a}").ok(); } else { write!(out, "lines {a} through {b}").ok(); }
                        if let Some(s) = sa.or(sb) { write!(out, " ({})", s.label()).ok(); }
                    }
                }
            }
        }
        out.push_str(" of ");
        out.push_str(&self.path);
        out.push_str(": ");
        out.push_str(comment);
    }

    /// Its `metadata.comments` entry, as Desktop's `request.ts` builds it (no `type`).
    pub fn json(&self) -> Value {
        // One sized map in the wire's key order (`preserve_order`), no `json!` tree or lookups.
        let mut m = serde_json::Map::with_capacity(5);
        m.insert("path".into(), self.path.as_str().into());
        if let Some((a, b)) = self.lines {
            let cap = 4 + usize::from(self.side.is_some()) + usize::from(self.end_side.is_some());
            let mut sel = serde_json::Map::with_capacity(cap);
            sel.insert("startLine".into(), a.into());
            sel.insert("endLine".into(), b.into());
            sel.insert("startChar".into(), 0u32.into());
            sel.insert("endChar".into(), 0u32.into());
            if let Some(s) = self.side { sel.insert("side".into(), s.as_wire().into()); }
            if let Some(s) = self.end_side { sel.insert("endSide".into(), s.as_wire().into()); }
            m.insert("selection".into(), Value::Object(sel));
        }
        m.insert("comment".into(), self.comment.trim().into());
        if let Some(p) = &self.preview {
            m.insert("preview".into(), p.as_str().into());
        }
        if let Some(o) = self.origin {
            let origin = match o {
                CommentOrigin::Review => "review",
                CommentOrigin::File => "file",
            };
            m.insert("origin".into(), origin.into());
        }
        Value::Object(m)
    }

    pub fn parse(v: &Value) -> Option<FileComment> {
        if !v["type"].is_null() && v["type"] != "file" {
            return None;
        }
        let path = v["path"].as_str()?.to_owned();
        let comment = v["comment"].as_str()?.to_owned();
        let line = |k: &str| v["selection"][k].as_u64().and_then(|n| u32::try_from(n).ok());
        let lines = line("startLine").zip(line("endLine"));
        let side = |k: &str| lines.and_then(|_| v["selection"][k].as_str()).and_then(DiffSide::from_wire);
        let (side, end_side) = (side("side"), side("endSide"));
        let origin = match v["origin"].as_str() {
            Some("review") => Some(CommentOrigin::Review),
            Some("file") => Some(CommentOrigin::File),
            _ => None,
        };
        Some(FileComment { path, lines, side, end_side, comment, preview: v["preview"].as_str().map(str::to_owned), origin, id: None })
    }

    /// The card's `:3` or `:3-5` (`CommentCard`).
    pub fn lines_label(&self) -> String {
        match self.lines {
            None => String::new(),
            Some((a, b)) if a == b => format!(":{a}"),
            Some((a, b)) => format!(":{a}-{b}"),
        }
    }
}

/// One quote (Desktop's `QuoteComment`), with the comment the user wrote about it, if any.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Quote {
    pub text: String,
    pub comment: Option<String>,
    /// Where text quoted from outside the timeline came from (Desktop's `QuoteSource`: `label`,
    /// `icon`, `subject`), kept as it was sent; none for a quote from the conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Value>,
}

impl Quote {
    /// What the model reads (Desktop's `formatQuoteComment`, `composer/comment-note.ts`): a
    /// reply-style blockquote, named only when it came from another source, with the comment
    /// under it. Every quoted line is prefixed, so quoted text can't end the quote early and
    /// read as the user's own words.
    pub fn prompt_text(&self) -> String { let mut out = String::new(); self.write_prompt_text(&mut out); out }

    fn write_prompt_text(&self, out: &mut String) {
        let from = self.subject();
        let comment = self.comment();
        let line_count = self.text.bytes().filter(|&b| b == b'\n').count() + 1;
        let extra = from.map_or(0, |s| s.len() + 7)
            + self.text.len()
            + line_count.saturating_mul(2)
            + comment.map_or(0, |c| c.len() + 2);
        out.reserve(extra);
        if let Some(s) = from {
            out.push_str("From ");
            out.push_str(s);
            out.push_str(":\n");
        }
        for (i, line) in self.text.split('\n').enumerate() {
            if i > 0 {
                out.push('\n');
            }
            if line.is_empty() {
                out.push('>');
            } else {
                out.push_str("> ");
                out.push_str(line);
            }
        }
        if let Some(c) = comment {
            out.push_str("\n\n");
            out.push_str(c);
        }
    }

    /// What prompts sent before opencode#66247 carry for it: read, to find the user's own
    /// words in such a message, never sent.
    pub fn legacy_prompt_text(&self) -> String { let mut out = String::new(); self.write_legacy_prompt_text(&mut out); out }

    fn write_legacy_prompt_text(&self, out: &mut String) {
        let subject = self.subject().unwrap_or("earlier in the conversation");
        let comment = self.comment();
        let line_count = self.text.bytes().filter(|&b| b == b'\n').count() + 1;
        let extra = "The user quoted the following from :\n".len()
            + subject.len()
            + self.text.len()
            + line_count.saturating_mul(2)
            + comment.map_or(0, |c| {
                "\n\nThe user made the following comment regarding this quote: ".len() + c.len()
            });
        out.reserve(extra);
        out.push_str("The user quoted the following from ");
        out.push_str(subject);
        out.push_str(":\n");
        for (i, line) in self.text.split('\n').enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str("> ");
            out.push_str(line);
        }
        if let Some(c) = comment {
            out.push_str("\n\nThe user made the following comment regarding this quote: ");
            out.push_str(c);
        }
    }

    /// The source's name as the model reads it (`source.subject`).
    fn subject(&self) -> Option<&str> { self.source.as_ref()?["subject"].as_str() }
    /// The source's name on the card while the quote has no comment (`source.label`).
    pub fn source_label(&self) -> Option<&str> { self.source.as_ref()?["label"].as_str() }
    /// The source's icon on the card, by Desktop's icon name (`source.icon`).
    pub fn source_icon(&self) -> Option<&str> { self.source.as_ref()?["icon"].as_str() }
    /// The trimmed comment, when there's one to send.
    pub fn comment(&self) -> Option<&str> { self.comment.as_deref().map(str::trim).filter(|c| !c.is_empty()) }

    /// Its `metadata.comments` entry: the comment travels only when the user wrote one.
    pub fn json(&self) -> Value {
        // One sized map in the wire's key order (`preserve_order`), no `json!` tree or lookups.
        let mut m = serde_json::Map::with_capacity(4);
        m.insert("type".into(), "quote".into());
        m.insert("text".into(), self.text.as_str().into());
        if let Some(c) = self.comment() {
            m.insert("comment".into(), c.into());
        }
        if let Some(source) = &self.source {
            m.insert("source".into(), source.clone());
        }
        Value::Object(m)
    }

    pub fn parse(v: &Value) -> Option<Quote> {
        if v["type"] != "quote" {
            return None;
        }
        let text = v["text"].as_str()?.to_owned();
        Some(Quote { text, comment: v["comment"].as_str().map(str::to_owned), source: v["source"].is_object().then(|| v["source"].clone()) })
    }
}

/// Where a quote from outside the timeline came from, as Desktop keeps it with the draft and the
/// sent message (`QuoteSource`, `ComposerQuote.source`): `label` and `icon` for its card,
/// `subject` for the model's `From <subject>:` line, which isn't localized.
pub fn source(label: &str, icon: &str, subject: &str) -> Value {
    serde_json::json!({ "label": label, "icon": icon, "subject": subject })
}

/// A prompt's `text` as the model reads it (Desktop's `buildPromptRequest`, `composer/request.ts`):
/// the quotes lead, like an email reply, each a block of its own; then `body` (the user's words
/// and the `Attached file:` lines, [`crate::prompt::path_lines`]) with the notes and file
/// comments on the lines after it.
pub fn model_text(body: &str, comments: &[PromptComment]) -> String {
    let mut out = String::with_capacity(body.len());
    let mut has_block = false;
    for comment in comments.iter().filter(|c| c.quote().is_some()) {
        if has_block {
            out.push_str("\n\n");
        }
        let before = out.len();
        comment.write_prompt_text(&mut out);
        if out.len() > before {
            has_block = true;
        } else if has_block {
            out.truncate(before - 2);
        }
    }
    let has_rest = comments.iter().any(|c| c.quote().is_none());
    if !body.is_empty() || has_rest {
        if has_block {
            out.push_str("\n\n");
        }
        let before_body = out.len();
        let mut has_line = false;
        if !body.is_empty() {
            out.push_str(body);
            has_line = true;
        }
        for comment in comments.iter().filter(|c| c.quote().is_none()) {
            if has_line { out.push('\n'); }
            let before = out.len();
            comment.write_prompt_text(&mut out);
            if out.len() > before { has_line = true; } else if has_line { out.pop(); }
        }
        if out.len() == before_body && has_block {
            out.truncate(before_body - 2);
        }
    }
    out
}

/// The user's own words in `text`, a prompt [`model_text`] built from `comments` and the
/// `Attached file:` lines `refs`; none when `text` isn't built that way. `legacy` reads a
/// prompt sent before opencode#66247, whose quotes came last, among the other comments.
pub fn typed_text<'a>(text: &'a str, refs: &[String], comments: &[PromptComment], legacy: bool) -> Option<&'a str> {
    let strip_tail = |text: &'a str, tail: &str| {
        if tail.is_empty() {
            return Some(text);
        }
        text.strip_suffix(tail).map(|head| head.strip_suffix('\n').unwrap_or(head))
    };
    let mut buf = String::new();
    if legacy {
        let mut has_item = false;
        for r in refs {
            if has_item {
                buf.push('\n');
            }
            buf.push_str(r);
            has_item = true;
        }
        for c in comments {
            if has_item { buf.push('\n'); }
            let before = buf.len();
            match c.quote() {
                Some(q) => q.write_legacy_prompt_text(&mut buf),
                None => c.write_prompt_text(&mut buf),
            }
            if buf.len() > before { has_item = true; } else if has_item { buf.pop(); }
        }
        return strip_tail(text, &buf);
    }
    let mut has_quote = false;
    for c in comments.iter().filter(|c| c.quote().is_some()) {
        if has_quote {
            buf.push_str("\n\n");
        }
        c.write_prompt_text(&mut buf);
        has_quote = true;
    }
    let body = match text.strip_prefix(buf.as_str())? {
        rest if buf.is_empty() || rest.is_empty() => rest,
        rest => rest.strip_prefix("\n\n")?,
    };
    buf.clear();
    let mut has_item = false;
    for r in refs {
        if has_item {
            buf.push('\n');
        }
        buf.push_str(r);
        has_item = true;
    }
    for c in comments.iter().filter(|c| c.quote().is_none()) {
        if has_item { buf.push('\n'); }
        let before = buf.len();
        c.write_prompt_text(&mut buf);
        if buf.len() > before { has_item = true; } else if has_item { buf.pop(); }
    }
    strip_tail(body, &buf)
}

/// The paths a comment names with `@`, as written (Desktop's `parseCommentMentions`,
/// `composer/request.ts:67-77`): an `@` at the start or after a space or an opening `([{"'`,
/// up to the next space, less trailing punctuation. A session mention (`@session:ses_…`) isn't
/// a path.
pub fn comment_mentions(comment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut prev: Option<char> = None;
    let mut at = 0;
    while let Some(c) = comment[at..].chars().next() {
        let next = at + c.len_utf8();
        let word = (c == '@' && prev.is_none_or(|p| p.is_whitespace() || "([{\"'".contains(p))).then(|| {
            let rest = &comment[next..];
            &rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())]
        });
        let Some(word) = word.filter(|w| !w.is_empty()) else {
            prev = Some(c);
            at = next;
            continue;
        };
        let path = word.trim_end_matches(['.', ',', '!', '?', ';', ':', ')', '}', ']', '"', '\'']);
        if !path.is_empty() && !session_mention(path) {
            out.push(path.to_owned());
        }
        prev = word.chars().next_back();
        at = next + word.len();
    }
    out
}

/// What `parseSessionMention` takes `@<path>` for: `session:` and a whole generated session id.
fn session_mention(path: &str) -> bool {
    path.strip_prefix("session:ses_").is_some_and(|id| id.len() == 26 && id.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// The paths the comments mention, in order (Desktop's `commentMentions`).
pub fn mentions(comments: &[PromptComment]) -> Vec<String> {
    comments.iter().filter_map(PromptComment::comment).flat_map(comment_mentions).collect()
}

/// The comments in a user message's `metadata`, read only beside a `displayText`, as Desktop's
/// `readPromptPresentation` does (prompts from other clients have no comments list).
pub fn parse_metadata(metadata: &Value) -> Option<(String, Vec<PromptComment>)> {
    let display = metadata["displayText"].as_str()?;
    let comments = metadata["comments"].as_array()?;
    Some((display.to_owned(), comments.iter().filter_map(PromptComment::parse).collect()))
}

static QUOTE_STORE: OnceLock<RwLock<HashMap<String, Arc<[PromptComment]>>>> = OnceLock::new();
static QUOTE_COUNT: AtomicUsize = AtomicUsize::new(0);
static EMPTY_COMMENTS: OnceLock<Arc<[PromptComment]>> = OnceLock::new();

/// User messages' comments, by message id, kept beside `Message::User` like its files.
fn store() -> &'static RwLock<HashMap<String, Arc<[PromptComment]>>> { QUOTE_STORE.get_or_init(Default::default) }

pub(crate) fn has_entries() -> bool { QUOTE_COUNT.load(Ordering::Acquire) > 0 }

pub(crate) fn estimated_bytes() -> usize {
    let Some(lock) = QUOTE_STORE.get() else { return 0 };
    let map = lock.read().unwrap_or_else(PoisonError::into_inner);
    let mut total = map
        .capacity()
        .saturating_mul(size_of::<String>() + size_of::<Arc<[PromptComment]>>() + 1);
    let opt_str = |s: &Option<String>| s.as_ref().map_or(0, String::capacity);
    for (id, items) in map.iter() {
        total = total
            .saturating_add(id.capacity())
            .saturating_add(items.len().saturating_mul(size_of::<PromptComment>()));
        for item in items.iter() {
            let extra = match item {
                PromptComment::Quote(q) => q.text.capacity().saturating_add(opt_str(&q.comment))
                    .saturating_add(q.source.as_ref().map_or(0, crate::json::value_heap_bytes)),
                PromptComment::File(f) => f.path.capacity().saturating_add(f.comment.capacity())
                    .saturating_add(opt_str(&f.preview)).saturating_add(opt_str(&f.id)),
                PromptComment::Note(n) => n.origin.capacity().saturating_add(n.label.capacity())
                    .saturating_add(opt_str(&n.title)).saturating_add(opt_str(&n.subtitle))
                    .saturating_add(opt_str(&n.icon)).saturating_add(n.subject.capacity())
                    .saturating_add(n.comment.capacity()).saturating_add(opt_str(&n.href))
                    .saturating_add(opt_str(&n.live_subject)).saturating_add(opt_str(&n.live_href)),
            };
            total = total.saturating_add(extra);
        }
    }
    total
}

/// Keeps only the user messages `keep` says are still held (`model::retain_user_messages`).
pub(crate) fn retain_user_comments(keep: &dyn Fn(&str) -> bool) {
    if QUOTE_COUNT.load(Ordering::Acquire) == 0 { return; }
    let mut store = store().write().unwrap_or_else(PoisonError::into_inner);
    store.retain(|id, _| keep(id));
    QUOTE_COUNT.store(store.len(), Ordering::Release);
}

/// The comments on user message `id` (empty when it has none).
pub fn user_comments(id: &str) -> Arc<[PromptComment]> {
    let empty = || Arc::clone(EMPTY_COMMENTS.get_or_init(|| Arc::from([])));
    if QUOTE_COUNT.load(Ordering::Acquire) == 0 { return empty(); }
    store().read().unwrap_or_else(PoisonError::into_inner).get(id).cloned().unwrap_or_else(empty)
}

/// Records the comments on user message `id`, as a local echo of a sent prompt has them.
pub fn set_user_comments(id: &str, comments: Vec<PromptComment>) {
    if comments.is_empty() && QUOTE_COUNT.load(Ordering::Acquire) == 0 { return; }
    let mut store = store().write().unwrap_or_else(PoisonError::into_inner);
    if store.get(id).map_or(comments.is_empty(), |old| old.as_ref() == comments.as_slice()) { return; }
    if comments.is_empty() { store.remove(id); } else { store.insert(id.to_owned(), comments.into()); }
    QUOTE_COUNT.store(store.len(), Ordering::Release);
    drop(store);
    crate::model::extras_changed();
}

/// Seeds comments for `id` from a preview without overwriting an existing entry.
pub(crate) fn restore_user_comments(id: &str, comments: Vec<PromptComment>) {
    if comments.is_empty() { return; }
    let mut store = store().write().unwrap_or_else(PoisonError::into_inner);
    if store.get(id).is_some_and(|old| !old.is_empty()) { return; }
    store.insert(id.to_owned(), comments.into());
    QUOTE_COUNT.store(store.len(), Ordering::Release);
    drop(store);
    crate::model::extras_changed();
}

/// Raw fields streamed from one `metadata.comments[]` JSON object without building a `Value` DOM.
#[derive(Default)]
pub(crate) struct WireCommentFields {
    pub(crate) ty: Option<String>,
    pub(crate) ty_non_null: bool,
    pub(crate) origin: Option<String>,
    pub(crate) label: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) subtitle: Option<String>,
    pub(crate) icon: Option<String>,
    pub(crate) subject: Option<String>,
    pub(crate) href: Option<String>,
    pub(crate) text: Option<String>,
    pub(crate) comment: Option<String>,
    pub(crate) source: Option<Value>,
    pub(crate) path: Option<String>,
    pub(crate) preview: Option<String>,
    pub(crate) lines: Option<(u32, u32)>,
    pub(crate) side: Option<DiffSide>,
    pub(crate) end_side: Option<DiffSide>,
}

impl PromptComment {
    /// Zero-DOM counterpart to [`PromptComment::parse`] over streamed [`WireCommentFields`].
    pub(crate) fn from_wire_fields(f: WireCommentFields) -> Option<PromptComment> {
        match f.ty.as_deref() {
            Some("note") => Some(PromptComment::Note(NoteComment {
                origin: f.origin?,
                label: f.label?,
                title: f.title,
                subtitle: f.subtitle,
                icon: f.icon,
                subject: f.subject?,
                comment: f.comment.unwrap_or_default(),
                href: f.href,
                live_subject: None,
                live_href: None,
            })),
            Some("quote") => Some(PromptComment::Quote(Quote {
                text: f.text?,
                comment: f.comment,
                source: f.source,
            })),
            _ if !f.ty_non_null || f.ty.as_deref() == Some("file") => {
                let origin = match f.origin.as_deref() {
                    Some("review") => Some(CommentOrigin::Review),
                    Some("file") => Some(CommentOrigin::File),
                    _ => None,
                };
                Some(PromptComment::File(FileComment {
                    path: f.path?,
                    lines: f.lines,
                    side: f.lines.and(f.side),
                    end_side: f.lines.and(f.end_side),
                    comment: f.comment?,
                    preview: f.preview,
                    origin,
                    id: None,
                }))
            }
            _ => None,
        }
    }
}
