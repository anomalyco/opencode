//! Where a user message's `@` mentions sit in its text: the `agents`, `skills` and `files`
//! the server keeps with each a `mention {start, end, text}` in UTF-16 units, as byte ranges.
//! Session mentions are `@session:<id>` in the text itself ([`session_tokens`]).

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use serde_json::Value;

use crate::prompt::PathAttachment;

mod catalog;
pub use catalog::{CatalogMention, CatalogRef, MentionKind};

/// Whether `s` ends in a known image file extension (ignoring any `?query` or `#fragment`).
pub fn has_image_ext(s: &str) -> bool {
    let path = s.split(['?', '#']).next().unwrap_or(s);
    let Some((_, ext)) = path.rsplit_once('.') else { return false };
    ["png", "jpg", "jpeg", "gif", "webp", "heic", "avif", "bmp", "svg"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
}

fn file_mention_kind(mime: Option<&str>, uri: Option<&str>, names: &[Option<&str>]) -> MentionKind {
    if mime == Some("application/x-directory")
        || names.iter().flatten().any(|n| n.ends_with('/') || n.ends_with('\\'))
    {
        return MentionKind::Directory;
    }
    let uri_name = uri.filter(|u| !u.starts_with("data:") && !u.starts_with("media:"));
    if mime.is_some_and(|m| m.starts_with("image/"))
        || uri.is_some_and(|u| u.starts_with("data:image/"))
        || uri_name.is_some_and(has_image_ext)
        || names.iter().flatten().copied().any(has_image_ext)
    {
        return MentionKind::Image;
    }
    MentionKind::File
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserMention {
    /// Bytes of the message's text.
    pub range: Range<usize>,
    pub kind: MentionKind,
}

static MENTION_STORE: OnceLock<RwLock<HashMap<String, Arc<[UserMention]>>>> = OnceLock::new();
static MENTION_COUNT: AtomicUsize = AtomicUsize::new(0);
static EMPTY_MENTIONS: OnceLock<Arc<[UserMention]>> = OnceLock::new();
static PATH_STORE: OnceLock<RwLock<HashMap<String, Arc<[PathAttachment]>>>> = OnceLock::new();
static PATH_COUNT: AtomicUsize = AtomicUsize::new(0);
static EMPTY_PATHS: OnceLock<Arc<[PathAttachment]>> = OnceLock::new();

fn store() -> &'static RwLock<HashMap<String, Arc<[UserMention]>>> {
    MENTION_STORE.get_or_init(Default::default)
}

fn empty_mentions() -> Arc<[UserMention]> {
    Arc::clone(EMPTY_MENTIONS.get_or_init(|| Arc::from([])))
}

fn empty_paths() -> Arc<[PathAttachment]> {
    Arc::clone(EMPTY_PATHS.get_or_init(|| Arc::from([])))
}

pub(crate) fn has_entries() -> bool {
    MENTION_COUNT.load(Ordering::Acquire) > 0 || PATH_COUNT.load(Ordering::Acquire) > 0
}

pub(crate) fn estimated_bytes() -> usize {
    let mut total = 0usize;
    if let Some(lock) = MENTION_STORE.get() {
        let map = lock.read().unwrap_or_else(PoisonError::into_inner);
        total = total.saturating_add(
            map.capacity()
                .saturating_mul(size_of::<String>() + size_of::<Arc<[UserMention]>>() + 1),
        );
        for (id, items) in map.iter() {
            total = total
                .saturating_add(id.capacity())
                .saturating_add(items.len().saturating_mul(size_of::<UserMention>()));
            for m in items.iter() {
                if let MentionKind::Catalog(target) = &m.kind { total = total.saturating_add(target.heap_bytes()); }
            }
        }
    }
    if let Some(lock) = PATH_STORE.get() {
        let map = lock.read().unwrap_or_else(PoisonError::into_inner);
        total = total.saturating_add(
            map.capacity()
                .saturating_mul(size_of::<String>() + size_of::<Arc<[PathAttachment]>>() + 1),
        );
        for (id, items) in map.iter() {
            total = total
                .saturating_add(id.capacity())
                .saturating_add(items.len().saturating_mul(size_of::<PathAttachment>()));
            for pa in items.iter() {
                total = total
                    .saturating_add(pa.name.capacity())
                    .saturating_add(pa.mime.capacity())
                    .saturating_add(pa.path.capacity())
                    .saturating_add(pa.mentions.capacity().saturating_mul(size_of::<crate::prompt::Mention>()));
                for m in &pa.mentions {
                    total = total.saturating_add(m.text.capacity());
                }
            }
        }
    }
    total
}

/// Keeps only the user messages `keep` says are still held (`model::retain_user_messages`).
pub(crate) fn retain_user_messages(keep: &dyn Fn(&str) -> bool) {
    if MENTION_COUNT.load(Ordering::Acquire) > 0 {
        let mut map = store().write().unwrap_or_else(PoisonError::into_inner);
        map.retain(|id, _| keep(id));
        MENTION_COUNT.store(map.len(), Ordering::Release);
    }
    if PATH_COUNT.load(Ordering::Acquire) > 0 {
        let mut map = path_store().write().unwrap_or_else(PoisonError::into_inner);
        map.retain(|id, _| keep(id));
        PATH_COUNT.store(map.len(), Ordering::Release);
    }
}

/// The mentions on user message `id`, sorted and apart (empty when it has none).
pub fn user_mentions(id: &str) -> Arc<[UserMention]> {
    if MENTION_COUNT.load(Ordering::Acquire) == 0 {
        return empty_mentions();
    }
    store().read().unwrap_or_else(PoisonError::into_inner).get(id).cloned().unwrap_or_else(empty_mentions)
}

fn normalize_user_mentions(mut mentions: Vec<UserMention>) -> Vec<UserMention> {
    if !mentions.is_sorted_by_key(|m| m.range.start) {
        let mut indexed: Vec<(usize, UserMention)> = mentions.into_iter().enumerate().collect();
        indexed.sort_unstable_by_key(|(seq, m)| (m.range.start, *seq));
        mentions = indexed.into_iter().map(|(_, m)| m).collect();
    }
    let mut last = 0;
    mentions.retain(|m| {
        let keep = m.range.start >= last && m.range.start < m.range.end;
        if keep {
            last = m.range.end;
        }
        keep
    });
    mentions
}

/// Records the mentions on user message `id`, as a local echo of a sent prompt has them.
pub fn set_user_mentions(id: &str, mentions: Vec<UserMention>) {
    let mentions = normalize_user_mentions(mentions);
    if mentions.is_empty() && MENTION_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut store = store().write().unwrap_or_else(PoisonError::into_inner);
    if mentions.is_empty() {
        store.remove(id);
    } else {
        store.insert(id.to_owned(), mentions.into());
    }
    MENTION_COUNT.store(store.len(), Ordering::Release);
}

/// Seeds mentions for `id` from a preview without overwriting an existing entry.
pub(crate) fn restore_user_mentions(id: &str, mentions: Vec<UserMention>) {
    let mentions = normalize_user_mentions(mentions);
    if mentions.is_empty() { return; }
    let mut store = store().write().unwrap_or_else(PoisonError::into_inner);
    if store.get(id).is_some_and(|old| !old.is_empty()) { return; }
    store.insert(id.to_owned(), mentions.into());
    MENTION_COUNT.store(store.len(), Ordering::Release);
}

/// A UTF-16 offset into `text` as a byte offset, if it falls on a char boundary.
fn byte_at(text: &str, utf16: usize) -> Option<usize> {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        if units == utf16 {
            return Some(i);
        }
        if units > utf16 {
            return None;
        }
        units += c.len_utf16();
    }
    (units == utf16).then_some(text.len())
}

