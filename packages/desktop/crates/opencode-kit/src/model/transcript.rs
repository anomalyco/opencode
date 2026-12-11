//! Live session transcript state, page merging, gap barrier, and `/api/event` application.

mod append_proof;
mod eq;
mod retained;
mod streaming;
pub(crate) use self::streaming::store_bytes as streaming_store_bytes;

pub use self::append_proof::TextAppendProof;
pub(super) use self::append_proof::{AppendEvent, TextAppendTracker};
pub(super) use self::retained::shrink_messages_slack;

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use self::streaming::{
    clear_streaming_message, clear_streaming_messages, clear_streaming_transcript, is_streaming,
    mark_streaming, retain_streaming_parts, stream_ordinal, unmark_streaming,
};

use self::eq::message_eq;
use super::{
    Assistant, CompactionStatus, Message, OptTimestamp, Part, Retry, StepError, Tokens, ToolPayload, ToolStatus,
    compaction, intern_agent, model_of, notice, parse_attachments, s, set_user_created, strings, tool,
};

/// In a dropped stream's gapped steps (`Transcript::apply_caught_from`): a step not known yet when
/// it dropped is gapped too, until the page read after it lands.
pub const UNSEEN: &str = "\u{0}unseen";

/// One open transcript, kept current from events.
#[derive(Clone, Debug, Default)]
pub struct Transcript {
    pub session: String,
    pub messages: Vec<Message>,
    /// Explicit packing state for older off-viewport messages (`Hot` or `Tiered` cold chunks).
    pub cold: super::Packing,
    /// Tiny bounded sidecar tracking verified append-only epochs for streaming `Part::Text` and `Part::Reasoning` slots.
    pub(super) append_proofs: TextAppendTracker,
}

impl Transcript {
    /// Verified append-only lineage proof for `Part::Text` at `(message, part)`.
    pub fn text_append_proof(&self, message: usize, part: usize) -> Option<TextAppendProof> {
        let Message::Assistant(a) = self.messages.get(message)? else { return None };
        let Some(Part::Text { text }) = a.parts.get(part) else { return None };
        let part_gen = a.part_gen(part)?;
        self.append_proofs.proof_for(&a.id, part, part_gen, text.len())
    }

    /// Verified append-only lineage proof for `Part::Reasoning` at `(message, part)`.
    pub fn reasoning_append_proof(&self, message: usize, part: usize) -> Option<TextAppendProof> {
        let Message::Assistant(a) = self.messages.get(message)? else { return None };
        let Some(Part::Reasoning { text, .. }) = a.parts.get(part) else { return None };
        let part_gen = a.part_gen(part)?;
        self.append_proofs.proof_for(&a.id, part, part_gen, text.len())
    }

    /// Owned heap bytes retained by the per-transcript streaming append-proof sidecar (`0` when idle).
    pub fn append_proof_bytes(&self) -> usize { self.append_proofs.heap_bytes() }

    fn last_assistant_mut(&mut self, pred: impl Fn(&Assistant) -> bool) -> Option<(usize, &mut Assistant)> {
        self.messages.iter_mut().enumerate().rev().find_map(|(i, m)| match m {
            Message::Assistant(a) if pred(a) => Some((i, a)),
            _ => None,
        })
    }

    fn assistant_at(&mut self, id: &str) -> Option<(usize, &mut Assistant)> {
        self.last_assistant_mut(|a| a.id == id)
    }

    fn with_assistant_mut(&mut self, id: &str, f: impl FnOnce(&mut Assistant)) -> Option<usize> {
        let (at, a) = self.assistant_at(id)?;
        f(a);
        Some(at)
    }

    /// The assistant step still producing output, if any.
    pub fn busy(&self) -> bool {
        // A notice (a model switched with the prompt) doesn't end the turn it lands in.
        let last = self.messages.iter().rev().find(|m| !matches!(m, Message::Notice(_)));
        matches!(last, Some(Message::Assistant(a)) if a.completed.is_none() && !a.has_error())
            || matches!(last, Some(Message::User { .. }))
    }

