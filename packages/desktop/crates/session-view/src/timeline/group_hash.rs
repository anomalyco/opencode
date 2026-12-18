//! Cached incremental memo-key hashing for assistant turn groups (`c-*`) and detailed turn rows.
//!
//! A single long turn can span ~100 assistant steps and hundreds of `execute` tool calls.
//! Re-hashing every message's `serde_json::Value` metadata on every `RowSpec::build` costs
//! several milliseconds per rebuild even when `rune::memo` hits. Keeping both summary (`of`) and
//! content-complete (`detail_of`) per-message hashes keyed on the host's transcript version (and
//! narrowing invalidation via `TimelineHost::transcript_changed_from`) makes unchanged rows O(1).

pub(crate) mod plan;

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;
use std::ops::Range;

use opencode_kit::model::{Message, ModelRef, Part, TextPhase, ToolStatus, Transcript};

use super::lru::{OwnedSessionKey, SessionKey, SessionLru};
use crate::TimelineHost;
use crate::turns::{self, Step};

/// Sessions kept hot in the thread-local cache (matches `projection::KEPT`).
#[cfg(not(target_arch = "wasm32"))]
const KEPT: usize = 32;
#[cfg(target_arch = "wasm32")]
const KEPT: usize = 8;
/// Settled tool-part detail hashes kept per session, keyed by authoritative `Assistant::part_gen`.
const PART_KEPT: usize = 256;
const PART_REST_KEPT: usize = 64;

pub(super) struct SessionCache {
    pub(super) plans: plan::Plans,
    version: u64,
    edits: bool,
    script_diffs: bool,
    flatten_cm: bool,
    len: usize,
    pub(super) first_id: Option<String>,
    pub(super) last_id: Option<String>,
    pub(super) per_msg: Vec<Option<u64>>,
    pub(super) per_msg_detail: Vec<Option<u64>>,
    pub(super) part_detail: SessionLru<NonZeroU64, u64, PART_KEPT>,
    /// Cached summary range hash keyed by `(range.start, range.end, group) -> hash`.
    pub(super) ranges: HashMap<(usize, usize, bool), u64>,
    /// Cached content-complete range hash keyed by `(range.start, range.end) -> hash`.
    pub(super) detail_ranges: HashMap<(usize, usize), u64>,
}

impl SessionCache {
    fn new(version: u64, edits: bool, script_diffs: bool, flatten_cm: bool, t: &Transcript) -> Self {
        let n = t.messages.len();
        Self {
            plans: plan::Plans::default(),
            version,
            edits,
            script_diffs,
            flatten_cm,
            len: n,
            first_id: t.messages.first().map(|m| m.id().to_owned()),
            last_id: t.messages.last().map(|m| m.id().to_owned()),
            per_msg: vec![None; n],
            per_msg_detail: vec![None; n],
            part_detail: SessionLru::new(),
            ranges: HashMap::new(),
            detail_ranges: HashMap::new(),
        }
    }

    fn reset(&mut self, version: u64, edits: bool, script_diffs: bool, flatten_cm: bool, t: &Transcript) {
        let n = t.messages.len();
        self.version = version;
        self.edits = edits;
        self.script_diffs = script_diffs;
        self.flatten_cm = flatten_cm;
        self.len = n;
        self.first_id = t.messages.first().map(|m| m.id().to_owned());
        self.last_id = t.messages.last().map(|m| m.id().to_owned());
        self.per_msg.clear();
        self.per_msg.resize(n, None);
        self.per_msg_detail.clear();
        self.per_msg_detail.resize(n, None);
        self.plans = plan::Plans::default();
        self.part_detail.clear();
        self.ranges.clear();
        self.detail_ranges.clear();
    }

    fn invalidate_from(&mut self, at: usize, version: u64, t: &Transcript) {
        let n = t.messages.len();
        self.plans.invalidate_from(at);
        self.per_msg.truncate(at.min(self.per_msg.len()));
        self.per_msg.resize(n, None);
        self.per_msg_detail.truncate(at.min(self.per_msg_detail.len()));
        self.per_msg_detail.resize(n, None);
        self.ranges.retain(|&(_, end, _), _| end <= at);
        self.detail_ranges.retain(|&(_, end), _| end <= at);
        self.version = version;
        self.len = n;
        super::lru::sync_opt_str(&mut self.first_id, t.messages.first().map(Message::id));
        super::lru::sync_opt_str(&mut self.last_id, t.messages.last().map(Message::id));
    }