/// The mentions in a user message's (or inbox payload's) `agents`, `skills` and `files`, over
/// `text`. A mention whose offsets don't land on its text is dropped.
pub fn parse(text: &str, m: &Value) -> Vec<UserMention> {
    let list = |k: &str| m[k].as_array().cloned().unwrap_or_default();
    let kinds = [("agents", MentionKind::Agent), ("skills", MentionKind::Skill), ("files", MentionKind::File)];
    let mut out = Vec::new();
    let mut push_mention = |at: &Value, kind: MentionKind| {
        let (Some(start), Some(end)) = (at["start"].as_u64(), at["end"].as_u64()) else { return };
        let (Some(a), Some(b)) = (byte_at(text, start as usize), byte_at(text, end as usize)) else { return };
        if a >= b {
            return;
        }
        let Some(slice) = text.get(a..b) else { return };
        if at["text"].as_str().is_some_and(|t| t != slice) {
            return;
        }
        let kind = match kind {
            MentionKind::File if slice.ends_with('/') || slice.ends_with('\\') => MentionKind::Directory,
            MentionKind::File if has_image_ext(slice) => MentionKind::Image,
            k => k,
        };
        out.push(UserMention { range: a..b, kind });
    };
    for (key, kind) in kinds {
        for item in list(key) {
            let kind = if kind == MentionKind::File {
                file_mention_kind(
                    item["mime"].as_str(),
                    item["uri"].as_str(),
                    &[item["name"].as_str(), item["mention"]["text"].as_str()],
                )
            } else {
                kind.clone()
            };
            push_mention(&item["mention"], kind);
        }
    }
    // Path-referenced attachments carry their inline `@` mentions in `metadata.attachments[*].mentions` (`opencode#68157`).
    if let Some(attachments) = m["metadata"]["attachments"].as_array() {
        for item in attachments {
            let mime = item["mime"].as_str();
            let name = item["name"].as_str();
            let path = item["path"].as_str();
            if let Some(mentions) = item["mentions"].as_array() {
                for at in mentions {
                    let kind = file_mention_kind(mime, None, &[name, path, at["text"].as_str()]);
                    push_mention(at, kind);
                }
            }
        }
    }
    out.extend(CatalogMention::read(&m["metadata"]["catalogMentions"]).into_iter().filter_map(|m| m.recorded(text)));
    out
}