    /// The latest assistant step while it's unfinished: the reply whose calls are running. Only
    /// the newest step can be; an older one left without its end (a stream that dropped) isn't
    /// the one at work. It stops at the newest assistant step, so it reads a few messages at any
    /// transcript size.
    pub fn open_reply(&self) -> Option<&Assistant> {
        self.messages.iter().rev().find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        }).filter(|a| a.completed.is_none())
    }

    /// What a stream that drops now leaves mid-text: the assistant steps still open, and
    /// ([`UNSEEN`]) any step the drop hides the start of, until the next page read says.
    pub fn open_steps(&self) -> HashSet<String> {
        self.messages.iter().filter_map(|m| match m {
            Message::Assistant(a) if a.completed.is_none() && !a.has_error() => Some(a.id.clone()),
            _ => None,
        }).chain(std::iter::once(UNSEEN.to_owned())).collect()
    }

    /// [`Transcript::apply_from`] after the stream dropped while the steps in `gapped` were open
    /// (the catching-up barrier). OpenCode's deltas carry no offset, so one heard after the gap
    /// can't be told apart from one the gap swallowed: a gapped step's deltas are held back, and
    /// its text grows again only from whole text (`*.ended`, a page read). What it shows stays a
    /// prefix of what it ends as: nothing lost into the middle, nothing said twice. Returns the
    /// earliest modified message index when changed, and whether the step ended without its whole
    /// text (its page should be read again).
    pub fn apply_caught_from(&mut self, ty: &str, d: &Value, now: i64, gapped: &mut HashSet<String>) -> (Option<usize>, bool) {
        let mid = s(&d["assistantMessageID"]);
        // A step heard of only after the drop, mid-text, may have started in the gap: its start
        // is gone, so it's gapped too. One whose start is heard now began after it.
        if gapped.contains(UNSEEN) && !mid.is_empty() && !self.contains_id(&mid) && matches!(ty, "session.text.delta" | "session.reasoning.delta") {
            gapped.insert(mid.clone());
        }
        if !gapped.contains(&mid) {
            return (self.apply_from(ty, d, now), false);
        }
        match ty {
            "session.text.delta" | "session.reasoning.delta" => (None, false),
            "session.step.ended" | "session.step.failed" => {
                gapped.remove(&mid);
                (self.apply_from(ty, d, now), true)
            }
            _ => (self.apply_from(ty, d, now), false),
        }
    }

    /// [`Transcript::merge`] after a dropped stream (which, like any page read, keeps the text a
    /// step shows where the page's copy is only a start of it): an open step this page brings
    /// that the drop hid joins the barrier, and a step the page says ended leaves it.
    pub fn merge_caught(&mut self, fresh: Vec<Message>, gapped: &mut HashSet<String>) {
        let unseen = gapped.remove(UNSEEN);
        for m in &fresh {
            let Message::Assistant(new) = m else { continue };
            let open = new.completed.is_none() && !new.has_error();
            // An open step this page brings that the drop hid: what streams next is its middle.
            if unseen && open && !self.contains_id(&new.id) {
                gapped.insert(new.id.clone());
            }
            if !open {
                gapped.remove(&new.id);
            }
        }
        clear_streaming_messages(gapped);
        self.merge(fresh);
    }

    pub fn merge(&mut self, fresh: Vec<Message>) { self.merge_from(fresh); }

    /// Merge a page and return the first message it may have changed. Readers can retain
    /// the prefix, including when a newest-page refresh replaces only recent messages.
    /// `usize::MAX` means every fetched copy was already superseded or the page was empty.
    pub fn merge_from(&mut self, mut fresh: Vec<Message>) -> usize {
        let unpacked = self.unpack_for_merge(&fresh) > 0;
        if !unpacked && !self.has_cold() && self.messages.is_empty() && all_unique_non_empty(&fresh) {
            if fresh.is_empty() { return usize::MAX; }
            for m in &mut fresh {
                if matches!(m, Message::Assistant(_)) { clear_streaming_message(m.id()); }
                restamp_message(m);
            }
            fresh.shrink_to_fit();
            self.append_proofs.step(AppendEvent::ClearAll);
            self.messages = fresh;
            return 0;
        }
        let mut changed = if unpacked { 0 } else { usize::MAX };
        let mut prev_idx: Option<usize> = None;
        let mut index_map: Option<HashMap<String, usize>> = None;
        for mut m in fresh {
            let is_assistant = matches!(m, Message::Assistant(_));
            let after = prev_idx;
            if let Some(index) = find_message_index(&self.messages, &mut index_map, m.id(), after) {
                prev_idx = Some(index);
                let slot = &mut self.messages[index];
                let mut keep_streaming: Vec<(bool, usize)> = Vec::new();
                // Keep live-streamed text when the fetched copy is behind.
                if let (Message::Assistant(old), Message::Assistant(new)) = (&*slot, &mut m)
                    && new.completed.is_none()
                {
                    if old.parts.len() > new.parts.len() { continue; }
                    let both_open = old.completed.is_none() && !old.has_error() && !new.has_error();
                    let (mut text_ord, mut reasoning_ord) = (0usize, 0usize);
                    // OpenCode writes a part's text when the part ends: a page read mid-reply has
                    // it empty or short, and taking it would wipe what streamed (and the deltas
                    // after would run on from nothing). Retain any existing streaming mark only
                    // for unfinished parts whose local text survived intact (#2482, `opencode#68097`).
                    new.parts.update_each(|idx, fresh_part| {
                        let shown = old.parts.get(idx);
                        match fresh_part {
                            Part::Text { text: f } => {
                                let ord = text_ord;
                                text_ord += 1;
                                if let Some(Part::Text { text: o }) = shown && o.starts_with_prose(f) {
                                    if both_open { keep_streaming.push((true, ord)); }
                                    let mut changed = false;
                                    if o.len() > f.len() { *f = o.clone(); changed = true; }
                                    f.ensure_live();
                                    return changed;
                                }
                                false
                            }
                            Part::Reasoning { text: f, completed: f_done, .. } => {
                                let ord = reasoning_ord;
                                reasoning_ord += 1;
                                if let Some(Part::Reasoning { text: o, completed: o_done, .. }) = shown && o.starts_with_reasoning(f) {
                                    if both_open && f_done.is_none() && o_done.is_none() { keep_streaming.push((false, ord)); }
                                    let mut changed = false;
                                    if f_done.is_none() && o_done.is_some() {
                                        *f_done = *o_done;
                                        changed = true;
                                    }
                                    if o.len() > f.len() {
                                        *f = o.clone();
                                        changed = true;
                                    }
                                    if f_done.is_some() { f.settle(); } else { f.ensure_live(); }
                                    return changed;
                                }
                                false
                            }
                            Part::Tool(_) => false,
                        }
                    });
                    for &(idx, phase) in old.text_phases() {
                        if new.text_phase(idx).is_none() { new.set_text_phase(idx, phase); }
                    }
                }
                // Nor rewind a compaction that ended to a copy read while it ran.
                if let (Message::Compaction(old), Message::Compaction(new)) = (&*slot, &m)
                    && old.status != CompactionStatus::Running
                    && new.status == CompactionStatus::Running
                {
                    continue;
                }
                if is_assistant || matches!(*slot, Message::Assistant(_)) {
                    retain_streaming_parts(m.id(), &keep_streaming);
                }
                if message_eq(slot, &m) { continue; }
                if is_assistant || matches!(*slot, Message::Assistant(_)) {
                    self.append_proofs.step(AppendEvent::InvalidateMessage { msg_id: m.id() });
                }
                restamp_message(&mut m);
                *slot = m;
                changed = changed.min(index);
            } else {
                if is_assistant {
                    clear_streaming_message(m.id());
                    self.append_proofs.step(AppendEvent::InvalidateMessage { msg_id: m.id() });
                }
                // After the page's previous message, so a steered prompt stays where the server put it.
                let at = after.map_or_else(|| self.messages.partition_point(|o| o.id() < m.id()), |a| a + 1);
                if let Some(map) = &mut index_map {
                    for v in map.values_mut() { if *v >= at { *v += 1; } }
                    map.insert(m.id().to_owned(), at);
                }
                restamp_message(&mut m);
                self.messages.insert(at, m);
                prev_idx = Some(at);
                changed = changed.min(at);
            }
        }
        shrink_messages_slack(&mut self.messages, 8);
        changed
    }

    /// How many messages show under a staged revert at `boundary`: those before `boundary`'s place
    /// in the transcript. Message IDs do not sort in transcript order (queued prompts keep their
    /// admission ID, automation prompts are `msg_aut_*`), so match the boundary itself first and
    /// fall back to ID order only when the boundary is not loaded (`opencode#68219`).
    pub fn visible_len(&self, boundary: Option<&str>) -> usize {
        let Some(b) = boundary else { return self.messages.len() };
        self.messages
            .iter()
            .position(|m| m.id() == b)
            .or_else(|| self.messages.iter().position(|m| m.id() >= b))
            .unwrap_or(self.messages.len())
    }

    /// Whether event `ty` is handled by [`Transcript::apply`] / [`Transcript::apply_caught_from`].
    /// Lets callers skip borrowing `Tracked<HashMap<_, Transcript>>` mutably on non-transcript events.
    pub fn may_apply(ty: &str) -> bool {
        ty.starts_with("session.tool.")
            || ty.starts_with("session.compaction.")
            || super::notice::is_notice_event(ty)
            || matches!(
                ty,
                "session.prompted"
                    | "session.user.message"
                    | "session.shell.started"
                    | "session.shell.ended"
                    | "session.step.started"
                    | "session.step.first-token"
                    | "session.step.streamed"
                    | "session.step.ended"
                    | "session.step.failed"
                    | "session.retry.scheduled"
                    | "session.execution.succeeded"
                    | "session.execution.failed"
                    | "session.execution.interrupted"
                    | "session.text.started"
                    | "session.text.delta"
                    | "session.text.ended"
                    | "session.reasoning.started"
                    | "session.reasoning.delta"
                    | "session.reasoning.ended"
                    | "session.revert.committed"
            )
    }

    /// Applies one `/api/event` payload for this session; returns whether anything changed.
    pub fn apply(&mut self, ty: &str, d: &Value, now: i64) -> bool { self.apply_from(ty, d, now).is_some() }

    /// Zero-DOM fast path for `session.tool.progress` carrying a raw JSON object `meta_raw`
    /// (matches [`Self::apply_from`]'s `"session.tool.progress"` arm, including cold-chunk unpack
    /// and the running-only guard).
    pub fn apply_tool_progress_raw(&mut self, sid: &str, mid: &str, id: &str, meta_raw: &str) -> Option<usize> {
        if sid != self.session.as_str() || !meta_raw.trim_start().starts_with('{') {
            return None;
        }
        let unpacked = self.has_cold() && !mid.is_empty() && self.unpack_to_id(mid) > 0;
        let hit = self.assistant_at(mid).and_then(|(msg_at, a)| {
            let updated = a.parts.update_each(|_, p| {
                if let Part::Tool(tool) = p && &*tool.id == id && tool.status == ToolStatus::Running {
                    tool.payload.replace_metadata_raw(&tool.name, meta_raw);
                    return true;
                }
                false
            });
            updated.then_some(msg_at)
        });
        if unpacked { Some(0) } else { hit }
    }

    /// Applies one `/api/event` payload for this session; returns the earliest modified message
    /// index when anything changed (including any prior open/retrying assistant settled by
    /// `session.step.started`).
    pub fn apply_from(&mut self, ty: &str, d: &Value, now: i64) -> Option<usize> {
        if d["sessionID"].as_str() != Some(self.session.as_str()) {
            return None;
        }
        let mid = s(&d["assistantMessageID"]);
        let unpacked = self.has_cold() && !mid.is_empty() && self.unpack_to_id(&mid) > 0;
        let ordinal = d["ordinal"].as_u64().map(|o| o as usize);
        let hit = self.apply_from_hot(ty, d, now, mid, ordinal);
        if unpacked { Some(0) } else { hit }
    }

    fn apply_from_hot(&mut self, ty: &str, d: &Value, now: i64, mid: String, ordinal: Option<usize>) -> Option<usize> {
        match ty {
            "session.prompted" | "session.user.message" => {
                let id = s(&d["messageID"]);
                if id.is_empty() || self.contains_id(&id) { return None; }
                if super::user_files(&id).is_empty() {
                    let mut files = super::parse_user_attachments(&d["files"]);
                    if files.is_empty()
                        && let Some(payload) = super::inbox::inbox_payload(&id)
                    {
                        files = super::parse_user_attachments(&payload["files"]);
                    }
                    if !files.is_empty() {
                        super::set_user_files(&id, files);
                    }
                }
                super::inbox::forget_inbox_payload(&id);
                let at = self.messages.len();
                set_user_created(&id, d["time"]["created"].as_i64().unwrap_or(now));
                let text = s(&d["text"]);
                crate::mention::record(&id, &text, d);
                for prev in self.messages.iter_mut().rev() {
                    if let Message::User { text: prev_text, .. } = prev {
                        prev_text.settle();
                        break;
                    }
                }
                self.messages.push(Message::User { id, text: super::ProseText::live(text) });
                Some(at)
            }
            "session.shell.started" => {
                // `packages/client/src/solid/data.ts:1116-1128`: append composer shell command message.
                let shell = &d["shell"];
                let shell_id = s(&shell["id"]);
                let id = d["eventID"]
                    .as_str()
                    .map(|e| format!("msg_{}", e.strip_prefix("evt_").unwrap_or(e)))
                    .unwrap_or_else(|| {
                        if shell_id.is_empty() { format!("msg_shell_{now}") } else { format!("msg_shell_{shell_id}") }
                    });
                if self.contains_id(&id) { return None; }
                let at = self.messages.len();
                let command = s(&shell["command"]);
                let status = shell["status"].as_str().unwrap_or("running");
                let msg = serde_json::json!({
                    "shellID": shell["id"],
                    "command": command,
                    "status": status,
                    "exit": shell["exit"],
                    "time": { "created": now },
                });
                let failed = status == "timeout" || (status == "exited" && shell["exit"].as_i64().is_some_and(|e| e != 0));
                self.messages.push(Message::Note {
                    text: format!("$ {command}"),
                    failed,
                    step: Box::new(tool::shell_step(&id, &msg)),
                    id,
                });
                Some(at)
            }
            "session.shell.ended" => {
                // `packages/client/src/solid/data.ts:1129-1139`: update matching composer shell message.
                let shell = &d["shell"];
                let shell_id = shell["id"].as_str().filter(|id| !id.is_empty())?;
                let find_shell = |msgs: &[Message]| msgs.iter().enumerate().rev().find_map(|(i, m)| match m {
                    Message::Note { step, .. } if step.parts.iter().any(|p| matches!(p, Part::Tool(t) if t.payload.summary().shell_id() == Some(shell_id))) => Some(i),
                    _ => None,
                });
                let unpacked = find_shell(&self.messages).is_none() && self.has_cold() && self.unpack_all() > 0;
                let Some(at) = find_shell(&self.messages) else { return unpacked.then_some(0); };
                let Message::Note { failed, step, .. } = &mut self.messages[at] else { return unpacked.then_some(0); };
                let status = shell["status"].as_str().unwrap_or("exited");
                *failed = status == "timeout" || (status == "exited" && shell["exit"].as_i64().is_some_and(|e| e != 0));
                step.completed = OptTimestamp::some(now);
                step.parts.update_first(|part| {
                    if let Part::Tool(tool) = part {
                        tool.status = if status == "running" { ToolStatus::Running } else { ToolStatus::Completed };
                        tool.payload.update_metadata(|metadata| {
                            metadata["status"] = status.into();
                            metadata["exit"] = shell["exit"].clone();
                            metadata["truncated"] = d["output"]["truncated"].clone();
                            if let Some(out) = d["output"]["output"].as_str() { metadata["output"] = out.into(); }
                            if status == "timeout" { metadata["timeout"] = true.into(); }
                        });
                    }
                });
                if status != "running" { step.shrink_settled(); }
                Some(if unpacked { 0 } else { at })
            }
            "session.step.started" => {
                // `packages/client/src/solid/data.ts:1152-1172`: use `started` and clear `completed` on retry.
                let started = d["started"].as_i64().unwrap_or(now);
                let (model, agent) = (model_of(&d["model"]), d["agent"].as_str().filter(|a| !a.is_empty()).map(intern_agent));
                match self.assistant_at(&mid) {
                    // A retried step starts again under its own id.
                    Some((at, a)) => {
                        clear_streaming_message(&mid);
                        a.clear_error_state();
                        a.created = started;
                        a.first_token = OptTimestamp::NONE;
                        a.streamed = OptTimestamp::NONE;
                        a.completed = OptTimestamp::NONE;
                        a.model = model.or(a.model.take());
                        a.agent = agent.or(a.agent.take());
                        a.restamp_parts();
                        self.append_proofs.step(AppendEvent::InvalidateMessage { msg_id: &mid });
                        Some(at)
                    }
                    None => {
                        // Settle any orphan open assistant step and clear retry on the latest assistant
                        // (`packages/client/src/solid/data.ts:1163-1167`, `opencode#68113`), tracking
                        // the earliest modified message index so incremental caches invalidate it.
                        let mut low = self.messages.len();
                        if let Some((idx, prev)) = self.last_assistant_mut(|a| a.completed.is_none()) {
                            prev.completed = OptTimestamp::some(now);
                            prev.shrink_settled();
                            clear_streaming_message(&prev.id);
                            low = low.min(idx);
                        }
                        if let Some((idx, latest)) = self.last_assistant_mut(|_| true)
                            && latest.take_retry().is_some()
                        {
                            low = low.min(idx);
                        }
                        self.messages.push(Message::Assistant(Assistant { id: mid, created: started, model, agent, ..Default::default() }));
                        Some(low)
                    }
                }
            }
            "session.step.first-token" => self.with_assistant_mut(&mid, |a| a.first_token = OptTimestamp::some(now)),
            "session.step.streamed" => self.with_assistant_mut(&mid, |a| a.streamed = OptTimestamp::some(now)),
            "session.retry.scheduled" => self.with_assistant_mut(&mid, |a| a.set_retry(Retry::parse(d))),
            "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted" => {
                // The run ends, as the idle message the server records says (a shutdown resumes it).
                let before = self.messages.len();
                clear_streaming_transcript(&self.messages);
                self.append_proofs.step(AppendEvent::ClearAll);
                let ending = !(ty == "session.execution.interrupted" && d["reason"] == "shutdown");
                let mut low = (ending && self.apply_idle(d)).then_some(before);
                if let Some((idx, a)) = self.last_assistant_mut(|_| true) {
                    if ending { a.shrink_settled(); }
                    if a.take_retry().is_some() { low = Some(low.map_or(idx, |l| l.min(idx))); }
                }
                if ending {
                    if let Some(Message::User { text, .. }) = self.messages.iter_mut().rev().find(|m| matches!(m, Message::User { .. })) {
                        text.settle();
                    }
                    shrink_messages_slack(&mut self.messages, 8);
                }
                low
            }
            ty if notice::is_notice_event(ty) => {
                let at = self.messages.len();
                self.apply_notice(ty, d).then_some(at)
            }
            "session.text.started" | "session.reasoning.started" => {
                let (msg_at, a) = self.assistant_at(&mid)?;
                let is_text = ty == "session.text.started";
                let part = new_stream_part(is_text, String::new(), now, OptTimestamp::NONE);
                let at = slot(&a.parts, is_text, ordinal);
                let idx = at.unwrap_or(a.parts.len());
                match at {
                    Some(i) => a.parts.set(i, part),
                    None => a.push_part(part),
                }
                mark_streaming(&mid, is_text, stream_ordinal(&a.parts, is_text, ordinal));
                if is_text && let Some(phase) = super::TextPhase::parse(&d["native"]["phase"]) {
                    a.set_text_phase(idx, phase);
                }
                if let Some(part_gen) = a.part_gen(idx) {
                    self.append_proofs.step(AppendEvent::Start { msg_id: &mid, part_idx: idx, part_gen, len: 0 });
                }
                Some(msg_at)
            }
            "session.text.delta" | "session.reasoning.delta" => {
                let (msg_at, a) = self.assistant_at(&mid)?;
                let delta = d["delta"].as_str().unwrap_or("");
                let want_text = ty == "session.text.delta";
                let ord = stream_ordinal(&a.parts, want_text, ordinal);
                let at = slot(&a.parts, want_text, ordinal).or_else(|| slot(&a.parts, want_text, None));
                if let Some(k) = at {
                    let (before_gen, before_len) = match a.parts.get(k) {
                        Some(Part::Text { text }) => {
                            // A part read mid-stream came back empty and missed earlier deltas; wait
                            // for `session.text.ended`'s full text (`data.ts:1239`, `opencode#68097`).
                            if !is_streaming(&mid, want_text, ord) && text.is_empty() {
                                return None;
                            }
                            (a.part_gen(k), text.len())
                        }
                        Some(Part::Reasoning { text, .. }) => {
                            if !is_streaming(&mid, want_text, ord) && text.is_empty() {
                                return None;
                            }
                            (a.part_gen(k), text.len())
                        }
                        _ => unreachable!(),
                    };
                    a.parts.update(k, |part| match part {
                        Part::Text { text } => text.push_str(delta),
                        Part::Reasoning { text, .. } => text.push_str(delta),
                        Part::Tool(_) => {}
                    });
                    if let Some(after_gen) = a.part_gen(k) {
                        self.append_proofs.step(AppendEvent::Append {
                            msg_id: &mid, part_idx: k, before_gen, before_len, after_gen, after_len: before_len + delta.len(),
                        });
                    }
                } else {
                    if !is_streaming(&mid, want_text, ord) {
                        return None;
                    }
                    let idx = a.parts.len();
                    a.push_part(new_stream_part(want_text, delta.to_owned(), now, OptTimestamp::NONE));
                    if let Some(part_gen) = a.part_gen(idx) {
                        self.append_proofs.step(AppendEvent::Start { msg_id: &mid, part_idx: idx, part_gen, len: delta.len() });
                    }
                }
                Some(msg_at)
            }
            "session.text.ended" | "session.reasoning.ended" => {
                let (msg_at, a) = self.assistant_at(&mid)?;
                let full = d["text"].as_str();
                let want_text = ty == "session.text.ended";
                unmark_streaming(&mid, want_text, stream_ordinal(&a.parts, want_text, ordinal));
                let idx = slot(&a.parts, want_text, ordinal).or_else(|| slot(&a.parts, want_text, None));
                if let Some(k) = idx {
                    let (before_gen, had_full) = (a.part_gen(k), full.is_some());
                    let mut final_len = 0usize;
                    a.parts.update(k, |part| match part {
                        Part::Text { text } => {
                            if let Some(f) = full {
                                text.replace_live(f.to_owned());
                            }
                            text.shrink_live_slack();
                            final_len = text.len();
                        }
                        Part::Reasoning { text, completed, .. } => {
                            if let Some(f) = full {
                                text.set_settled(f);
                            } else {
                                text.settle();
                            }
                            *completed = OptTimestamp::some(now);
                            final_len = text.len();
                        }
                        Part::Tool(_) => {}
                    });
                    if want_text && let Some(phase) = super::TextPhase::parse(&d["native"]["phase"]) {
                        a.set_text_phase(k, phase);
                    }
                    let after_gen = (!had_full).then(|| a.part_gen(k)).flatten();
                    if had_full {
                        self.append_proofs.step(AppendEvent::InvalidatePart { msg_id: &mid, part_idx: k });
                    } else if let Some(after_gen) = after_gen {
                        self.append_proofs.step(AppendEvent::NoopGenBump { msg_id: &mid, part_idx: k, before_gen, after_gen, len: final_len });
                    }
                } else {
                    let f = full?;
                    let idx = a.parts.len();
                    let part = if want_text {
                        Part::Text { text: super::ProseText::live(f.to_owned()) }
                    } else {
                        Part::Reasoning {
                            text: super::ReasoningText::settled(f),
                            started: now,
                            completed: OptTimestamp::some(now),
                        }
                    };
                    a.push_part(part);
                    if want_text && let Some(phase) = super::TextPhase::parse(&d["native"]["phase"]) {
                        a.set_text_phase(idx, phase);
                    }
                    self.append_proofs.step(AppendEvent::InvalidatePart { msg_id: &mid, part_idx: idx });
                }
                Some(msg_at)
            }
            "session.tool.input.started" | "session.tool.called" => self.with_assistant_mut(&mid, |a| {
                let id = d["id"].as_str().unwrap_or("");
                let called = ty == "session.tool.called";
                match a.parts.iter().position(|p| matches!(p, Part::Tool(t) if &*t.id == id)) {
                    Some(pi) if called => {
                        a.parts.update(pi, |part| {
                            if let Part::Tool(tool) = part {
                                tool.status = ToolStatus::Running;
                                // `packages/client/src/solid/data.ts:1254-1261`: record when the tool began running.
                                tool.payload.set_called(&tool.name, &d["input"], now);
                            }
                        });
                    }
                    Some(_) => {}
                    None => {
                        let name = d["name"].as_str().unwrap_or("");
                        let payload = ToolPayload::from_values(name, &d["input"], &Value::Null, None, None, called.then_some(now));
                        a.push_part(Part::tool(
                            id, name, if called { ToolStatus::Running } else { ToolStatus::Pending }, Vec::new(), payload,
                        ));
                    }
                }
            }),
            "session.tool.progress" => {
                let (msg_at, a) = self.assistant_at(&mid)?;
                let id = d["id"].as_str().unwrap_or("");
                let hit = a.parts.update_each(|_, p| {
                    // Progress counts only while the call runs, as the official reducer takes it:
                    // a late report never rewrites a finished call (a completed script reading
                    // as backgrounded).
                    if let Part::Tool(tool) = p
                        && &*tool.id == id
                        && tool.status == ToolStatus::Running
                        && d["metadata"].is_object()
                    {
                        tool.payload.replace_metadata(&tool.name, &d["metadata"]);
                        return true;
                    }
                    false
                });
                hit.then_some(msg_at)
            }
            "session.tool.success" | "session.tool.failed" => self.with_assistant_mut(&mid, |a| {
                let id = d["id"].as_str().unwrap_or("");
                let ok = ty == "session.tool.success";
                a.parts.update_each(|_, p| {
                    if let Part::Tool(tool) = p && &*tool.id == id {
                        tool.status = if ok { ToolStatus::Completed } else { ToolStatus::Error };
                        tool.payload.finish_call(
                            &tool.name,
                            d["metadata"].is_object().then_some(&d["metadata"]),
                            (!ok).then_some(&d["error"]),
                            &d["content"],
                        );
                        let got = parse_attachments(&d["content"]);
                        if !got.is_empty() { tool.set_files(got); }
                        return true;
                    }
                    false
                });
            }),
            "session.step.ended" | "session.step.failed" => self.with_assistant_mut(&mid, |a| {
                clear_streaming_message(&mid);
                a.completed = OptTimestamp::some(d["eventCreated"].as_i64().unwrap_or(now));
                a.cost = d["cost"].as_f64().unwrap_or(a.cost);
                if d["tokens"].is_object() { a.set_tokens(Some(Tokens::parse(&d["tokens"]))); }
                a.set_retry(None);
                if d["files"].is_array() { a.set_changed(strings(&d["files"])); }
                if ty == "session.step.failed" {
                    a.set_error(Some(d["error"]["message"].as_str().unwrap_or("The step failed").to_owned()));
                    a.set_failure(StepError::parse(&d["error"]));
                }
                a.shrink_settled();
            }),
            "session.compaction.started" | "session.compaction.delta" | "session.compaction.ended" | "session.compaction.failed" => {
                let (skip, unpacked) = if self.has_cold() { self.prepare_compaction_event(ty, d) } else { (false, false) };
                if skip { return None; }
                (compaction::apply(&mut self.messages, ty, d, now) || unpacked).then_some(0)
            }
            "session.revert.committed" => {
                let Some(to) = d["to"].as_str() else { return None };
                let unpacked = self.has_cold() && !self.messages.iter().any(|m| m.id() == to) && self.unpack_all() > 0;
                // Message IDs do not sort in transcript order, so cut only at the boundary itself;
                // an unloaded boundary is replaced on the next head read (`opencode#68219`).
                let Some(at) = self.messages.iter().position(|m| m.id() == to) else {
                    return unpacked.then_some(0);
                };
                clear_streaming_transcript(&self.messages[at..]);
                self.append_proofs.step(AppendEvent::InvalidateMessages(&self.messages[at..]));
                self.messages.truncate(at);
                shrink_messages_slack(&mut self.messages, 8);
                Some(0)
            }
            _ => None,
        }
    }
}