    fn same_shape(&self, t: &Transcript) -> bool {
        self.len == t.messages.len()
            && self.first_id.as_deref() == t.messages.first().map(Message::id)
            && self.last_id.as_deref() == t.messages.last().map(Message::id)
    }

    fn get_range(&self, range: &Range<usize>, group: bool) -> Option<u64> {
        self.ranges.get(&(range.start, range.end, group)).copied()
    }
}

/// Deterministic 64-bit hash for one `(key, wrapped)` code-wrap override (identical on `wasm32`).
#[inline]
pub fn code_wrap_entry_hash(key: &str, wrapped: bool) -> u64 {
    let mut h = DefaultHasher::new(); (key, wrapped).hash(&mut h); h.finish()
}
/// Visits every `row_key` prefix matched by code-wrap override `key` (before `:`, `-md-`, or `-v-`).
pub fn for_each_code_wrap_row(key: &str, mut f: impl FnMut(&str)) {
    let b = key.as_bytes();
    for (i, &c) in b.iter().enumerate() { if c == b':' || b[i..].starts_with(b"-md-") || b[i..].starts_with(b"-v-") { f(&key[..i]); } }
}
/// Default order-independent stamp across all overrides for hosts without per-session tracking.
pub(crate) fn code_wrap_session_stamp(overrides: Option<&HashMap<String, bool>>) -> u64 {
    let Some(map) = overrides.filter(|m| !m.is_empty()) else { return 0 };
    map.iter().fold(map.len() as u64, |sum, (k, &w)| sum.wrapping_add(code_wrap_entry_hash(k, w)))
}
/// Default `(stamp, has_unwrap)` for overrides scoped to `row_key` (`:`, `-md-`, `-v-`).
pub(crate) fn code_wrap_row_info(overrides: Option<&HashMap<String, bool>>, row_key: &str) -> (u64, bool) {
    let Some(map) = overrides.filter(|m| !m.is_empty()) else { return (0, false) };
    map.iter().fold((0u64, false), |(sum, u), (k, &w)| {
        if k.strip_prefix(row_key).is_some_and(|r| r.starts_with(':') || r.starts_with("-md-") || r.starts_with("-v-")) { (sum.wrapping_add(code_wrap_entry_hash(k, w)), u || !w) } else { (sum, u) }
    })
}

thread_local! {
    static CACHE: RefCell<SessionLru<OwnedSessionKey, SessionCache, KEPT>> = RefCell::new(SessionLru::new());
}

#[allow(clippy::too_many_arguments)]
fn with_entry<S: TimelineHost, R>(
    cache: &mut SessionLru<OwnedSessionKey, SessionCache, KEPT>,
    s: &S,
    t: &Transcript,
    version: u64,
    edits: bool,
    script_diffs: bool,
    flatten_cm: bool,
    f: impl FnOnce(&mut SessionCache) -> R,
) -> R {
    let source_id = s.transcript_source_id();
    let lookup = (source_id, t.session.as_str());
    if let Some(entry) = cache.get_mut(&lookup as &dyn SessionKey) {
        let same_flags = entry.edits == edits && entry.script_diffs == script_diffs && entry.flatten_cm == flatten_cm;
        if !(same_flags && entry.version == version && entry.same_shape(t)) {
            if same_flags {
                match s.transcript_changed_from(&t.session, entry.version) {
                    Some(usize::MAX) if entry.same_shape(t) => entry.version = version,
                    Some(usize::MAX) => entry.reset(version, edits, script_diffs, flatten_cm, t),
                    Some(at) if at == 0 || entry.first_id.as_deref() == t.messages.first().map(Message::id) => {
                        entry.invalidate_from(at, version, t);
                    }
                    _ => entry.reset(version, edits, script_diffs, flatten_cm, t),
                }
            } else {
                entry.reset(version, edits, script_diffs, flatten_cm, t);
            }
        }
        return f(entry);
    }
    super::lru::ensure_rest_hook();
    let entry = cache.insert_or_evict(
        OwnedSessionKey(source_id, t.session.clone()),
        SessionCache::new(version, edits, script_diffs, flatten_cm, t),
    );
    f(entry)
}

pub(super) fn rest_trim(kept: &[(u64, String)], full_rest: bool) {
    CACHE.with(|cell| {
        super::lru::trim_kept_sessions(cell, kept, |sc| {
            if full_rest {
                sc.plans.trim();
                sc.part_detail.trim_to(PART_REST_KEPT);
                if sc.ranges.capacity() > sc.ranges.len().max(8).saturating_mul(2) {
                    sc.ranges.shrink_to(sc.ranges.len());
                }
                if sc.detail_ranges.capacity() > sc.detail_ranges.len().max(8).saturating_mul(2) {
                    sc.detail_ranges.shrink_to(sc.detail_ranges.len());
                }
            }
        });
    });
}

