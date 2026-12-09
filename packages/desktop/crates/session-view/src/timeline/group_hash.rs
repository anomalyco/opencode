//! Cached incremental memo-key hashing for assistant turn groups (`c-*`) and detailed turn rows.
//!
//! A single long turn can span ~100 assistant steps and hundreds of `execute` tool calls.
//! Re-hashing every message's `serde_json::Value` metadata on every `RowSpec::build` costs
//! several milliseconds per rebuild even when `rune::memo` hits. Keeping both summary (`of`) and
//! content-complete (`detail_of`) per-message hashes keyed on the host's transcript version (and
//! narrowing invalidation via `TimelineHost::transcript_changed_from`) makes unchanged rows O(1).

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;
use std::ops::Range;

use opencode_kit::model::{Message, Part, TextPhase, ToolStatus, Transcript};

use super::lru::SessionLru;
use crate::TimelineHost;
use crate::turns::{self, Step};

/// Sessions kept hot in the thread-local cache (matches `projection::KEPT`) and kept across rest.
const KEPT: usize = 12;
const REST_KEPT: usize = 4;
/// Settled tool-part detail hashes kept per session, keyed by authoritative `Assistant::part_gen`.
const PART_KEPT: usize = 256;

struct SessionCache {
    version: u64,
    edits: bool,
    script_diffs: bool,
    flatten_cm: bool,
    len: usize,
    first_id: Option<String>,
    last_id: Option<String>,
    per_msg: Vec<Option<u64>>,
    per_msg_detail: Vec<Option<u64>>,
    part_detail: SessionLru<NonZeroU64, u64, PART_KEPT>,
    /// Cached summary range hash keyed by `(range.start, range.end, group) -> hash`.
    ranges: HashMap<(usize, usize, bool), u64>,
    /// Cached content-complete range hash keyed by `(range.start, range.end) -> hash`.
    detail_ranges: HashMap<(usize, usize), u64>,
}

