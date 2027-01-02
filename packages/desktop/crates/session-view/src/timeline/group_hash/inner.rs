//! Non-generic cache lookup, incremental range hashing, width selection, and auxiliary stamp
//! helpers outlined from [`super`].

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use opencode_kit::model::{
    Message, ModelRef, Part, TextPhase, ToolPayload, ToolStatus, Transcript,
};
use rune_knobs::Knobs;

use super::super::lru::{OwnedSessionKey, SessionKey, SessionLru};
use super::{
    CACHE, KEPT, SessionCache, SubagentRowStamp, detail_message_hash, has_indented_fence,
    has_mermaid_fence, hash_notice_kind, may_display_math, may_have_table, steps_from_locs,
};
use crate::TimelineHost;
use crate::activity::events::SubagentTarget;
use crate::detail::{Category, Detail, Placement};
use crate::disclosure::Disclosures;
use crate::images::MediaStore;
use crate::subagent_card;
use crate::turns::{self, Step};

/// Object-safe host boundary for non-generic `group_hash` helpers in this module.
pub(super) trait Host {
    fn transcript_source_id(&self) -> u64;
    fn transcript_version(&self, session: &str) -> Option<u64>;
    fn transcript_change_since(&self, session: &str, since: u64) -> Option<(usize, usize)>;
    fn record_cache_lookup(&self, hit: bool);
    fn timeline_tiles(&self) -> bool;
    fn is_session_executing(&self, session: &str) -> bool;
    fn awaiting_approval(&self, session: &str) -> bool;
    fn width_for(&self, session: Option<&str>) -> f32;
    fn table_width_for(&self, session: Option<&str>) -> f32;
    fn diagram_width_for(&self, session: Option<&str>) -> f32;
    fn tool_row_action_version(&self, id: &str) -> u64;
    fn job_stamp(&self, name: &str, payload: &ToolPayload) -> Option<u64>;
    fn shell_output_version(&self) -> u64;
    fn shell_output(&self, shell: &str) -> Option<&str>;
    fn media_store(&self) -> &MediaStore;
    fn shell_running(&self, shell: &str) -> bool;
    fn shell_job_running(&self, shell: &str) -> bool;
    fn can_open_subagent(&self) -> bool;
    fn resolve_subagent_owned(&self, parent: &str, target: SubagentTarget<'_>) -> Option<String>;
    fn subagent_run(
        &self,
        parent: &str,
        call: &str,
        child: Option<&str>,
        status: &ToolStatus,
    ) -> subagent_card::Run;
    fn subagent_model_ref(&self, child: &str) -> Option<&ModelRef>;
    fn subagent_waiting(&self, child: &str) -> bool;
    fn knobs(&self) -> &Knobs;
    fn expanded(&self) -> &Disclosures;
    fn copied_stamp(&self) -> u64;
    fn finished_shell_stamp(&self, session: &str, shell: &str) -> Option<crate::tools::FinishedShellStamp>;
}

impl<S: TimelineHost> Host for S {
    fn transcript_source_id(&self) -> u64 {
        <S as TimelineHost>::transcript_source_id(self)
    }
    fn transcript_version(&self, session: &str) -> Option<u64> {
        <S as TimelineHost>::transcript_version(self, session)
    }
    fn transcript_change_since(&self, session: &str, since: u64) -> Option<(usize, usize)> {
        <S as TimelineHost>::transcript_change_since(self, session, since)
    }
    fn record_cache_lookup(&self, hit: bool) {
        <S as TimelineHost>::record_cache_lookup(self, hit);
    }
    fn timeline_tiles(&self) -> bool {
        <S as TimelineHost>::timeline_tiles(self)
    }
    fn is_session_executing(&self, session: &str) -> bool {
        <S as TimelineHost>::is_session_executing(self, session)
    }
    fn awaiting_approval(&self, session: &str) -> bool {
        crate::working::awaiting_approval(self, session)
    }
    fn width_for(&self, session: Option<&str>) -> f32 {
        crate::genui::width_for(self, session)
    }
    fn table_width_for(&self, session: Option<&str>) -> f32 {
        crate::genui::table_width_for(self, session)
    }
    fn diagram_width_for(&self, session: Option<&str>) -> f32 {
        crate::genui::diagram_width_for(self, session)
    }
    fn tool_row_action_version(&self, id: &str) -> u64 {
        <S as TimelineHost>::tool_row_action_version(self, id)
    }
    fn job_stamp(&self, name: &str, payload: &ToolPayload) -> Option<u64> {
        crate::tools::media::job_stamp(self, name, payload)
    }
    fn shell_output_version(&self) -> u64 {
        <S as TimelineHost>::shell_output_version(self)
    }
    fn shell_output(&self, shell: &str) -> Option<&str> {
        <S as TimelineHost>::shell_output(self, shell)
    }
    fn media_store(&self) -> &MediaStore {
        <S as TimelineHost>::media_store(self)
    }
    fn shell_running(&self, shell: &str) -> bool {
        <S as TimelineHost>::shell_running(self, shell)
    }
    fn shell_job_running(&self, shell: &str) -> bool {
        <S as TimelineHost>::shell_job_running(self, shell)
    }
    fn can_open_subagent(&self) -> bool {
        <S as TimelineHost>::can_open_subagent(self)
    }
    fn resolve_subagent_owned(&self, parent: &str, target: SubagentTarget<'_>) -> Option<String> {
        <S as TimelineHost>::resolve_subagent(self, parent, target).map(str::to_owned)
    }
    fn subagent_run(
        &self,
        parent: &str,
        call: &str,
        child: Option<&str>,
        status: &ToolStatus,
    ) -> subagent_card::Run {
        <S as TimelineHost>::subagent_run(self, parent, call, child, status)
    }
    fn subagent_model_ref(&self, child: &str) -> Option<&ModelRef> {
        <S as TimelineHost>::subagent_model_ref(self, child)
    }
    fn subagent_waiting(&self, child: &str) -> bool {
        <S as TimelineHost>::subagent_waiting(self, child)
    }
    fn knobs(&self) -> &Knobs {
        <S as TimelineHost>::knobs(self)
    }
    fn expanded(&self) -> &Disclosures {
        <S as TimelineHost>::expanded(self)
    }
    fn copied_stamp(&self) -> u64 {
        crate::copied::stamp(self)
    }
    fn finished_shell_stamp(&self, session: &str, shell: &str) -> Option<crate::tools::FinishedShellStamp> {
        crate::tools::finished_shell_stamp(self, session, shell)
    }
}

#[derive(Clone, Copy)]
pub(super) struct CacheKey {
    pub(super) source_id: u64,
    pub(super) version: u64,
    pub(super) edits: bool,
    pub(super) flatten_cm: bool,
}

#[inline(never)]
fn sync_entry(
    entry: &mut SessionCache,
    t: &Transcript,
    key: CacheKey,
    change_since: &dyn Fn(u64) -> Option<(usize, usize)>,
) {
    let same_flags = entry.edits == key.edits
        && entry.flatten_cm == key.flatten_cm;
    if !(same_flags && entry.version == key.version && entry.same_shape(t)) {
        if same_flags {
            match change_since(entry.version) {
                Some((0, usize::MAX)) if entry.same_shape(t) => entry.version = key.version,
                Some((0, usize::MAX)) => {
                    entry.reset(key.version, key.edits, key.flatten_cm, t);
                }
                Some((by, dirty))
                    if super::super::lru::prepend_matches(
                        t,
                        entry.len,
                        entry.first_id.as_deref(),
                        entry.last_id.as_deref(),
                        by,
                        dirty,
                    ) =>
                {
                    entry.prepend_and_invalidate(by, dirty, key.version, t);
                }
                Some((0, at))
                    if at == 0
                        || entry.first_id.as_deref() == t.messages.first().map(Message::id) =>
                {
                    entry.invalidate_from(at, key.version, t);
                }
                _ => entry.reset(key.version, key.edits, key.flatten_cm, t),
            }
        } else {
            entry.reset(key.version, key.edits, key.flatten_cm, t);
        }
    }
}

pub(super) fn with_entry<R>(
    cache: &mut SessionLru<OwnedSessionKey, SessionCache, KEPT>,
    t: &Transcript,
    key: CacheKey,
    change_since: &dyn Fn(u64) -> Option<(usize, usize)>,
    f: impl FnOnce(&mut SessionCache) -> R,
) -> R {
    let lookup = (key.source_id, t.session.as_str());
    if let Some(entry) = cache.get_mut(&lookup as &dyn SessionKey) {
        sync_entry(entry, t, key, change_since);
        return f(entry);
    }
    super::super::lru::ensure_rest_hook();
    let entry = cache.insert_or_evict(
        OwnedSessionKey(key.source_id, t.session.clone()),
        SessionCache::new(key.version, key.edits, key.flatten_cm, t),
    );
    f(entry)
}

/// An open permission changes which running commands a group's heading counts before any part
/// changes. Keep this bit outside the transcript cache too.
fn approval_bit(s: &dyn Host, t: &Transcript, range: &Range<usize>) -> u64 {
    let unfinished = matches!(t.messages[range.clone()].last(), Some(Message::Assistant(a)) if a.completed.is_none());
    u64::from(unfinished && s.awaiting_approval(&t.session)) << 1
}

#[inline(never)]
pub(super) fn of(
    s: &dyn Host,
    t: &Transcript,
    range: Range<usize>,
    group: bool,
    detail: &Detail,
    flatten_cm: bool,
) -> u64 {
    let edits = detail.placement(Category::Edit) != Placement::Hidden;
    // Stop changes foreground ownership before any part changes. Keep this bit
    // outside the transcript cache; a closed step already hashes its completion.
    let executing = group
        && s.timeline_tiles()
        && matches!(t.messages[range.clone()].last(), Some(Message::Assistant(a)) if a.completed.is_none())
        && s.is_session_executing(&t.session);
    let live_bits = u64::from(executing) | if group { approval_bit(s, t, &range) } else { 0 };
    let Some(version) = s.transcript_version(&t.session) else {
        return hash_uncached(&t.messages[range], group) ^ live_bits;
    };
    CACHE.with_borrow_mut(|cache| {
        let key = CacheKey {
            source_id: s.transcript_source_id(),
            version,
            edits,
            flatten_cm,
        };
        with_entry(
            cache,
            t,
            key,
            &|since| s.transcript_change_since(&t.session, since),
            |entry| {
                if let Some(v) = entry.get_range(&range, group) {
                    s.record_cache_lookup(true);
                    return v;
                }
                s.record_cache_lookup(false);
                let last_tool = (!group)
                    .then(|| last_tool_in(&t.messages[range.clone()]))
                    .flatten();
                let mut h = DefaultHasher::new();
                (range.end - range.start).hash(&mut h);
                for (rel, (slot, m)) in entry.per_msg[range.clone()]
                    .iter_mut()
                    .zip(&t.messages[range.clone()])
                    .enumerate()
                {
                    let trailing_from = (!group)
                        .then(|| trailing_text_from(rel, last_tool))
                        .flatten();
                    let mh = if has_trailing_text(m, trailing_from) {
                        message_hash(m, trailing_from)
                    } else {
                        *slot.get_or_insert_with(|| message_hash(m, None))
                    };
                    mh.hash(&mut h);
                }
                let combined = h.finish();
                entry
                    .ranges
                    .insert((range.start, range.end, group), combined);
                combined
            },
        )
    }) ^ live_bits
}

#[inline(never)]
pub(super) fn detail_of(
    s: &dyn Host,
    t: &Transcript,
    range: Range<usize>,
    detail: &Detail,
    flatten_cm: bool,
) -> u64 {
    let edits = detail.placement(Category::Edit) != Placement::Hidden;
    let approval = approval_bit(s, t, &range);
    let Some(version) = s.transcript_version(&t.session) else {
        let mut h = DefaultHasher::new();
        range.len().hash(&mut h);
        for m in &t.messages[range] {
            detail_message_hash(m, None).hash(&mut h);
        }
        return h.finish() ^ approval;
    };
    CACHE.with_borrow_mut(|cache| {
        let key = CacheKey {
            source_id: s.transcript_source_id(),
            version,
            edits,
            flatten_cm,
        };
        with_entry(
            cache,
            t,
            key,
            &|since| s.transcript_change_since(&t.session, since),
            |entry| {
                if let Some(&v) = entry.detail_ranges.get(&(range.start, range.end)) {
                    s.record_cache_lookup(true);
                    return v;
                }
                s.record_cache_lookup(false);
                let SessionCache {
                    per_msg_detail,
                    part_detail,
                    detail_ranges,
                    ..
                } = entry;
                let mut h = DefaultHasher::new();
                (range.end - range.start).hash(&mut h);
                for (slot, m) in per_msg_detail[range.clone()]
                    .iter_mut()
                    .zip(&t.messages[range.clone()])
                {
                    let mh = *slot.get_or_insert_with(|| detail_message_hash(m, Some(part_detail)));
                    mh.hash(&mut h);
                }
                let combined = h.finish();
                detail_ranges.insert((range.start, range.end), combined);
                combined
            },
        )
    }) ^ approval
}

fn hash_uncached(messages: &[Message], group: bool) -> u64 {
    let last_tool = (!group).then(|| last_tool_in(messages)).flatten();
    let mut h = DefaultHasher::new();
    messages.len().hash(&mut h);
    for (rel, m) in messages.iter().enumerate() {
        message_hash(
            m,
            (!group)
                .then(|| trailing_text_from(rel, last_tool))
                .flatten(),
        )
        .hash(&mut h);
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
    let Some(from) = trailing_from else {
        return false;
    };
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
                Part::Reasoning {
                    text,
                    started,
                    completed,
                } => {
                    (1u8, text, started, completed).hash(&mut h);
                }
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

#[inline(never)]
pub(super) fn markdown_width_for(s: &dyn Host, session: Option<&str>, body: &str) -> (f32, bool) {
    let has_fence = body.contains("```") || body.contains("~~~");
    if may_have_table(body) {
        (s.table_width_for(session), false)
    } else if may_display_math(body, has_fence) || (has_fence && has_indented_fence(body)) {
        (s.width_for(session), false)
    } else if has_fence && has_mermaid_fence(body) {
        (s.diagram_width_for(session), false)
    } else {
        (crate::style::content_w(), has_fence)
    }
}

#[inline(never)]
pub(super) fn calls_aux_stamp(s: &dyn Host, session: &str, steps: &[Step<'_>]) -> u64 {
    let mut h = DefaultHasher::new();
    let mut has_images = false;
    for st in steps {
        if let Some(t) = st.tool_ref() {
            s.tool_row_action_version(t.id).hash(&mut h);
            s.job_stamp(t.name, t.payload).hash(&mut h);
            has_images |= crate::images::shows_tool(t.name, t.payload, t.files);
            if t.name == "shell" || t.name == "bash" {
                let call = crate::tools::Call::from_payload(t.id, t.name, t.status, t.payload);
                if let Some((id, _)) = crate::tools::shell_follow(&call, |_| false) {
                    (
                        true,
                        s.shell_output_version(),
                        s.shell_output(id).map(str::len),
                        s.finished_shell_stamp(session, id),
                    )
                        .hash(&mut h);
                } else {
                    false.hash(&mut h);
                }
            }
        } else if let Step::Change {
            msg, script, index, ..
        } = st
        {
            s.tool_row_action_version(&crate::tools::script::change_id(msg, script, *index))
                .hash(&mut h);
        } else if let Step::Text { body } = st {
            has_images |= body.may_have_image();
        }
    }
    if has_images {
        let m = s.media_store();
        (
            m.markdown.version(),
            m.media.version(),
            m.viewing.as_ref().map(|v| v.id.as_str()),
        )
            .hash(&mut h);
    }
    h.finish()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn events_tile_stamp(
    s: &dyn Host,
    session: &str,
    row_key: &str,
    open: bool,
    locs: &[turns::Loc],
    messages: &[Message],
) -> Option<u64> {
    let mut h = DefaultHasher::new();
    let expanded = s.expanded();
    let sub_stamp = expanded.stamp_parts(row_key, ":", "");
    let any_sub = sub_stamp != 0
        || expanded.any_shutting_parts(row_key, ":item-", "")
        || expanded.any_shutting_parts(row_key, ":solo:", "");
    (sub_stamp, any_sub).hash(&mut h);
    if open || any_sub {
        s.copied_stamp().hash(&mut h);
    }
    if let Some(steps) = steps_from_locs(locs, messages) {
        let is_solo =
            s.timeline_tiles() && crate::timeline::steps_render_solo(&steps, row_key.contains(":events:"));
        let sub_prefix = if is_solo { ":solo:" } else { ":item-" };
        let mut open_shells: Option<HashSet<&str>> = None;
        let mut shell_probes = 0usize;
        for st in &steps {
            if let Some(e) = crate::activity::label::step_event(st)
                && e.kind == crate::activity::events::Kind::Shell
                && let Some(id) = e.shell.as_deref()
            {
                if e.verb == crate::activity::events::Verb::Started {
                    let fin = s.finished_shell_stamp(session, id);
                    let running = fin.is_none() && s.shell_running(id);
                    let job_running = fin.is_none() && s.shell_job_running(id);
                    let item_open = if fin.is_some() || !any_sub || expanded.is_empty() {
                        false
                    } else if let Some(set) = &open_shells {
                        set.contains(id)
                    } else if shell_probes >= 2 || (shell_probes >= 1 && expanded.len() > 8) {
                        open_shells.insert(collect_open_shell_ids(expanded, row_key, sub_prefix)).contains(id)
                    } else {
                        shell_probes += 1;
                        expanded.iter().any(|k| {
                            k.strip_prefix(row_key).is_some_and(|r| r.starts_with(sub_prefix))
                                && k.strip_suffix(id).is_some_and(|head| head.ends_with(":sh:"))
                                && crate::tools::shell_event_key_visible(expanded, k)
                        })
                    };
                    let live = if !item_open {
                        None
                    } else if running || job_running {
                        Some((Some(s.shell_output_version()), s.shell_output(id).map(str::len)))
                    } else {
                        Some((None, s.shell_output(id).map(str::len)))
                    };
                    (1u8, fin, running, job_running, live).hash(&mut h);
                } else if e.shell_result.is_none() && (open || any_sub) {
                    let fin = s.finished_shell_stamp(session, id);
                    let live = fin.is_none().then(|| s.shell_output(id).map(str::len));
                    (2u8, fin, live).hash(&mut h);
                }
            }
        }
    }
    Some(h.finish())
}

fn collect_open_shell_ids<'a>(expanded: &'a Disclosures, row_key: &str, sub_prefix: &str) -> HashSet<&'a str> {
    let mut out = HashSet::new();
    for k in expanded.iter() {
        let k = k.as_str();
        if k.strip_prefix(row_key).is_some_and(|r| r.starts_with(sub_prefix))
            && let Some(first) = k.find(":sh:")
            && crate::tools::shell_event_key_visible(expanded, k)
        {
            let mut start = first;
            loop {
                out.insert(&k[start + 4..]);
                // Step past `:sh` so overlapping `:sh:sh:` segments share their middle `:`.
                let next = start + 3;
                let Some(pos) = k[next..].find(":sh:") else { break };
                start = next + pos;
            }
        }
    }
    out
}

fn subagent_detail(error: Option<&str>, model: Option<&ModelRef>, live_id: u64) -> u64 {
    if error.is_none() && model.is_none() && live_id == 0 {
        return 0;
    }
    let mut h = DefaultHasher::new();
    (error, model.map(|m| (&m.provider, &m.id)), live_id).hash(&mut h);
    h.finish()
}

#[inline(never)]
pub(super) fn subagent_row_stamp(s: &dyn Host, session: &str, step: &Step<'_>) -> SubagentRowStamp {
    let can_open = s.can_open_subagent();
    let event = crate::activity::label::step_event(step);
    let resolved = event
        .as_ref()
        .and_then(|e| s.resolve_subagent_owned(session, e.subagent_target()));
    if !s.timeline_tiles() {
        let err = step.tool_ref().and_then(|t| {
            let e = event.as_ref().filter(|e| {
                e.error.is_none() && e.verb != crate::activity::events::Verb::Stopped
            })?;
            let run = s.subagent_run(session, t.id, resolved.as_deref(), t.status);
            (e.failed || run.state == subagent_card::State::Failed)
                .then_some(run.error)
                .flatten()
        });
        return (
            can_open.then_some(resolved).flatten(),
            can_open,
            subagent_detail(err.as_deref(), None, 0),
            None,
        );
    }
    let model = resolved
        .as_deref()
        .and_then(|child| s.subagent_model_ref(child));
    if let Some(t) = step.tool_ref() {
        let run = s.subagent_run(session, t.id, resolved.as_deref(), t.status);
        let waiting = resolved.as_deref().is_some_and(|c| s.subagent_waiting(c));
        let tag = match run.state {
            subagent_card::State::Running => 1,
            subagent_card::State::Done => 2,
            subagent_card::State::Failed => 3,
            subagent_card::State::Steered => 4,
            subagent_card::State::Stopped => 5,
        } | (u8::from(run.result.is_some() || !run.steps.is_empty()) << 4);
        let live = event.as_ref().is_some_and(|e| {
            crate::activity::event_row::subagent_timer_live(e, run.state, waiting)
        });
        let (live_id, ms) = if live && run.live_time.is_some() {
            // Negative sentinel distinguishes LiveText width tiers (0..=3) from non-negative stamp_ms.
            (run.live_time_id, run.ms.filter(|&ms| ms >= 0).map(|ms| -1 - i64::from(crate::activity::tiles::time_slot_tier(ms))))
        } else {
            (0, crate::activity::tiles::stamp_ms(s.knobs(), run.ms, live))
        };
        (
            resolved,
            can_open,
            subagent_detail(run.error.as_deref(), model, live_id),
            Some((tag, ms, waiting)),
        )
    } else {
        let ms = resolved
            .as_deref()
            .map(|c| s.subagent_run(session, "", Some(c), &ToolStatus::Completed))
            .filter(|run| run.state != subagent_card::State::Running)
            .and_then(|run| run.ms);
        (
            resolved,
            can_open,
            subagent_detail(None, model, 0),
            Some((0, ms, false)),
        )
    }
}