/// When user message `id` was created (`time.created`, in Unix milliseconds), if known.
pub fn user_created(id: &str) -> Option<i64> {
    crate::model::mention_user_created(id)
}

/// Records when user message `id` was created (`time.created`, in Unix milliseconds).
pub fn set_user_created(id: &str, created: i64) {
    crate::model::set_user_created_pair(id, None, Some(created));
}

fn path_store() -> &'static RwLock<HashMap<String, Arc<[PathAttachment]>>> {
    PATH_STORE.get_or_init(Default::default)
}

/// Path-referenced attachments (`metadata.attachments`) on user message `id`.
pub fn user_path_attachments(id: &str) -> Arc<[PathAttachment]> {
    if PATH_COUNT.load(Ordering::Acquire) == 0 {
        return empty_paths();
    }
    path_store().read().unwrap_or_else(PoisonError::into_inner).get(id).cloned().unwrap_or_else(empty_paths)
}

/// Records path-referenced attachments (`metadata.attachments`) on user message `id`.
pub fn set_user_path_attachments(id: &str, items: Vec<PathAttachment>) {
    if items.is_empty() && PATH_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut store = path_store().write().unwrap_or_else(PoisonError::into_inner);
    if store.get(id).map_or(items.is_empty(), |old| old.as_ref() == items.as_slice()) { return; }
    if items.is_empty() {
        store.remove(id);
    } else {
        store.insert(id.to_owned(), items.into());
    }
    PATH_COUNT.store(store.len(), Ordering::Release);
    drop(store);
    crate::model::extras_changed();
}

/// Seeds path-referenced attachments for `id` from a preview without overwriting an existing entry.
pub(crate) fn restore_user_path_attachments(id: &str, items: Vec<PathAttachment>) {
    if items.is_empty() { return; }
    let mut store = path_store().write().unwrap_or_else(PoisonError::into_inner);
    if store.get(id).is_some_and(|old| !old.is_empty()) { return; }
    store.insert(id.to_owned(), items.into());
    PATH_COUNT.store(store.len(), Ordering::Release);
    drop(store);
    crate::model::extras_changed();
}

