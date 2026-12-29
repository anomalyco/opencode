//! Cached incremental memo-key hashing for assistant turn groups (`c-*`) and detailed turn rows.
//!
//! A single long turn can span ~100 assistant steps and hundreds of `execute` tool calls.
//! Re-hashing every message's `serde_json::Value` metadata on every `RowSpec::build` costs
//! several milliseconds per rebuild even when `rune::memo` hits. Keeping both summary (`of`) and
//! content-complete (`detail_of`) per-message hashes keyed on the host's transcript version (and
//! narrowing invalidation via `TimelineHost::transcript_changed_from`) makes unchanged rows O(1).

mod inner;
pub(crate) mod plan;

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;
use std::ops::Range;

use opencode_kit::model::{Message, Part, ToolStatus, Transcript};

use super::lru::{OwnedSessionKey, SessionLru};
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

fn shift_opt_vec(v: &mut Vec<Option<u64>>, by: usize, keep: usize, n: usize) {
    v.truncate(keep.min(v.len()));
    let kept = v.len().min(n.saturating_sub(by));
    v.resize(n, None);
    if kept > 0 {
        v.copy_within(0..kept, by);
    }
    v[..by.min(n)].fill(None);
}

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

    fn prepend_and_invalidate(&mut self, by: usize, dirty: usize, version: u64, t: &Transcript) {
        let n = t.messages.len();
        let keep = dirty.saturating_sub(by).min(self.len);
        let limit = dirty.min(n);
        self.plans.shift_and_invalidate(by, limit);
        shift_opt_vec(&mut self.per_msg, by, keep, n);
        shift_opt_vec(&mut self.per_msg_detail, by, keep, n);
        if !self.ranges.is_empty() {
            self.ranges = self.ranges.drain()
                .filter_map(|((s, e, g), v)| e.checked_add(by).filter(|&ne| ne <= limit).map(|ne| ((s + by, ne, g), v)))
                .collect();
        }
        if !self.detail_ranges.is_empty() {
            self.detail_ranges = self.detail_ranges.drain()
                .filter_map(|((s, e), v)| e.checked_add(by).filter(|&ne| ne <= limit).map(|ne| ((s + by, ne), v)))
                .collect();
        }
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
#[inline]
pub(super) fn of<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    range: Range<usize>,
    group: bool,
    detail: &crate::detail::Detail,
    script_diffs: bool,
    flatten_cm: bool,
) -> u64 {
    inner::of(s, t, range, group, detail, script_diffs, flatten_cm)
}

/// Content-complete hash of `range` for detailed rows (`Question`, `Subagent`, `Calls`, and open
/// `Group` rows), covering all tool inputs, metadata, patches, line counts, Q&A answers, subagent
/// descriptions, and preceding `execute` script outputs while staying O(1) when unchanged.
#[inline]
pub(super) fn detail_of<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    range: Range<usize>,
    detail: &crate::detail::Detail,
    script_diffs: bool,
    flatten_cm: bool,
) -> u64 {
    inner::detail_of(s, t, range, detail, script_diffs, flatten_cm)
}

pub(crate) fn detail_part_hash(p: &Part) -> u64 {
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

pub(crate) fn hash_notice_kind(kind: &opencode_kit::model::NoticeKind, h: &mut impl Hasher) {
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
        NoticeKind::Finished(Finished { agent, subagent, outcome, data, required, shell, child, shell_result }) => {
            (agent, subagent, std::mem::discriminant(outcome), data, required, shell, child, shell_result).hash(h);
        }
        NoticeKind::Job { id, description, script, required, body } => {
            (id, description, script.map(|o| std::mem::discriminant(&o)), required, body).hash(h);
        }
        NoticeKind::Text(text) => text.hash(h),
        NoticeKind::External(input) => input.description.hash(h),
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

fn is_table_delimiter_line(line: &str) -> bool {
    let rest = line.trim_start_matches([' ', '\t', '>']);
    let (mut pipe, mut dash) = (false, false);
    for &b in rest.as_bytes() {
        match b {
            b'|' => pipe = true,
            b'-' => dash = true,
            b':' | b' ' | b'\t' => {}
            _ => return false,
        }
    }
    pipe && dash
}

/// Conservative check for GFM Markdown tables: requires a line after the first containing only
/// optional leading ` `, `\t`, or `>` container prefixes followed by `|`, `-`, `:`, ` `, or `\t`,
/// with at least one `|` and one `-` (matching `rune-markdown`'s `parse_delimiter_row` and
/// CommonMark §2.1 `\n` / `\r\n` / `\r` line splitting).
pub(crate) fn may_have_table(body: &str) -> bool {
    body.contains('|') && body.split(['\n', '\r']).skip(1).any(is_table_delimiter_line)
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
#[inline]
pub(crate) fn markdown_width_for<S: TimelineHost>(s: &S, session: Option<&str>, body: &str) -> (f32, bool) {
    inner::markdown_width_for(s, session, body)
}

#[inline]
pub(crate) fn markdown_width<S: TimelineHost>(s: &S, body: &str) -> (f32, bool) {
    inner::markdown_width_for(s, None, body)
}

#[inline]
pub(super) fn calls_aux_stamp<S: TimelineHost>(s: &S, session: &str, steps: &[Step<'_>]) -> u64 {
    inner::calls_aux_stamp(s, session, steps)
}

pub(super) type LookStamp = (usize, u64, bool, bool, bool, u16, &'static str, [bool; 5], u64, [u64; 2]);
pub(super) type BaseStamp<'a> = (&'a str, LookStamp, u64, [u32; 2], [bool; 2]);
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
    #[inline]
    pub(super) fn tools_aux<'s, S: TimelineHost>(
        self,
        s: &'s S,
        steps: &[Step<'_>],
    ) -> ToolsAuxStamp<'s> {
        (
            s.session_directory(self.base.0),
            steps_disclosure_stamp(s.expanded(), self.base.0, steps),
            crate::copied::stamp(s),
            calls_aux_stamp(s, self.base.0, steps),
        )
    }
}

/// Whether any step in `locs` is a `Verb::Started` shell event (or fails to resolve).
pub(super) fn has_started_shell(messages: &[Message], locs: &[turns::Loc], script_diffs: bool) -> bool {
    locs.iter().any(|loc| {
        let hi = (loc.entry as usize + 1).min(messages.len());
        let Some(step) = messages.get(..hi).and_then(|slice| loc.step(slice, script_diffs)) else {
            return true;
        };
        crate::activity::label::step_event(&step).is_some_and(|e| {
            e.kind == crate::activity::events::Kind::Shell && e.verb == crate::activity::events::Verb::Started
        })
    })
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn events_tile_stamp<S: TimelineHost>(
    s: &S,
    session: &str,
    row_key: &str,
    open: bool,
    locs: &[turns::Loc],
    messages: &[Message],
    script_diffs: bool,
) -> Option<u64> {
    inner::events_tile_stamp(s, session, row_key, open, locs, messages, script_diffs)
}

#[inline]
pub(super) fn subagent_row_stamp<S: TimelineHost>(s: &S, session: &str, step: &Step<'_>) -> SubagentRowStamp {
    inner::subagent_row_stamp(s, session, step)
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
