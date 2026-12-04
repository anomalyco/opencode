//! Cached incremental memo-key hashing for assistant turn groups (`c-*`) and detailed turn rows.
//!
//! A single long turn can span ~100 assistant steps and hundreds of `execute` tool calls.
//! Re-hashing every message's `serde_json::Value` metadata on every `RowSpec::build` costs
//! several milliseconds per rebuild even when `rune::memo` hits. Keeping both summary (`of`) and
//! content-complete (`detail_of`) per-message hashes keyed on the host's transcript version (and
//! narrowing invalidation via `TimelineHost::transcript_changed_from`) makes unchanged rows O(1).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use opencode_kit::model::{Message, Part, TextPhase, ToolStatus, Transcript};
use serde_json::Value;

use crate::TimelineHost;
use crate::turns::{self, Step};

/// Sessions kept in the thread-local cache (matches `projection::KEPT`).
const KEPT: usize = 16;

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
    /// Cached summary range hash keyed by `(range.start, range.end, group) -> hash`.
    ranges: HashMap<(usize, usize, bool), u64>,
    /// Cached content-complete range hash keyed by `(range.start, range.end) -> hash`.
    detail_ranges: HashMap<(usize, usize), u64>,
    last_used: u64,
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
            ranges: HashMap::new(),
            detail_ranges: HashMap::new(),
            last_used: 0,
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
        self.first_id = t.messages.first().map(|m| m.id().to_owned());
        self.last_id = t.messages.last().map(|m| m.id().to_owned());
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

thread_local! {
    static CACHE: RefCell<HashMap<(u64, String), SessionCache>> = RefCell::new(HashMap::new());
    static LRU_TICK: Cell<u64> = const { Cell::new(0) };
}

fn sync_entry<'a, S: TimelineHost>(
    map: &'a mut HashMap<(u64, String), SessionCache>,
    s: &S,
    t: &Transcript,
    version: u64,
    edits: bool,
    script_diffs: bool,
    flatten_cm: bool,
) -> &'a mut SessionCache {
    let tick = LRU_TICK.get().wrapping_add(1);
    LRU_TICK.set(tick);
    let session_key = (s.transcript_source_id(), t.session.clone());
    if !map.contains_key(&session_key)
        && map.len() >= KEPT
        && let Some(oldest) = map.iter().min_by_key(|(_, v)| v.last_used).map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
    match map.entry(session_key) {
        Entry::Occupied(occ) => {
            let entry = occ.into_mut();
            let same_flags = entry.edits == edits && entry.script_diffs == script_diffs && entry.flatten_cm == flatten_cm;
            entry.last_used = tick;
            if same_flags && entry.version == version && entry.same_shape(t) {
                return entry;
            }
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
            entry
        }
        Entry::Vacant(vac) => {
            let mut c = SessionCache::new(version, edits, script_diffs, flatten_cm, t);
            c.last_used = tick;
            vac.insert(c)
        }
    }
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
        return hash_uncached(&t.messages[range], edits, group);
    };
    CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        let entry = sync_entry(&mut map, s, t, version, edits, script_diffs, flatten_cm);
        if let Some(v) = entry.get_range(&range, group) {
            return v;
        }
        let last_tool = (!group).then(|| last_tool_in(&t.messages[range.clone()])).flatten();
        let mut h = DefaultHasher::new();
        (range.end - range.start).hash(&mut h);
        for (rel, (slot, m)) in entry.per_msg[range.clone()].iter_mut().zip(&t.messages[range.clone()]).enumerate() {
            let trailing_from = (!group).then(|| trailing_text_from(rel, last_tool)).flatten();
            let mh = if has_trailing_text(m, trailing_from) {
                message_hash(m, edits, trailing_from)
            } else {
                *slot.get_or_insert_with(|| message_hash(m, edits, None))
            };
            mh.hash(&mut h);
        }
        let combined = h.finish();
        entry.ranges.insert((range.start, range.end, group), combined);
        combined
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
            detail_message_hash(m).hash(&mut h);
        }
        return h.finish();
    };
    CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        let entry = sync_entry(&mut map, s, t, version, edits, script_diffs, flatten_cm);
        if let Some(&v) = entry.detail_ranges.get(&(range.start, range.end)) {
            return v;
        }
        let mut h = DefaultHasher::new();
        (range.end - range.start).hash(&mut h);
        for (slot, m) in entry.per_msg_detail[range.clone()].iter_mut().zip(&t.messages[range.clone()]) {
            let mh = *slot.get_or_insert_with(|| detail_message_hash(m));
            mh.hash(&mut h);
        }
        let combined = h.finish();
        entry.detail_ranges.insert((range.start, range.end), combined);
        combined
    })
}