/// Records `m`'s mentions, creation time and path attachments for message `id` when present; a
/// payload without them leaves what's recorded alone.
pub fn record(id: &str, text: &str, m: &Value) {
    if ["agents", "skills", "files"].iter().any(|k| m[k].is_array())
        || m["metadata"]["attachments"].is_array()
        || m["metadata"]["catalogMentions"].is_array()
    {
        set_user_mentions(id, parse(text, m));
    }
    if let Some(created) = m["time"]["created"].as_i64().or_else(|| m["time"]["created"].as_f64().map(|f| f as i64)) {
        set_user_created(id, created);
    }
    if let Some(items) = path_attachments(&m["metadata"]) {
        set_user_path_attachments(id, items);
    }
}

/// The files a prompt's `metadata.attachments` names by path (`PromptAttachmentReference`),
/// skipping malformed ones; None without the list.
pub fn path_attachments(metadata: &Value) -> Option<Vec<PathAttachment>> {
    let list = metadata["attachments"].as_array()?;
    Some(
        list.iter()
            .filter_map(|a| {
                let path = a["path"].as_str()?.to_owned();
                if path.is_empty() {
                    return None;
                }
                let mentions = a["mentions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| {
                        Some(crate::prompt::Mention {
                            start: m["start"].as_u64()? as usize,
                            end: m["end"].as_u64()? as usize,
                            text: m["text"].as_str()?.to_owned(),
                        })
                    })
                    .collect();
                Some(PathAttachment {
                    name: a["name"].as_str().unwrap_or("").to_owned(),
                    mime: a["mime"].as_str().unwrap_or("text/plain").to_owned(),
                    path,
                    mentions,
                })
            })
            .collect(),
    )
}

/// `@session:<id>` tokens in `text`: each token's bytes and the session id.
pub fn session_tokens(text: &str) -> Vec<(Range<usize>, &str)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("@session:ses_") {
        let start = from + i;
        let id_start = start + "@session:".len();
        let len = text[id_start + 4..].find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(text.len() - id_start - 4);
        let end = id_start + 4 + len;
        let boundary = text[..start].chars().next_back().is_none_or(char::is_whitespace);
        if len > 0 && boundary {
            out.push((start..end, &text[id_start..end]));
        }
        from = end.max(start + 1);
    }
    out
}

/// The kind of a composer pill by its id (`agent:`, `skill:`, `file:`, `attachment:`,
/// `reference:`, `session:`).
pub fn mention_kind_of(id: &str) -> Option<MentionKind> {
    let (prefix, val) = id.split_once(':')?;
    Some(match prefix {
        "agent" => MentionKind::Agent,
        "skill" => MentionKind::Skill,
        "file" if val.ends_with('/') || val.ends_with('\\') => MentionKind::Directory,
        "file" | "attachment" if has_image_ext(val) => MentionKind::Image,
        "file" | "attachment" => MentionKind::File,
        "reference" => MentionKind::Directory,
        "session" => MentionKind::Session,
        "catalog" => MentionKind::Catalog(Arc::new(CatalogRef::from_key(id)?)),
        _ => return None,
    })
}

/// Refines [`mention_kind_of`] using the pill's displayed `text` (so `attachment:<key>` pills
/// naming an image extension or `file:` pills ending in `/` resolve to `Image` or `Directory`).
pub fn mention_kind_for(id: &str, text: &str) -> Option<MentionKind> {
    match mention_kind_of(id)? {
        MentionKind::File if text.ends_with('/') || text.ends_with('\\') => Some(MentionKind::Directory),
        MentionKind::File if has_image_ext(text) => Some(MentionKind::Image),
        k => Some(k),
    }
}

/// Converts a UTF-16 offset into `text` to a byte offset, if it lands on a char boundary.
pub fn utf16_to_byte(text: &str, utf16: usize) -> Option<usize> {
    byte_at(text, utf16)
}