pub(super) fn forget_sessions(ids: &[String]) {
    CACHE.with(|cell| {
        if let Ok(mut m) = cell.try_borrow_mut() {
            m.retain_and_shrink(|k, _| !ids.iter().any(|id| id == &k.1));
        }
    });
}

pub(super) fn cache_bytes() -> usize {
    CACHE.with(|cell| {
        cell.try_borrow().map_or(0, |m| {
            m.table_bytes().saturating_add(m.iter().fold(0usize, |acc, (k, sc)| {
                acc.saturating_add(k.1.capacity()).saturating_add(super::tls::group_hash_entry_bytes(sc))
            }))
        })
    })
}

/// Summary hash of the turn slice `range` of `t` for collapsed `c-*` groups, `Events`, and closed
/// `Thought` rows, cached per session and incrementally updated when only the tail of `t` changed.
pub(super) fn of<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    range: Range<usize>,
    group: bool,
    detail: &crate::detail::Detail,
    script_diffs: bool,
    flatten_cm: bool,
) -> u64 {
    let edits = script_diffs && detail.placement(crate::detail::Category::Edit) != crate::detail::Placement::Hidden;
    // Stop changes foreground ownership before any part changes. Keep this bit
    // outside the transcript cache; a closed step already hashes its completion.
    let executing = group && s.timeline_tiles()
        && matches!(t.messages[range.clone()].last(), Some(Message::Assistant(a)) if a.completed.is_none())
        && s.is_session_executing(&t.session);
    let Some(version) = s.transcript_version(&t.session) else {
        return hash_uncached(&t.messages[range], group) ^ u64::from(executing);
    };
    CACHE.with_borrow_mut(|cache| {
        with_entry(cache, s, t, version, edits, script_diffs, flatten_cm, |entry| {
            if let Some(v) = entry.get_range(&range, group) {
                s.record_cache_lookup(true);
                return v;
            }
            s.record_cache_lookup(false);
            let last_tool = (!group).then(|| last_tool_in(&t.messages[range.clone()])).flatten();
            let mut h = DefaultHasher::new();
            (range.end - range.start).hash(&mut h);
            for (rel, (slot, m)) in entry.per_msg[range.clone()].iter_mut().zip(&t.messages[range.clone()]).enumerate() {
                let trailing_from = (!group).then(|| trailing_text_from(rel, last_tool)).flatten();
                let mh = if has_trailing_text(m, trailing_from) {
                    message_hash(m, trailing_from)
                } else {
                    *slot.get_or_insert_with(|| message_hash(m, None))
                };
                mh.hash(&mut h);
            }
            let combined = h.finish();
            entry.ranges.insert((range.start, range.end, group), combined);
            combined
        })
    }) ^ u64::from(executing)
}

/// Content-complete hash of `range` for detailed rows (`Question`, `Subagent`, `Calls`, and open
/// `Group` rows), covering all tool inputs, metadata, patches, line counts, Q&A answers, subagent
/// descriptions, and preceding `execute` script outputs while staying O(1) when unchanged.
pub(super) fn detail_of<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    range: Range<usize>,
    detail: &crate::detail::Detail,
    script_diffs: bool,
    flatten_cm: bool,
) -> u64 {
    let edits = script_diffs && detail.placement(crate::detail::Category::Edit) != crate::detail::Placement::Hidden;
    let Some(version) = s.transcript_version(&t.session) else {
        let mut h = DefaultHasher::new();
        range.len().hash(&mut h);
        for m in &t.messages[range] {
            detail_message_hash(m, None).hash(&mut h);
        }
        return h.finish();
    };
    CACHE.with_borrow_mut(|cache| {
        with_entry(cache, s, t, version, edits, script_diffs, flatten_cm, |entry| {
            if let Some(&v) = entry.detail_ranges.get(&(range.start, range.end)) {
                s.record_cache_lookup(true);
                return v;
            }
            s.record_cache_lookup(false);
            let SessionCache { per_msg_detail, part_detail, detail_ranges, .. } = entry;
            let mut h = DefaultHasher::new();
            (range.end - range.start).hash(&mut h);
            for (slot, m) in per_msg_detail[range.clone()].iter_mut().zip(&t.messages[range.clone()]) {
                let mh = *slot.get_or_insert_with(|| detail_message_hash(m, Some(part_detail)));
                mh.hash(&mut h);
            }
            let combined = h.finish();
            detail_ranges.insert((range.start, range.end), combined);
            combined
        })
    })
}