fn hash_json(v: &Value, h: &mut impl Hasher) {
    match v {
        Value::Null => 0u8.hash(h),
        Value::Bool(b) => (1u8, *b).hash(h),
        Value::Number(n) => {
            2u8.hash(h);
            if let Some(i) = n.as_i64() {
                (0u8, i).hash(h);
            } else if let Some(u) = n.as_u64() {
                (1u8, u).hash(h);
            } else if let Some(f) = n.as_f64() {
                (2u8, f.to_bits()).hash(h);
            }
        }
        Value::String(s) => (3u8, s.as_str()).hash(h),
        Value::Array(arr) => {
            (4u8, arr.len()).hash(h);
            for item in arr {
                hash_json(item, h);
            }
        }
        Value::Object(obj) => {
            (5u8, obj.len()).hash(h);
            for (k, val) in obj {
                k.as_str().hash(h);
                hash_json(val, h);
            }
        }
    }
}

fn detail_message_hash(m: &Message) -> u64 {
    let mut h = DefaultHasher::new();
    match m {
        Message::User { id, text } => (0u8, id, text).hash(&mut h),
        Message::Notice(n) => (1u8, &n.id, format!("{:?}", n.kind)).hash(&mut h),
        Message::Compaction(c) => (2u8, &c.id, std::mem::discriminant(&c.status), c.manual, &c.summary, c.native, &c.error, c.created).hash(&mut h),
        Message::Note { id, text, failed, step } => {
            (3u8, id, text, *failed).hash(&mut h);
            detail_assistant_hash(step, &mut h);
        }
        Message::Assistant(a) => {
            4u8.hash(&mut h);
            detail_assistant_hash(a, &mut h);
        }
    }
    h.finish()
}

fn detail_assistant_hash(a: &opencode_kit::model::Assistant, h: &mut impl Hasher) {
    (&a.id, a.completed, &a.error, &a.text_phases, a.parts.len()).hash(h);
    if let Some(f) = &a.failure {
        (true, &f.kind, &f.message, f.retry_after_ms, &f.body).hash(h);
    } else {
        false.hash(h);
    }
    for p in &a.parts {
        match p {
            Part::Tool { id, name, title, status, input, files, metadata } => {
                (0u8, id, name, title, std::mem::discriminant(status), files.len()).hash(h);
                for f in files {
                    (&f.mime, &f.name, &f.media, f.bytes.len()).hash(h);
                }
                hash_json(input, h);
                hash_json(metadata, h);
            }
            Part::Reasoning { text, started, completed } => (1u8, text, started, completed).hash(h),
            Part::Text { text } => (2u8, text).hash(h),
        }
    }
}