/// A session id short enough for a chip: `ses_` and its first eight characters.
pub fn short_session_id(id: &str) -> &str {
    let end = id.char_indices().nth(12).map_or(id.len(), |(i, _)| i);
    &id[..end]
}

/// The `on_link` id a session badge reports, and back.
pub fn session_link(id: &str) -> String {
    format!("session:{id}")
}

pub fn session_of_link(link: &str) -> Option<&str> {
    link.strip_prefix("session:")
}

/// The `on_link` id a plain/unknown session ID reports for its right-click reference menu.
pub fn session_raw_link(id: &str) -> String {
    format!("session-raw:{id}")
}

pub fn session_of_raw_link(link: &str) -> Option<&str> {
    link.strip_prefix("session-raw:")
}

/// What a session id in a reply stands for, as the host knows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SessionRef {
    /// Its title; empty when the session has none yet.
    pub title: String,
    /// The title of the session that started it, for a subagent (`Some("")` when that one isn't loaded).
    pub parent: Option<String>,
    pub busy: bool,
    /// When it last changed, in milliseconds (0: unknown).
    pub updated: i64,
}

impl SessionRef {
    pub fn child(&self) -> bool {
        self.parent.is_some()
    }

    /// The chip's words: its title, or its short id while it has none.
    pub fn label<'a>(&'a self, id: &'a str) -> &'a str {
        if self.title.trim().is_empty() { short_session_id(id) } else { self.title.trim() }
    }

    /// Shortened inline display label capped at [`SESSION_CHIP_MAX_TITLE`] characters.
    pub fn short_label<'a>(&'a self, id: &'a str) -> Cow<'a, str> {
        short_session_label(self.label(id))
    }
}

/// Maximum Unicode scalar values shown inline for a session mention chip (matching mobile).
pub const SESSION_CHIP_MAX_TITLE: usize = 40;

/// Shortens a session title for inline chip display, returning a borrowed slice when it already fits.
pub fn short_session_label(title: &str) -> Cow<'_, str> {
    let trimmed = title.trim();
    if trimmed.contains('\n') {
        let flat: String = trimmed.chars().map(|c| if c == '\n' { ' ' } else { c }).collect();
        return Cow::Owned(short_session_label(&flat).into_owned());
    }
    let mut chars = trimmed.char_indices();
    let Some((cut, _)) = chars.nth(SESSION_CHIP_MAX_TITLE - 1) else {
        return Cow::Borrowed(trimmed);
    };
    if chars.next().is_none() {
        return Cow::Borrowed(trimmed);
    }
    let prefix = trimmed[..cut].trim_end();
    let mut out = String::with_capacity(prefix.len() + '…'.len_utf8());
    out.push_str(prefix);
    out.push('…');
    Cow::Owned(out)
}

/// How many letters follow `ses_` in a full session id: 26 from a server, fewer in fixtures.
const ID_BODY: std::ops::RangeInclusive<usize> = 20..=32;

/// Prefix of an explicit session mention token (`@session:ses_…`).
const SESSION_PREFIX: &str = "@session:";

/// Whether `c` may sit right before an id: anything but a word, a path, a URL or a mention.
fn opens_session_id(c: Option<char>) -> bool {
    c.is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '/' | ':' | '@' | '-' | '.' | '=' | '#' | '\\')))
}

/// End byte of a full `ses_…` id starting at `at` in `s`, without checking what precedes `at`.
fn session_id_end(s: &str, at: usize) -> Option<usize> {
    let rest = s.get(at..)?.strip_prefix("ses_")?;
    let body = rest.bytes().take_while(u8::is_ascii_alphanumeric).count();
    let after = rest[body..].chars().next();
    (ID_BODY.contains(&body) && after.is_none_or(|c| c != '_' && c != '-' && c != '/')).then_some(at + 4 + body)
}