fn new_stream_part(is_text: bool, text: String, started: i64, completed: OptTimestamp) -> Part {
    if is_text {
        let text = if completed.is_some() {
            super::ProseText::settled(&text)
        } else {
            super::ProseText::live(text)
        };
        Part::Text { text }
    } else {
        let text = if completed.is_some() {
            super::ReasoningText::settled(&text)
        } else {
            super::ReasoningText::live(text)
        };
        Part::Reasoning { text, started, completed }
    }
}

/// Where a step's text or reasoning part with `ordinal` sits in its mixed `parts`. The server
/// counts each kind on its own (a step's first thought and first answer are both 0), so it's
/// the ordinal-th part of that kind. Without an ordinal, the last part if it's that kind.
fn slot(parts: &[Part], text: bool, ordinal: Option<usize>) -> Option<usize> {
    let kind = |p: &Part| if text { matches!(p, Part::Text { .. }) } else { matches!(p, Part::Reasoning { .. }) };
    match ordinal {
        Some(o) => parts.iter().enumerate().filter(|(_, p)| kind(p)).nth(o).map(|(i, _)| i),
        None => parts.last().filter(|p| kind(p)).map(|_| parts.len() - 1),
    }
}

fn all_unique_non_empty(messages: &[Message]) -> bool {
    if messages.len() <= 32 {
        return messages.iter().enumerate().all(|(i, m)| !m.id().is_empty() && messages[..i].iter().all(|o| o.id() != m.id()));
    }
    let mut seen = HashSet::with_capacity(messages.len());
    messages.iter().all(|m| !m.id().is_empty() && seen.insert(m.id()))
}

fn find_message_index(messages: &[Message], index_map: &mut Option<HashMap<String, usize>>, id: &str, after: Option<usize>) -> Option<usize> {
    if let Some(next) = after.map(|a| a + 1) && messages.get(next).is_some_and(|o| o.id() == id) { return Some(next); }
    if let Some(map) = index_map.as_ref() { return map.get(id).copied(); }
    let tail_start = messages.len().saturating_sub(64);
    if let Some(off) = messages[tail_start..].iter().position(|o| o.id() == id) { return Some(tail_start + off); }
    if tail_start == 0 { return None; }
    let mut map = HashMap::with_capacity(messages.len());
    for (i, m) in messages.iter().enumerate() { map.entry(m.id().to_owned()).or_insert(i); }
    let found = map.get(id).copied();
    *index_map = Some(map);
    found
}

fn restamp_message(m: &mut Message) {
    match m {
        Message::Assistant(a) => a.restamp_parts(),
        Message::Note { step, .. } => step.restamp_parts(),
        _ => {}
    }
}