fn detail_part_hash(p: &Part) -> u64 {
    let mut h = DefaultHasher::new();
    match p {
        Part::Tool(t) => {
            let files = t.files();
            (0u8, &*t.id, &t.name, std::mem::discriminant(&t.status), files.len()).hash(&mut h);
            for f in files {
                let inline = f.media.is_none().then(|| f.bytes.as_ptr() as usize);
                (&f.mime, &f.name, &f.media, f.bytes.len(), inline).hash(&mut h);
            }
            (t.payload.summary().input.input_hash, t.payload.summary().metadata_hash).hash(&mut h);
        }
        Part::Reasoning { text, started, completed } => (1u8, text, started, completed).hash(&mut h),
        Part::Text { text } => (2u8, text).hash(&mut h),
    }
    h.finish()
}

pub(super) fn hash_notice_kind(kind: &opencode_kit::model::NoticeKind, h: &mut impl Hasher) {
    use opencode_kit::model::{Finished, ModelRef, NoticeKind};
    let hash_model = |m: &ModelRef, h: &mut _| {
        let ModelRef { id, provider, variant } = m;
        (id, provider, variant).hash(h);
    };
    std::mem::discriminant(kind).hash(h);
    match kind {
        NoticeKind::Agent { agent, previous } => (agent, previous).hash(h),
        NoticeKind::Model { model, previous } => {
            hash_model(model, h);
            previous.is_some().hash(h);
            if let Some(prev) = previous {
                hash_model(prev, h);
            }
        }
        NoticeKind::Moved { directory, previous } => (directory, previous).hash(h),
        NoticeKind::Instructions { sources } => sources.hash(h),
        NoticeKind::Restart | NoticeKind::Idle(_) => {}
        NoticeKind::Finished(Finished { agent, subagent, outcome, data, required, shell, child }) => {
            (agent, subagent, std::mem::discriminant(outcome), data, required, shell, child).hash(h);
        }
        NoticeKind::Job { id, description, script, required, body } => {
            (id, description, script.map(|o| std::mem::discriminant(&o)), required, body).hash(h);
        }
        NoticeKind::Text(text) => text.hash(h),
    }
}

fn detail_message_hash(m: &Message, part_detail: Option<&mut SessionLru<NonZeroU64, u64, PART_KEPT>>) -> u64 {
    let mut h = DefaultHasher::new();
    match m {
        Message::User { id, text } => (0u8, id, text).hash(&mut h),
        Message::Notice(n) => {
            (1u8, &n.id).hash(&mut h);
            hash_notice_kind(&n.kind, &mut h);
        }
        Message::Compaction(c) => (2u8, &c.id, std::mem::discriminant(&c.status), c.manual, &c.summary, c.native, &c.error, c.created).hash(&mut h),
        Message::Note { id, text, failed, step } => {
            (3u8, id, text, *failed).hash(&mut h);
            detail_assistant_hash(step, part_detail, &mut h);
        }
        Message::Assistant(a) => {
            4u8.hash(&mut h);
            detail_assistant_hash(a, part_detail, &mut h);
        }
    }
    h.finish()
}

fn detail_assistant_hash(
    a: &opencode_kit::model::Assistant,
    mut part_detail: Option<&mut SessionLru<NonZeroU64, u64, PART_KEPT>>,
    h: &mut impl Hasher,
) {
    (&a.id, a.completed, a.error(), a.text_phases(), a.parts.len()).hash(h);
    if let Some(f) = a.failure() {
        (true, &f.kind, &f.message, f.status, f.retry_after_ms, &f.body).hash(h);
    } else {
        false.hash(h);
    }
    for (pi, p) in a.parts.iter().enumerate() {
        // A long assistant would evict its own prefix on every scan. Cache the
        // first window; still hash every remaining part into the range digest.
        if pi == PART_KEPT { part_detail = None; }
        let settled_tool = matches!(p, Part::Tool(t) if matches!(t.status, ToolStatus::Completed | ToolStatus::Error));
        let ph = match (part_detail.as_deref_mut(), settled_tool.then(|| a.part_gen(pi)).flatten()) {
            (Some(pd), Some(stamp)) => *pd.get_or_insert_with(stamp, || detail_part_hash(p)).0,
            _ => detail_part_hash(p),
        };
        ph.hash(h);
    }
}