/// `(full range, id range)` of a bare `ses_…` or `@session:ses_…` at byte `at` of `s`.
fn session_mention_at(s: &str, at: usize) -> Option<(Range<usize>, Range<usize>)> {
    let id_start = if s.get(at..)?.starts_with(SESSION_PREFIX) { at + SESSION_PREFIX.len() } else { at };
    let end = session_id_end(s, id_start)?;
    opens_session_id(s[..at].chars().next_back()).then_some((at..end, id_start..end))
}

/// Every session id in Markdown `src` that becomes a chip: `(bytes to replace, id)`. Bare `ses_…`
/// and `@session:ses_…` tokens replace themselves; an inline code span holding only one replaces
/// the span, backticks and all. Ids in fenced code, links, or joined to a path or a word stay.
pub fn find_session_ids(src: &str) -> Vec<(Range<usize>, &str)> {
    let mut out = Vec::new();
    if !src.contains("ses_") {
        return out;
    }
    let mut fence: Option<(char, usize)> = None;
    let mut line_start = 0;
    for line in src.split_inclusive('\n') {
        let at = line_start;
        line_start += line.len();
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        let run = |c: char| trimmed.chars().take_while(|&x| x == c).count();
        if let Some((c, n)) = fence {
            if indent < 4 && run(c) >= n && trimmed[run(c)..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if indent < 4 && (run('`') >= 3 || run('~') >= 3) {
            let c = if run('`') >= 3 { '`' } else { '~' };
            fence = Some((c, run(c)));
            continue;
        }
        inline_session_ids(src, at, at + line.len(), &mut out);
    }
    out
}

/// [`find_session_ids`] within one line, `src[from..to]`, skipping code spans other than lone ids and links.
fn inline_session_ids<'a>(src: &'a str, from: usize, to: usize, out: &mut Vec<(Range<usize>, &'a str)>) {
    let b = src.as_bytes();
    let (mut i, mut brackets) = (from, 0usize);
    while i < to {
        match b[i] {
            b'\\' => i += 2,
            b'`' => {
                let n = b[i..to].iter().take_while(|&&c| c == b'`').count();
                let ticks = &src[i..i + n];
                let Some(close) = src[i + n..to].find(ticks).map(|c| i + n + c) else {
                    i += n;
                    continue;
                };
                let inner = &src[i + n..close];
                let lone = inner.trim();
                if brackets == 0
                    && let Some((full, id)) = session_mention_at(lone, 0)
                    && full.end == lone.len()
                    && opens_session_id(src[..i].chars().next_back())
                {
                    let lead = i + n + inner.len() - inner.trim_start().len();
                    out.push((i..close + n, &src[lead + id.start..lead + id.end]));
                }
                i = close + n;
            }
            b'[' => {
                brackets += 1;
                i += 1;
            }
            b']' => {
                brackets = brackets.saturating_sub(1);
                i += 1;
                // A link's address: `](…)` up to its closing parenthesis.
                if b.get(i) == Some(&b'(') {
                    i = src[i..to].find(')').map_or(to, |c| i + c + 1);
                }
            }
            b'<' if src[i..to].starts_with("<http") => i = src[i..to].find('>').map_or(to, |c| i + c + 1),
            b's' | b'@' if brackets == 0 => match session_mention_at(src, i).filter(|(r, _)| r.end <= to) {
                Some((r, id)) => {
                    i = r.end;
                    out.push((r, &src[id]));
                }
                None => i += 1,
            },
            _ => i += 1,
        }
    }
}

fn scan_plain_sessions(src: &str, with_prefix: bool) -> Vec<(Range<usize>, &str)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = src[from..].find("ses_") {
        let at = from + i;
        let start = with_prefix
            .then(|| at.checked_sub(SESSION_PREFIX.len()).filter(|&s| src.get(s..at) == Some(SESSION_PREFIX)))
            .flatten()
            .unwrap_or(at);
        match session_id_end(src, at).filter(|_| opens_session_id(src[..start].chars().next_back())) {
            Some(end) => {
                from = end;
                out.push((start..end, &src[at..end]));
            }
            None => from = at + 4,
        }
    }
    out
}

/// Every full session id in plain text `src` (a prompt), by [`find_session_ids`]'s rules for a bare id.
pub fn plain_session_ids(src: &str) -> Vec<(Range<usize>, &str)> { scan_plain_sessions(src, false) }

/// Every bare `ses_…` or `@session:ses_…` id in plain text `src`, ignoring Markdown fences and spans.
pub fn plain_session_mentions(src: &str) -> Vec<(Range<usize>, &str)> { scan_plain_sessions(src, true) }

/// The recorded mentions still on an `@` in `body`, minus any over an `@session:` token, and
/// recorded session mentions once the text has tokens. Those come from a local echo of the
/// text as typed (a session pill reading `@WORK`), so on the server's copy their offsets can
/// land inside a token and cut it (p279); the token is the truth.
pub fn recorded_mentions<'a>(body: &'a str, mentions: &'a [UserMention]) -> impl Iterator<Item = &'a UserMention> + 'a {
    let tokens = session_tokens(body);
    mentions.iter().filter(move |m| {
        let stale = !tokens.is_empty() && m.kind == MentionKind::Session;
        let cuts = tokens.iter().any(|(r, _)| m.range.start < r.end && r.start < m.range.end);
        !stale && !cuts && body.get(m.range.clone()).is_some_and(|t| t.starts_with('@'))
    })
}