fn hash_uncached(messages: &[Message], edits: bool, group: bool) -> u64 {
    let last_tool = (!group).then(|| last_tool_in(messages)).flatten();
    let mut h = DefaultHasher::new();
    messages.len().hash(&mut h);
    for (rel, m) in messages.iter().enumerate() {
        message_hash(m, edits, (!group).then(|| trailing_text_from(rel, last_tool)).flatten()).hash(&mut h);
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

fn message_hash(m: &Message, edits: bool, trailing_from: Option<usize>) -> u64 {
    let mut h = DefaultHasher::new();
    if let Message::Notice(n) = m {
        (3u8, &n.id, format!("{:?}", n.kind)).hash(&mut h);
    }
    let step = match m {
        Message::Assistant(a) => Some(a),
        Message::Note { step, .. } => Some(&**step),
        _ => None,
    };
    if let Some(a) = step {
        (&a.id, a.completed, a.parts.len(), &a.text_phases).hash(&mut h);
        for (pi, p) in a.parts.iter().enumerate() {
            match p {
                Part::Tool { id, name, title, status, input, files, metadata } => {
                    let call = crate::tools::Call { id, name, status, input, metadata };
                    let empty_input = input.as_object().is_none_or(|o| o.is_empty());
                    let out = opencode_kit::model::tool_output(status, metadata).unwrap_or("");
                    let ob = out.as_bytes();
                    (
                        0u8,
                        id,
                        name,
                        title,
                        std::mem::discriminant(status),
                        empty_input,
                        crate::tools::path(input),
                        files.len(),
                        crate::tools::file_draws_card(&call),
                        crate::tools::skill_name(&call),
                    )
                        .hash(&mut h);
                    (
                        input["command"].as_str(),
                        input["background"].as_bool(),
                        metadata["shellID"].as_str(),
                        metadata["error"].as_bool(),
                        opencode_kit::model::tool_error(metadata).map(str::len),
                        ob.len(),
                        &ob[..ob.len().min(16)],
                        &ob[ob.len().saturating_sub(16)..],
                        metadata["status"].as_str(),
                        metadata["exit"].as_i64(),
                        metadata["loaded"].as_array().map(Vec::len),
                        metadata["files"].as_array().map(|f| (f.len(), f.first().and_then(|x| x["file"].as_str()), f.get(1).and_then(|x| x["file"].as_str()))),
                    )
                        .hash(&mut h);
                    if edits {
                        crate::activity::rules::script_changes(name, status, metadata)
                            .for_each(|(i, f)| (i, f["file"].as_str(), crate::tools::script::is_card(f)).hash(&mut h));
                    }
                    if name == "execute" {
                        let calls = metadata["toolCalls"].as_array();
                        calls.map(Vec::len).hash(&mut h);
                        for c in calls.into_iter().flatten() {
                            (
                                c["tool"].as_str(),
                                c["status"].as_str(),
                                c["input"]["method"].as_str(),
                                c["input"]["filePath"].as_str(),
                                c["input"]["path"].as_str(),
                                c["input"]["namespace"].as_str(),
                                c["input"]["query"].as_str(),
                                c["input"]["command"].as_str(),
                                c["input"]["url"].as_str(),
                                c["input"]["label"].as_str(),
                                c["input"].as_object().map(serde_json::Map::len),
                            )
                                .hash(&mut h);
                        }
                    }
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

pub(super) fn has_async_markdown(body: &str) -> bool {
    body.contains("mermaid") || rune_kit::math::may_have_math(body)
}

pub(super) fn steps_have_async_markdown(steps: &[Step<'_>]) -> bool {
    steps.iter().any(|st| match st {
        Step::Thought { body, .. } | Step::Text { body } => has_async_markdown(body),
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
                let call = crate::tools::Call {
                    id: t.id,
                    name: t.name,
                    status: t.status,
                    input: t.input,
                    metadata: t.metadata,
                };
                crate::tools::shell_follow(&call, |_| false)
                    .and_then(|(id, _)| s.shell_output(id))
                    .map(str::len)
                    .hash(&mut h);
            }
        } else if let Step::Change { msg, script, index, .. } = st {
            s.tool_row_action_version(&crate::tools::script::change_id(msg, script, *index)).hash(&mut h);
        }
    }
    if has_images {
        let m = s.media_store();
        (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str())).hash(&mut h);
    }
    h.finish()
}

pub(super) type LookStamp = (usize, u64, bool, bool, bool, u8, &'static str, bool, u64);
pub(super) type BaseStamp<'a> = (&'a str, LookStamp, u64, [u32; 3], bool);
pub(super) type TurnStamp<'a> = (BaseStamp<'a>, [u32; 3], crate::detail::Detail, [bool; 5]);
pub(super) type GroupInnerStamp = (u64, u64, u64);
pub(super) type ToolsAuxStamp<'a> = (Option<&'a str>, u64, u64, Option<GroupInnerStamp>, Vec<String>, u64);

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
        let flags = [script_diffs, flatten_cm, s.wrap_code_blocks(), s.reduced_motion(), s.smooth_timeline()];
        (self.base, fold, detail, flags)
    }

    pub(super) fn tools_aux<'s, S: TimelineHost>(
        self,
        s: &'s S,
        group_key: Option<&str>,
        steps: &[Step<'_>],
    ) -> ToolsAuxStamp<'s> {
        let group_inner = group_key.map(|gk| {
            (
                s.expanded().stamp("r-"),
                s.expanded().stamp(&format!("{gk}:events:")),
                s.shell_output_version(),
            )
        });
        (
            s.session_directory(self.base.0),
            s.expanded().stamp("tool:"),
            s.expanded().stamp("execute-details:"),
            group_inner,
            crate::copied::current(s),
            calls_aux_stamp(s, steps),
        )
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