fn hash_uncached(messages: &[Message], group: bool) -> u64 {
    let last_tool = (!group).then(|| last_tool_in(messages)).flatten();
    let mut h = DefaultHasher::new();
    messages.len().hash(&mut h);
    for (rel, m) in messages.iter().enumerate() {
        message_hash(m, (!group).then(|| trailing_text_from(rel, last_tool)).flatten()).hash(&mut h);
    }
    h.finish()
}

fn last_tool_in(messages: &[Message]) -> Option<(usize, usize)> {
    for (mi, m) in messages.iter().enumerate().rev() {
        let step = match m {
            Message::Assistant(a) => Some(a),
            Message::Note { step, .. } => Some(&**step),
            _ => None,
        };
        if let Some(a) = step
            && let Some(pi) = a.parts.iter().rposition(|p| matches!(p, Part::Tool(_)))
        {
            return Some((mi, pi));
        }
    }
    None
}

fn trailing_text_from(rel: usize, last_tool: Option<(usize, usize)>) -> Option<usize> {
    match last_tool {
        None => Some(0),
        Some((tm, tp)) if rel == tm => Some(tp + 1),
        Some((tm, _)) if rel > tm => Some(0),
        Some(_) => None,
    }
}

fn has_trailing_text(m: &Message, trailing_from: Option<usize>) -> bool {
    let Some(from) = trailing_from else { return false };
    let step = match m {
        Message::Assistant(a) => Some(a),
        Message::Note { step, .. } => Some(&**step),
        _ => None,
    };
    step.is_some_and(|a| {
        a.parts.iter().enumerate().skip(from).any(|(pi, p)| {
            matches!(p, Part::Text { .. }) && a.text_phase(pi) != Some(TextPhase::Commentary)
        })
    })
}

fn message_hash(m: &Message, trailing_from: Option<usize>) -> u64 {
    let mut h = DefaultHasher::new();
    if let Message::Notice(n) = m {
        (3u8, &n.id).hash(&mut h);
        hash_notice_kind(&n.kind, &mut h);
    }
    let step = match m {
        Message::Assistant(a) => Some(a),
        Message::Note { step, .. } => Some(&**step),
        _ => None,
    };
    if let Some(a) = step {
        (&a.id, a.completed, a.parts.len(), a.text_phases()).hash(&mut h);
        for (pi, p) in a.parts.iter().enumerate() {
            match p {
                Part::Tool(t) => {
                    let sum = t.payload.summary();
                    (
                        0u8,
                        &*t.id,
                        &t.name,
                        std::mem::discriminant(&t.status),
                        t.files().len(),
                        sum.input.input_hash,
                        sum.metadata_hash,
                    )
                        .hash(&mut h);
                }
                Part::Reasoning { text, started, completed } => (1u8, text, started, completed).hash(&mut h),
                Part::Text { text } => {
                    let trailing = trailing_from.is_some_and(|from| pi >= from)
                        && a.text_phase(pi) != Some(TextPhase::Commentary);
                    if trailing {
                        (2u8, !text.is_blank()).hash(&mut h);
                    } else {
                        (2u8, text).hash(&mut h);
                    }
                }
            }
        }
    }
    h.finish()
}

pub(crate) fn steps_from_locs<'a>(
    locs: &[turns::Loc],
    messages: &'a [Message],
    script_diffs: bool,
) -> Option<Vec<Step<'a>>> {
    locs.iter().map(|loc| loc.step(messages, script_diffs)).collect()
}

fn strip_container_prefix(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if let Some(rest) = trimmed.strip_prefix('>') {
            line = rest;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(['-', '*', '+']).and_then(|r| r.strip_prefix([' ', '\t'])) {
            line = rest;
            continue;
        }
        let digits = trimmed.trim_start_matches(|c: char| c.is_ascii_digit());
        if digits.len() < trimmed.len()
            && let Some(rest) = digits.strip_prefix(['.', ')']).and_then(|r| r.strip_prefix([' ', '\t']))
        {
            line = rest;
            continue;
        }
        return trimmed;
    }
}

fn strip_fence_open(rest: &str) -> Option<&str> {
    let mark = *rest.as_bytes().first()?;
    if mark != b'`' && mark != b'~' {
        return None;
    }
    let run = rest.bytes().take_while(|&b| b == mark).count();
    if run < 3 {
        return None;
    }
    let info = &rest[run..];
    if mark == b'`' && info.as_bytes().contains(&b'`') {
        return None;
    }
    Some(info)
}