/// One badge in a bubble's shown text; `session` is the id a session mention opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BubbleMark {
    pub range: Range<usize>,
    pub kind: MentionKind,
    pub session: Option<String>,
    /// The session's title, when known.
    pub title: Option<String>,
}

type RawMark<'a> = (usize, Range<usize>, MentionKind, Option<(&'a str, Option<String>)>);

/// A bubble's text and badges: the message's [`recorded_mentions`], and each `@session:<id>`
/// token as one badge reading the session's title, or its short id when `title` (which names a
/// session by id) doesn't know it.
pub fn bubble_marks(body: &str, mentions: &[UserMention], title: impl Fn(&str) -> Option<String>) -> (String, Vec<BubbleMark>) {
    let mut marks: Vec<RawMark<'_>> = Vec::new();
    for m in recorded_mentions(body, mentions) {
        let seq = marks.len();
        marks.push((seq, m.range.clone(), m.kind.clone(), None));
    }
    for (r, id) in session_tokens(body) {
        let seq = marks.len();
        marks.push((seq, r, MentionKind::Session, Some((id, title(id).filter(|t| !t.trim().is_empty())))));
    }
    // A session id pasted as it is reads as its badge too, once its title is known.
    for (r, id) in plain_session_ids(body) {
        if let Some(t) = title(id).filter(|t| !t.trim().is_empty()) {
            let seq = marks.len();
            marks.push((seq, r, MentionKind::Session, Some((id, Some(t)))));
        }
    }
    marks.sort_unstable_by_key(|(seq, r, _, _)| (r.start, *seq));
    let (mut out, mut ranges, mut at) = (String::with_capacity(body.len()), Vec::new(), 0);
    for (_, r, kind, session) in marks {
        if r.start < at {
            continue;
        }
        out.push_str(&body[at..r.start]);
        let start = out.len();
        match &session {
            Some((id, t)) => match t.as_deref() {
                Some(title) => out.push_str(&short_session_label(title)),
                None => out.push_str(short_session_id(id)),
            },
            None if let MentionKind::Catalog(target) = &kind => out.push_str(target.name()),
            None => {
                let raw = &body[r.clone()];
                out.push_str(raw.strip_prefix('@').filter(|s| !s.is_empty()).unwrap_or(raw));
            }
        }
        let (session, title) = session.map_or((None, None), |(id, t)| (Some(id.to_owned()), t));
        ranges.push(BubbleMark { range: start..out.len(), kind, session, title });
        at = r.end;
    }
    out.push_str(&body[at..]);
    (out, ranges)
}

/// [`bubble_marks`] as the shown text and each badge's bytes and kind.
pub fn mention_bubble(body: &str, mentions: &[UserMention], title: impl Fn(&str) -> Option<String>) -> (String, Vec<(Range<usize>, MentionKind)>) {
    let (text, marks) = bubble_marks(body, mentions, title);
    (text, marks.into_iter().map(|m| (m.range, m.kind)).collect())
}