impl SessionCache {
    fn new(version: u64, edits: bool, script_diffs: bool, flatten_cm: bool, t: &Transcript) -> Self {
        let n = t.messages.len();
        Self {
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
        self.part_detail.clear();
        self.ranges.clear();
        self.detail_ranges.clear();
    }

    fn invalidate_from(&mut self, at: usize, version: u64, t: &Transcript) {
        let n = t.messages.len();
        self.per_msg.truncate(at.min(self.per_msg.len()));
        self.per_msg.resize(n, None);
        self.per_msg_detail.truncate(at.min(self.per_msg_detail.len()));
        self.per_msg_detail.resize(n, None);
        self.ranges.retain(|&(_, end, _), _| end <= at);
        self.detail_ranges.retain(|&(_, end), _| end <= at);
        self.version = version;
        self.len = n;
        sync_opt_str(&mut self.first_id, t.messages.first().map(Message::id));
        sync_opt_str(&mut self.last_id, t.messages.last().map(Message::id));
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

#[derive(Clone)]
struct OwnedSessionKey(u64, String);

trait SessionKey {
    fn parts(&self) -> (u64, &str);
}

impl SessionKey for OwnedSessionKey {
    fn parts(&self) -> (u64, &str) { (self.0, &self.1) }
}

impl SessionKey for (u64, &str) {
    fn parts(&self) -> (u64, &str) { *self }
}

impl PartialEq for OwnedSessionKey {
    fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
}

impl Eq for OwnedSessionKey {}

impl Hash for OwnedSessionKey {
    fn hash<H: Hasher>(&self, state: &mut H) { self.parts().hash(state); }
}

impl<'a> std::borrow::Borrow<dyn SessionKey + 'a> for OwnedSessionKey {
    fn borrow(&self) -> &(dyn SessionKey + 'a) { self }
}

impl PartialEq for dyn SessionKey + '_ {
    fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
}

impl Eq for dyn SessionKey + '_ {}

impl Hash for dyn SessionKey + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) { self.parts().hash(state); }
}

fn sync_opt_str(slot: &mut Option<String>, next: Option<&str>) {
    match (slot, next) {
        (Some(cur), Some(val)) if cur == val => {}
        (Some(cur), Some(val)) => {
            cur.clear();
            cur.push_str(val);
        }
        (slot, Some(val)) => *slot = Some(val.to_owned()),
        (slot, None) => *slot = None,
    }
}

/// Order-independent, allocation-free stamp of per-block code-wrap overrides scoped to `row_key`.
pub(super) fn code_wrap_stamp(overrides: Option<&HashMap<String, bool>>, row_key: &str) -> u64 {
    let Some(overrides) = overrides.filter(|m| !m.is_empty()) else {
        return 0;
    };
    overrides
        .iter()
        .filter(|(key, _)| {
            key.strip_prefix(row_key).is_some_and(|rest| {
                rest.starts_with(':') || rest.starts_with("-md-") || rest.starts_with("-v-")
            })
        })
        .fold(0u64, |sum, pair| {
            let mut one = DefaultHasher::new();
            pair.hash(&mut one);
            sum.wrapping_add(one.finish())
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

pub(super) fn rest_trim(kept: &[(u64, String)]) {
    CACHE.with(|cell| {
        let Ok(mut m) = cell.try_borrow_mut() else { return };
        if !kept.is_empty() {
            m.retain(|k, _| kept.iter().any(|(src, id)| *src == k.0 && id == &k.1));
        }
        m.trim_to(REST_KEPT);
    });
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
    let Some(version) = s.transcript_version(&t.session) else {
        return hash_uncached(&t.messages[range], group);
    };
    CACHE.with_borrow_mut(|cache| {
        with_entry(cache, s, t, version, edits, script_diffs, flatten_cm, |entry| {
            if let Some(v) = entry.get_range(&range, group) {
                return v;
            }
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
    })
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
                return v;
            }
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
        Part::Tool { id, name, title, status, files, payload } => {
            (0u8, id, name, title, std::mem::discriminant(status), files.len()).hash(&mut h);
            for f in files {
                let inline = f.media.is_none().then(|| f.bytes.as_ptr() as usize);
                (&f.mime, &f.name, &f.media, f.bytes.len(), inline).hash(&mut h);
            }
            (payload.summary().input.input_hash, payload.summary().metadata_hash).hash(&mut h);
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
        NoticeKind::Restart | NoticeKind::Idle => {}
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
        (true, &f.kind, &f.message, f.retry_after_ms, &f.body).hash(h);
    } else {
        false.hash(h);
    }
    for (pi, p) in a.parts.iter().enumerate() {
        let settled_tool = matches!(p, Part::Tool { status: ToolStatus::Completed | ToolStatus::Error, .. });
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
            && let Some(pi) = a.parts.iter().rposition(|p| matches!(p, Part::Tool { .. }))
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
                Part::Tool { id, name, title, status, files, payload } => {
                    let sum = payload.summary();
                    (
                        0u8,
                        id,
                        name,
                        title,
                        std::mem::discriminant(status),
                        files.len(),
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
                        (2u8, !text.trim().is_empty()).hash(&mut h);
                    } else {
                        (2u8, text).hash(&mut h);
                    }
                }
            }
        }
    }
    h.finish()
}

pub(super) fn steps_from_locs<'a>(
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

/// Resolves the `MarkdownStyle` width for `body` without subscribing plain prose or top-level
/// code/diff replies to 1 px `layout_with` drag updates. Returns `(style_width, bool_code_overflow)`:
/// when the second flag is `true`, `code_card` evaluates narrow-pane Wrap button visibility via a
/// per-block boolean `layout_with` predicate so `MarkdownStyle`'s hash and `rune-kit` block memos
/// (including syntax highlighting) stay hot across pane resize drags.
pub(crate) fn markdown_width<S: TimelineHost>(s: &S, body: &str) -> (f32, bool) {
    let has_fence = body.contains("```") || body.contains("~~~");
    let may_display_math = body.contains("$$")
        || body.contains("\\[")
        || (has_fence && rune_kit::math::may_have_math_fence(body))
        || (body.contains('\n') && body.lines().any(|l| strip_container_prefix(l).trim_end() == "$"));
    if may_have_table(body) || may_display_math || (has_fence && has_indented_fence(body)) {
        (crate::genui::width(s), false)
    } else if has_fence && has_mermaid_fence(body) {
        (crate::genui::diagram_width(s), false)
    } else {
        (crate::style::content_w(), has_fence)
    }
}

pub(super) fn steps_have_mermaid_fence(steps: &[Step<'_>]) -> bool {
    steps.iter().any(|st| match st {
        Step::Thought { body, .. } | Step::Text { body } => has_mermaid_fence(body),
        _ => false,
    })
}

pub(super) fn steps_may_have_math(steps: &[Step<'_>]) -> bool {
    steps.iter().any(|st| match st {
        Step::Thought { body, .. } | Step::Text { body } => rune_kit::math::may_have_math(body),
        _ => false,
    })
}

pub(super) fn calls_busy(steps: &[Step<'_>], live: bool) -> bool {
    live && steps.iter().any(|st| {
        st.tool_ref()
            .is_some_and(|t| matches!(t.status, ToolStatus::Pending | ToolStatus::Running))
    })
}

pub(super) fn calls_aux_stamp<S: TimelineHost>(s: &S, steps: &[Step<'_>]) -> u64 {
    let mut h = DefaultHasher::new();
    let mut has_images = false;
    for st in steps {
        if let Some(t) = st.tool_ref() {
            s.tool_row_action_version(t.id).hash(&mut h);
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
            has_images |= body.contains("![");
        }
    }
    if has_images {
        let m = s.media_store();
        (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str())).hash(&mut h);
    }
    h.finish()
}

pub(super) type LookStamp = (usize, u64, bool, bool, bool, u16, &'static str, bool, u64);
pub(super) type BaseStamp<'a> = (&'a str, LookStamp, u64, [u32; 3], bool);
pub(super) type TurnStamp<'a> = (BaseStamp<'a>, [u32; 3], crate::detail::Detail, [bool; 6], u16);
pub(super) type SubagentRowStamp = (Option<String>, bool, Option<(u8, Option<i64>, bool)>);
pub(super) type GroupInnerStamp = (u64, u64, u64, u64);
pub(super) type ToolsAuxStamp<'a> = (Option<&'a str>, u64, u64, Option<GroupInnerStamp>, u64, u64);

/// Shared memo-key context computed once per [`super::RowSpec::build`] so `TurnText`, `Group`,
/// `Events`, `Subagent`, `Question`, `Thought`, `Calls`, `User`, `TurnFooter`, and `TurnTail`
/// never drift on common host dependencies (`find_ver`, palette/locale, geometry, disclosures,
/// copied ticks, or tool auxiliary stamps).
#[derive(Clone, Copy)]
pub(super) struct RowMemoContext<'a> {
    pub(super) base: BaseStamp<'a>,
}

impl<'a> RowMemoContext<'a> {
    pub(super) fn new<S: TimelineHost>(
        row: &super::RowSpec,
        s: &S,
        p: &crate::palette::Pal,
        t: &'a Transcript,
    ) -> Self {
        let look: LookStamp = (
            p.theme,
            p.generation,
            p.dark,
            p.forced,
            p.readable,
            opencode_ui::readability::stamp(),
            opencode_i18n::locale().id(),
            crate::style::hover_none(),
            s.transcript_source_id(),
        );
        let geom = [
            row.room_under(s).to_bits(),
            crate::style::content_w().to_bits(),
            crate::scroller::device_scale().to_bits(),
        ];
        Self { base: (&t.session, look, s.find_row_version(&row.key), geom, row.streaming) }
    }

    pub(super) fn turn<S: TimelineHost>(
        self,
        s: &S,
        detail: crate::detail::Detail,
        script_diffs: bool,
        flatten_cm: bool,
    ) -> TurnStamp<'a> {
        let k = s.knobs();
        let fold = [
            crate::style::sticky_top().to_bits(),
            crate::disclosure::fold(k).duration.to_bits(),
            k.get(&crate::disclosure::FOLD_FEATHER).to_bits(),
        ];
        let tiles = s.timeline_tiles();
        let tile_knobs = if tiles { crate::activity::tiles::knobs_stamp(k) } else { 0 };
        let flags = [script_diffs, flatten_cm, s.wrap_code_blocks(), s.reduced_motion(), s.smooth_timeline(), tiles];
        (self.base, fold, detail, flags, tile_knobs)
    }

    pub(super) fn tools_aux<'s, S: TimelineHost>(
        self,
        s: &'s S,
        group_key: Option<&str>,
        steps: &[Step<'_>],
    ) -> ToolsAuxStamp<'s> {
        let expanded = s.expanded();
        let group_inner = group_key.map(|gk| {
            (
                expanded.stamp("r-"),
                expanded.stamp_parts(gk, ":events:", ""),
                expanded.stamp("ev-"),
                s.shell_output_version(),
            )
        });
        (
            s.session_directory(self.base.0),
            expanded.stamp("tool:"),
            expanded.stamp("execute-details:"),
            group_inner,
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
                && let Some(sh) = e.shell.as_deref()
            {
                s.shell_running(sh).hash(&mut h);
            }
        }
    }
    Some(h.finish())
}

pub(super) fn subagent_row_stamp<S: TimelineHost>(s: &S, session: &str, step: &Step<'_>) -> SubagentRowStamp {
    let can_open = s.can_open_subagent();
    if !s.timeline_tiles() {
        let resolved = can_open
            .then(|| crate::activity::label::step_event(step))
            .flatten()
            .and_then(|e| s.resolve_subagent(session, e.session.as_deref(), e.title.as_deref().unwrap_or("")).map(str::to_owned));
        return (resolved, can_open, None);
    }
    let event = crate::activity::label::step_event(step);
    let resolved = event
        .as_ref()
        .and_then(|e| s.resolve_subagent(session, e.session.as_deref(), e.title.as_deref().unwrap_or("")).map(str::to_owned));
    if let Some(t) = step.tool_ref() {
        let run = s.subagent_run(session, t.id, resolved.as_deref(), t.status);
        let waiting = resolved.as_deref().is_some_and(|c| s.subagent_waiting(c));
        let tag = match run.state {
            crate::subagent_card::State::Running => 1,
            crate::subagent_card::State::Done => 2,
            crate::subagent_card::State::Failed => 3,
            crate::subagent_card::State::Steered => 4,
        } | (u8::from(run.result.is_some() || !run.steps.is_empty()) << 4);
        let live = event
            .as_ref()
            .is_some_and(|e| crate::activity::event_row::subagent_timer_live(e, run.state, waiting));
        let ms = crate::activity::tiles::stamp_ms(s.knobs(), run.ms, live);
        (resolved, can_open, Some((tag, ms, waiting)))
    } else {
        let ms = resolved
            .as_deref()
            .map(|c| s.subagent_run(session, "", Some(c), &ToolStatus::Completed))
            .filter(|run| run.state != crate::subagent_card::State::Running)
            .and_then(|run| run.ms);
        (resolved, can_open, Some((0, ms, false)))
    }
}

pub(super) fn extra_after_for<'a>(steps: &'a [Step<'a>], after: bool) -> std::collections::HashSet<&'a str> {
    steps
        .last()
        .and_then(Step::tool_ref)
        .filter(|_| after)
        .map(|t| t.id)
        .into_iter()
        .collect()
}