/// Whether `body` contains a fenced `mermaid` block (ignoring plain prose mentioning "mermaid").
pub(crate) fn has_mermaid_fence(body: &str) -> bool {
    if !(body.contains("```") || body.contains("~~~"))
        || !body.as_bytes().windows(7).any(|w| w.eq_ignore_ascii_case(b"mermaid"))
    {
        return false;
    }
    body.lines().any(|line| {
        let Some(info) = strip_fence_open(strip_container_prefix(line)) else { return false };
        let lang = info
            .trim_start_matches([' ', '\t'])
            .split(|c: char| c.is_whitespace() || c == ',')
            .next()
            .unwrap_or("");
        lang.eq_ignore_ascii_case("mermaid")
    })
}

/// Conservative check for GFM Markdown tables (every GFM delimiter line contains both `|` and `-`).
pub(crate) fn may_have_table(body: &str) -> bool {
    body.contains('|') && body.contains('\n') && body.lines().any(|l| l.contains('|') && l.contains('-'))
}

/// Whether `body` contains any fenced code block not starting at column 0 (indented inside a list
/// or blockquote, where `CodeFrame::inset` may be non-zero).
fn has_indented_fence(body: &str) -> bool {
    body.lines().any(|line| {
        !(line.starts_with("```") || line.starts_with("~~~"))
            && {
                let rest = strip_container_prefix(line);
                rest.starts_with("```") || rest.starts_with("~~~")
            }
    })
}

fn has_math_fence(body: &str) -> bool {
    body.lines().any(|line| {
        let Some(info) = strip_fence_open(strip_container_prefix(line)) else { return false };
        let lang = info.trim_start_matches([' ', '\t']).split(|c: char| c.is_whitespace() || matches!(c, ',' | '{')).next().unwrap_or("");
        lang.eq_ignore_ascii_case("math") || lang.eq_ignore_ascii_case("latex") || lang.contains(['&', '\\'])
    })
}

/// Conservative check for display math (`$$`, `\[`, standalone `$` line, or math/latex fence).
pub(crate) fn may_display_math(body: &str, has_fence: bool) -> bool {
    body.contains("$$") || body.contains("\\[") || (has_fence && has_math_fence(body))
        || (body.contains('\n') && body.lines().any(|l| strip_container_prefix(l).trim_end() == "$"))
}

/// Resolves the `MarkdownStyle` width for `body` without subscribing plain prose or top-level
/// code/diff replies to 1 px `layout_with` drag updates. Returns `(style_width, bool_code_overflow)`:
/// when the second flag is `true`, `code_card` evaluates narrow-pane Wrap button visibility via a
/// per-block boolean `layout_with` predicate so `MarkdownStyle`'s hash and `rune-kit` block memos
/// (including syntax highlighting) stay hot across pane resize drags.
pub(crate) fn markdown_width_for<S: TimelineHost>(s: &S, session: Option<&str>, body: &str) -> (f32, bool) {
    let has_fence = body.contains("```") || body.contains("~~~");
    if may_display_math(body, has_fence) || (has_fence && has_indented_fence(body)) {
        (crate::genui::width_for(s, session), false)
    } else if may_have_table(body) {
        (crate::genui::block_width_for(s, session), false)
    } else if has_fence && has_mermaid_fence(body) {
        (crate::genui::diagram_width_for(s, session), false)
    } else {
        (crate::style::content_w(), has_fence)
    }
}

pub(crate) fn markdown_width<S: TimelineHost>(s: &S, body: &str) -> (f32, bool) { markdown_width_for(s, None, body) }