/// Borrowed UTF-16 mention span used by the zero-DOM wire message decoder.
#[derive(Clone, Copy, Default)]
pub(crate) struct WireSpanRef<'a> {
    pub(crate) start: Option<u64>,
    pub(crate) end: Option<u64>,
    pub(crate) text: Option<&'a str>,
}

/// Borrowed `files[]` mention view used by [`parse_from_wire`].
#[derive(Clone, Copy, Default)]
pub(crate) struct WireFileMentionRef<'a> {
    pub(crate) mime: Option<&'a str>,
    pub(crate) uri: Option<&'a str>,
    pub(crate) name: Option<&'a str>,
    pub(crate) span: WireSpanRef<'a>,
}

/// Borrowed `metadata.attachments[]` view used by [`parse_from_wire`] and
/// [`path_attachments_from_wire`].
#[derive(Clone, Copy)]
pub(crate) struct WireMetaAttachmentRef<'a> {
    pub(crate) name: Option<&'a str>,
    pub(crate) mime: Option<&'a str>,
    pub(crate) path: Option<&'a str>,
    pub(crate) mentions: &'a [WireSpanRef<'a>],
}

/// Zero-DOM counterpart to [`path_attachments`] over streamed `metadata.attachments[]` entries.
pub(crate) fn path_attachments_from_wire(items: &[WireMetaAttachmentRef<'_>]) -> Vec<PathAttachment> {
    items
        .iter()
        .filter_map(|a| {
            let path = a.path?.to_owned();
            if path.is_empty() {
                return None;
            }
            let mentions = a
                .mentions
                .iter()
                .filter_map(|m| {
                    Some(crate::prompt::Mention {
                        start: m.start? as usize,
                        end: m.end? as usize,
                        text: m.text?.to_owned(),
                    })
                })
                .collect();
            Some(PathAttachment {
                name: a.name.unwrap_or("").to_owned(),
                mime: a.mime.unwrap_or("text/plain").to_owned(),
                path,
                mentions,
            })
        })
        .collect()
}

/// Zero-DOM counterpart to [`parse`], resolving UTF-16 mention spans from streamed `agents`,
/// `skills`, `files`, and `metadata.attachments` in the exact same order.
pub(crate) fn parse_from_wire<'a>(
    text: &str,
    agents: impl IntoIterator<Item = WireSpanRef<'a>>,
    skills: impl IntoIterator<Item = WireSpanRef<'a>>,
    files: impl IntoIterator<Item = WireFileMentionRef<'a>>,
    meta_attachments: &[WireMetaAttachmentRef<'a>],
) -> Vec<UserMention> {
    let mut out = Vec::new();
    let mut push_span = |span: WireSpanRef<'_>, kind: MentionKind| {
        let (Some(start), Some(end)) = (span.start, span.end) else { return };
        let (Some(a), Some(b)) = (byte_at(text, start as usize), byte_at(text, end as usize)) else {
            return;
        };
        if a >= b {
            return;
        }
        let Some(slice) = text.get(a..b) else { return };
        if span.text.is_some_and(|t| t != slice) {
            return;
        }
        let kind = match kind {
            MentionKind::File if slice.ends_with('/') || slice.ends_with('\\') => MentionKind::Directory,
            MentionKind::File if has_image_ext(slice) => MentionKind::Image,
            k => k,
        };
        out.push(UserMention { range: a..b, kind });
    };
    for at in agents {
        push_span(at, MentionKind::Agent);
    }
    for at in skills {
        push_span(at, MentionKind::Skill);
    }
    for item in files {
        let kind = file_mention_kind(item.mime, item.uri, &[item.name, item.span.text]);
        push_span(item.span, kind);
    }
    for item in meta_attachments {
        for &at in item.mentions {
            let kind = file_mention_kind(item.mime, None, &[item.name, item.path, at.text]);
            push_span(at, kind);
        }
    }
    out
}