pub(super) fn calls_aux_stamp<S: TimelineHost>(s: &S, steps: &[Step<'_>]) -> u64 {
    let mut h = DefaultHasher::new();
    let mut has_images = false;
    for st in steps {
        if let Some(t) = st.tool_ref() {
            s.tool_row_action_version(t.id).hash(&mut h);
            crate::tools::media::job_stamp(s, t.name, t.payload).hash(&mut h);
            has_images |= !t.files.is_empty();
            if t.name == "shell" || t.name == "bash" {
                let call = crate::tools::Call::from_payload(t.id, t.name, t.status, t.payload);
                if let Some((id, _)) = crate::tools::shell_follow(&call, |_| false) {
                    (true, s.shell_output_version(), s.shell_output(id).map(str::len)).hash(&mut h);
                } else {
                    false.hash(&mut h);
                }
            }
        } else if let Step::Change { msg, script, index, .. } = st {
            s.tool_row_action_version(&crate::tools::script::change_id(msg, script, *index)).hash(&mut h);
        } else if let Step::Text { body } = st {
            has_images |= body.may_have_image();
        }
    }
    if has_images {
        let m = s.media_store();
        (m.markdown.version(), m.media.version(), m.viewing.as_ref().map(|v| v.id.as_str())).hash(&mut h);
    }
    h.finish()
}

pub(super) type LookStamp = (usize, u64, bool, bool, bool, u16, &'static str, [bool; 5], u64, [u64; 2]);
pub(super) type BaseStamp<'a> = (&'a str, LookStamp, u64, [u32; 2], bool);
pub(super) type TurnStamp<'a> = (BaseStamp<'a>, [u32; 4], crate::detail::Detail, [bool; 7], u16, u64);
pub(super) type SubagentRowStamp = (Option<String>, bool, u64, Option<(u8, Option<i64>, bool)>);
pub(super) type ToolsAuxStamp<'a> = (Option<&'a str>, u64, u64, u64);

#[inline]
fn tool_key_rest<'a>(k: &'a str, session: &str) -> Option<&'a str> {
    k.strip_prefix("tool:").or_else(|| {
        k.strip_prefix(crate::disclosure::DIFF_GAP_PREFIX)
            .and_then(|r| r.strip_prefix(session))
            .and_then(|r| r.strip_prefix(":tool:"))
    })
}

#[inline]
fn id_prefix_match(rest: &str, id: &str) -> bool {
    rest.strip_prefix(id)
        .is_some_and(|tail| tail.is_empty() || tail.starts_with('/') || tail.starts_with('-'))
}

fn change_id_prefix_match(rest: &str, msg: &str, script: &str, index: usize) -> bool {
    rest.strip_prefix(msg)
        .and_then(|r| r.strip_prefix('-'))
        .and_then(|r| r.strip_prefix(script))
        .and_then(|r| r.strip_prefix("-file-"))
        .and_then(|r| {
            let digits = r.bytes().take_while(u8::is_ascii_digit).count();
            (digits > 0 && r[..digits].parse::<usize>().ok() == Some(index)).then_some(&r[digits..])
        })
        .is_some_and(|tail| tail.is_empty() || tail.starts_with('/') || tail.starts_with('-'))
}

/// Disclosure stamp for a standalone Calls row. Groups share their pre-collected IDs.
pub(super) fn steps_disclosure_stamp(
    expanded: &crate::disclosure::Disclosures, session: &str, steps: &[Step<'_>],
) -> u64 {
    expanded.stamp_matching(|k| key_matches_step(k, session, steps))
}

fn key_matches_step(k: &str, session: &str, steps: &[Step<'_>]) -> bool {
    let Some(rest) = tool_key_rest(k, session) else { return false };
    steps.iter().any(|st| match st {
        Step::Change { msg, script, index, .. } => id_prefix_match(rest, script) || change_id_prefix_match(rest, msg, script, *index),
        _ => st.tool_ref().is_some_and(|t| id_prefix_match(rest, t.id)),
    })
}

/// True when any disclosure belonging to `steps` is mid-close (`Disclosure::Shutting`).
pub(super) fn steps_has_shutting_disclosure(expanded: &crate::disclosure::Disclosures, session: &str, steps: &[Step<'_>]) -> bool {
    expanded.any_shutting_matching(|k| key_matches_step(k, session, steps))
}

/// Row-scoped disclosure stamp for cached `Calls` / open `Group` rows from pre-collected IDs.
pub(super) fn ids_disclosure_stamp(
    expanded: &crate::disclosure::Disclosures, session: &str, group_key: Option<&str>, ids: &[Box<str>], exact: &[Box<str>],
) -> u64 {
    if expanded.none_touched() || (group_key.is_none() && ids.is_empty() && exact.is_empty()) { return 0; }
    expanded.stamp_matching(|k| {
        if group_key.is_some_and(|gk| k.strip_prefix(gk).is_some_and(|r| r.starts_with(":events:"))) { return true; }
        if !exact.is_empty() && exact.iter().any(|e| &**e == k) { return true; }
        !ids.is_empty() && tool_key_rest(k, session).is_some_and(|rest| ids.iter().any(|id| id_prefix_match(rest, id)))
    })
}

/// Shared memo-key context computed once per [`super::RowSpec::build`] so `TurnText`, `Group`,
/// `Events`, `Subagent`, `Question`, `Thought`, `Calls`, `User`, `TurnFooter`, and `TurnTail`
/// never drift on common host dependencies (`find_ver`, palette/locale, geometry, disclosures,
/// copied ticks, or tool auxiliary stamps).
#[derive(Clone, Copy)]
pub(super) struct RowMemoContext<'a> {
    pub(super) base: BaseStamp<'a>,
}

impl<'a> RowMemoContext<'a> {
    pub(super) fn tools_aux<'s, S: TimelineHost>(
        self,
        s: &'s S,
        steps: &[Step<'_>],
    ) -> ToolsAuxStamp<'s> {
        (
            s.session_directory(self.base.0),
            steps_disclosure_stamp(s.expanded(), self.base.0, steps),
            crate::copied::stamp(s),
            calls_aux_stamp(s, steps),
        )
    }
}

pub(super) fn events_tile_stamp<S: TimelineHost>(
    s: &S,
    locs: &[turns::Loc],
    messages: &[Message],
    script_diffs: bool,
) -> Option<u64> {
    if !s.timeline_tiles() {
        return None;
    }
    let mut h = DefaultHasher::new();
    if let Some(steps) = steps_from_locs(locs, messages, script_diffs) {
        for st in &steps {
            if let Some(e) = crate::activity::label::step_event(st)
                && e.verb == crate::activity::events::Verb::Started
            {
                if let Some(id) = e.shell.as_deref() {
                    (s.shell_running(id), s.shell_job_running(id)).hash(&mut h);
                }
            }
        }
    }
    Some(h.finish())
}

fn subagent_detail(error: Option<&str>, model: Option<&ModelRef>) -> u64 {
    if error.is_none() && model.is_none() { return 0; }
    let mut h = DefaultHasher::new();
    (error, model.map(|m| (&m.provider, &m.id))).hash(&mut h);
    h.finish()
}

pub(super) fn subagent_row_stamp<S: TimelineHost>(s: &S, session: &str, step: &Step<'_>) -> SubagentRowStamp {
    let can_open = s.can_open_subagent();
    let event = crate::activity::label::step_event(step);
    let resolved = event.as_ref().and_then(|e| s.resolve_subagent(session, e.subagent_target()).map(str::to_owned));
    if !s.timeline_tiles() {
        let err = step.tool_ref().and_then(|t| {
            let e = event.as_ref().filter(|e| e.error.is_none() && e.verb != crate::activity::events::Verb::Stopped)?;
            let run = s.subagent_run(session, t.id, resolved.as_deref(), t.status);
            (e.failed || run.state == crate::subagent_card::State::Failed).then_some(run.error).flatten()
        });
        return (can_open.then_some(resolved).flatten(), can_open, subagent_detail(err.as_deref(), None), None);
    }
    let model = resolved.as_deref().and_then(|child| s.subagent_model_ref(child));
    if let Some(t) = step.tool_ref() {
        let run = s.subagent_run(session, t.id, resolved.as_deref(), t.status);
        let waiting = resolved.as_deref().is_some_and(|c| s.subagent_waiting(c));
        let tag = match run.state {
            crate::subagent_card::State::Running => 1,
            crate::subagent_card::State::Done => 2,
            crate::subagent_card::State::Failed => 3,
            crate::subagent_card::State::Steered => 4,
            crate::subagent_card::State::Stopped => 5,
        } | (u8::from(run.result.is_some() || !run.steps.is_empty()) << 4);
        let live = event
            .as_ref()
            .is_some_and(|e| crate::activity::event_row::subagent_timer_live(e, run.state, waiting));
        let ms = crate::activity::tiles::stamp_ms(s.knobs(), run.ms, live);
        (resolved, can_open, subagent_detail(run.error.as_deref(), model), Some((tag, ms, waiting)))
    } else {
        let ms = resolved
            .as_deref()
            .map(|c| s.subagent_run(session, "", Some(c), &ToolStatus::Completed))
            .filter(|run| run.state != crate::subagent_card::State::Running)
            .and_then(|run| run.ms);
        (resolved, can_open, subagent_detail(None, model), Some((0, ms, false)))
    }
}

pub(crate) fn extra_after_for<'a>(steps: &'a [Step<'a>], after: bool) -> std::collections::HashSet<&'a str> {
    steps
        .last()
        .and_then(Step::tool_ref)
        .filter(|_| after)
        .map(|t| t.id)
        .into_iter()
        .collect()
}
