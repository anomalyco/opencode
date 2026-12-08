//! Live session transcript state, page merging, gap barrier, and `/api/event` application.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock, PoisonError};

use serde_json::Value;

use super::{
    Assistant, Compaction, CompactionStatus, Message, Part, Retry, StepError, Tokens, ToolPayload, ToolStatus,
    compaction, model_of, notice, parse_attachments, s, set_user_created, strings, tool,
};

/// In a dropped stream's gapped steps (`Transcript::apply_caught`): a step not known yet when it
/// dropped is gapped too, until the page read after it lands.
pub const UNSEEN: &str = "\u{0}unseen";

/// One open transcript, kept current from events.
#[derive(Clone, Debug, Default)]
pub struct Transcript {
    pub session: String,
    pub messages: Vec<Message>,
    /// Explicit packing state for older off-viewport messages (`Hot` or `Tiered` cold chunks).
    pub cold: super::Packing,
}

impl Transcript {
    fn assistant_at(&mut self, id: &str) -> Option<(usize, &mut Assistant)> {
        self.messages.iter_mut().enumerate().rev().find_map(|(i, m)| match m {
            Message::Assistant(a) if a.id == id => Some((i, a)),
            _ => None,
        })
    }

    /// The assistant step still producing output, if any.
    pub fn busy(&self) -> bool {
        // A notice (a model switched with the prompt) doesn't end the turn it lands in.
        let last = self.messages.iter().rev().find(|m| !matches!(m, Message::Notice(_)));
        matches!(last, Some(Message::Assistant(a)) if a.completed.is_none() && a.error.is_none())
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
            Message::Assistant(a) if a.completed.is_none() && a.error.is_none() => Some(a.id.clone()),
            _ => None,
        }).chain(std::iter::once(UNSEEN.to_owned())).collect()
    }

    /// [`Transcript::apply`] after the stream dropped while the steps in `gapped` were open (the
    /// catching-up barrier). OpenCode's deltas carry no offset, so one heard after the gap
    /// can't be told apart from one the gap swallowed: a gapped step's deltas are held back, and
    /// its text grows again only from whole text (`*.ended`, a page read). What it shows stays a
    /// prefix of what it ends as: nothing lost into the middle, nothing said twice. Returns
    /// whether it changed, and whether the step ended without its whole text (its page should be
    /// read again).
    pub fn apply_caught(&mut self, ty: &str, d: &Value, now: i64, gapped: &mut HashSet<String>) -> (bool, bool) {
        let (from, reread) = self.apply_caught_from(ty, d, now, gapped);
        (from.is_some(), reread)
    }

    /// Like [`Self::apply_caught`], returning the earliest modified message index when changed.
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
            let open = new.completed.is_none() && new.error.is_none();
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

    pub fn merge(&mut self, fresh: Vec<Message>) {
        self.merge_from(fresh);
    }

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
                    let both_open = old.completed.is_none() && old.error.is_none() && new.error.is_none();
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
                                if let Some(Part::Text { text: o }) = shown && o.starts_with(f.as_str()) {
                                    if both_open { keep_streaming.push((true, ord)); }
                                    if o.len() > f.len() { *f = o.clone(); return true; }
                                }
                                false
                            }
                            Part::Reasoning { text: f, completed: f_done, .. } => {
                                let ord = reasoning_ord;
                                reasoning_ord += 1;
                                if let Some(Part::Reasoning { text: o, completed: o_done, .. }) = shown && o.starts_with(f.as_str()) {
                                    if both_open && f_done.is_none() && o_done.is_none() { keep_streaming.push((false, ord)); }
                                    if o.len() > f.len() { *f = o.clone(); return true; }
                                }
                                false
                            }
                            Part::Tool { .. } => false,
                        }
                    });
                    for &(idx, phase) in &old.text_phases {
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
                restamp_message(&mut m);
                *slot = m;
                changed = changed.min(index);
            } else {
                if is_assistant { clear_streaming_message(m.id()); }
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
        if self.messages.capacity() > self.messages.len().saturating_add(32) {
            self.messages.shrink_to_fit();
        }
        changed
    }

    /// How many messages show under a staged revert at `boundary`: those before it (ids sort by time).
    pub fn visible_len(&self, boundary: Option<&str>) -> usize {
        boundary.map_or(self.messages.len(), |b| self.messages.partition_point(|m| m.id() < b))
    }

    /// Whether event `ty` is handled by [`Transcript::apply`] / [`Transcript::apply_caught`].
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
    pub fn apply(&mut self, ty: &str, d: &Value, now: i64) -> bool {
        self.apply_from(ty, d, now).is_some()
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
                super::inbox::forget_inbox_payload(&id);
                let at = self.messages.len();
                set_user_created(&id, d["time"]["created"].as_i64().unwrap_or(now));
                let text = s(&d["text"]);
                crate::mention::record(&id, &text, d);
                self.messages.push(Message::User { id, text });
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
                    Message::Note { step, .. } if step.parts.iter().any(|p| matches!(p, Part::Tool { payload, .. } if payload.summary().shell_id.as_deref() == Some(shell_id))) => Some(i),
                    _ => None,
                });
                let unpacked = find_shell(&self.messages).is_none() && self.has_cold() && self.unpack_all() > 0;
                let Some(at) = find_shell(&self.messages) else { return unpacked.then_some(0); };
                let Message::Note { failed, step, .. } = &mut self.messages[at] else { return unpacked.then_some(0); };
                let status = shell["status"].as_str().unwrap_or("exited");
                *failed = status == "timeout" || (status == "exited" && shell["exit"].as_i64().is_some_and(|e| e != 0));
                step.completed = Some(now);
                step.parts.update_first(|part| {
                    if let Part::Tool { status: tool_status, payload, .. } = part {
                        *tool_status = if status == "running" { ToolStatus::Running } else { ToolStatus::Completed };
                        payload.update_metadata(|metadata| {
                            metadata["status"] = status.into();
                            metadata["exit"] = shell["exit"].clone();
                            metadata["truncated"] = d["output"]["truncated"].clone();
                            if let Some(out) = d["output"]["output"].as_str() {
                                metadata["output"] = out.into();
                            }
                            if status == "timeout" {
                                metadata["timeout"] = true.into();
                            }
                        });
                    }
                });
                Some(if unpacked { 0 } else { at })
            }
            "session.step.started" => {
                // `packages/client/src/solid/data.ts:1152-1172`: use `started` and clear `completed` on retry.
                let started = d["started"].as_i64().unwrap_or(now);
                let (model, agent) = (model_of(&d["model"]), d["agent"].as_str().filter(|a| !a.is_empty()).map(str::to_owned));
                match self.assistant_at(&mid) {
                    // A retried step starts again under its own id.
                    Some((at, a)) => {
                        clear_streaming_message(&mid);
                        a.retry = None;
                        a.error = None;
                        a.failure = None;
                        a.created = started;
                        a.first_token = None;
                        a.streamed = None;
                        a.completed = None;
                        a.model = model.or(a.model.take());
                        a.agent = agent.or(a.agent.take());
                        a.restamp_parts();
                        Some(at)
                    }
                    None => {
                        // Settle any orphan open assistant step and clear retry on the latest assistant
                        // (`packages/client/src/solid/data.ts:1163-1167`, `opencode#68113`), tracking
                        // the earliest modified message index so incremental caches invalidate it.
                        let mut low = self.messages.len();
                        if let Some((idx, Message::Assistant(prev))) = self
                            .messages
                            .iter_mut()
                            .enumerate()
                            .rev()
                            .find(|(_, m)| matches!(m, Message::Assistant(a) if a.completed.is_none()))
                        {
                            prev.completed = Some(now);
                            prev.shrink_settled();
                            clear_streaming_message(&prev.id);
                            low = low.min(idx);
                        }
                        if let Some((idx, Message::Assistant(latest))) = self
                            .messages
                            .iter_mut()
                            .enumerate()
                            .rev()
                            .find(|(_, m)| matches!(m, Message::Assistant(_)))
                            && latest.retry.take().is_some()
                        {
                            low = low.min(idx);
                        }
                        self.messages.push(Message::Assistant(Assistant { id: mid, created: started, model, agent, ..Default::default() }));
                        Some(low)
                    }
                }
            }
            "session.step.first-token" => {
                let (at, a) = self.assistant_at(&mid)?;
                a.first_token = Some(now);
                Some(at)
            }
            "session.step.streamed" => {
                let (at, a) = self.assistant_at(&mid)?;
                a.streamed = Some(now);
                Some(at)
            }
            "session.retry.scheduled" => {
                let (at, a) = self.assistant_at(&mid)?;
                a.retry = Retry::parse(d);
                Some(at)
            }
            "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted" => {
                // The run ends, as the idle message the server records says (a shutdown resumes it).
                let before = self.messages.len();
                let ending = !(ty == "session.execution.interrupted" && d["reason"] == "shutdown");
                if ending {
                    clear_streaming_transcript(&self.messages);
                }
                let idle = ending && self.apply_idle(d);
                let mut low = idle.then_some(before);
                if let Some((idx, Message::Assistant(a))) = self
                    .messages
                    .iter_mut()
                    .enumerate()
                    .rev()
                    .find(|(_, m)| matches!(m, Message::Assistant(_)))
                {
                    if ending { a.shrink_settled(); }
                    if a.retry.take().is_some() { low = Some(low.map_or(idx, |l| l.min(idx))); }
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
                let part = if is_text {
                    Part::Text { text: String::new() }
                } else {
                    Part::Reasoning { text: String::new(), started: now, completed: None }
                };
                let at = slot(&a.parts, is_text, ordinal);
                let idx = at.unwrap_or(a.parts.len());
                match at {
                    Some(i) => a.parts.set(i, part),
                    None => a.push_part(part),
                }
                let ord = stream_ordinal(&a.parts, is_text, ordinal);
                mark_streaming(&mid, is_text, ord);
                if is_text && let Some(phase) = super::TextPhase::parse(&d["native"]["phase"]) {
                    a.set_text_phase(idx, phase);
                }
                Some(msg_at)
            }
            "session.text.delta" | "session.reasoning.delta" => {
                let (msg_at, a) = self.assistant_at(&mid)?;
                let delta = d["delta"].as_str().unwrap_or("");
                let want_text = ty == "session.text.delta";
                let ord = stream_ordinal(&a.parts, want_text, ordinal);
                let at = slot(&a.parts, want_text, ordinal).or_else(|| slot(&a.parts, want_text, None));
                match at.and_then(|k| a.parts.get(k).map(|p| (k, p))) {
                    Some((k, Part::Text { text })) => {
                        // A part read mid-stream came back empty and missed earlier deltas; wait
                        // for `session.text.ended`'s full text (`data.ts:1239`, `opencode#68097`).
                        if !is_streaming(&mid, want_text, ord) && text.is_empty() {
                            return None;
                        }
                        a.parts.update(k, |part| {
                            if let Part::Text { text } = part {
                                text.push_str(delta);
                            }
                        });
                    }
                    Some((k, Part::Reasoning { text, .. })) => {
                        if !is_streaming(&mid, want_text, ord) && text.is_empty() {
                            return None;
                        }
                        a.parts.update(k, |part| {
                            if let Part::Reasoning { text, .. } = part {
                                text.push_str(delta);
                            }
                        });
                    }
                    _ => {
                        if !is_streaming(&mid, want_text, ord) {
                            return None;
                        }
                        let part = if want_text {
                            Part::Text { text: delta.to_owned() }
                        } else {
                            Part::Reasoning { text: delta.to_owned(), started: now, completed: None }
                        };
                        a.push_part(part);
                    }
                }
                Some(msg_at)
            }
            "session.text.ended" | "session.reasoning.ended" => {
                let (msg_at, a) = self.assistant_at(&mid)?;
                let full = d["text"].as_str().map(str::to_owned);
                let want_text = ty == "session.text.ended";
                let ord = stream_ordinal(&a.parts, want_text, ordinal);
                unmark_streaming(&mid, want_text, ord);
                let idx = slot(&a.parts, want_text, ordinal).or_else(|| slot(&a.parts, want_text, None));
                match idx.and_then(|k| a.parts.get(k).map(|p| (k, p))) {
                    Some((k, Part::Text { .. })) => {
                        a.parts.update(k, |part| if let Part::Text { text } = part {
                            if let Some(f) = full { *text = f; } else { super::shrink_string_slack(text); }
                        });
                        if let Some(phase) = super::TextPhase::parse(&d["native"]["phase"]) {
                            a.set_text_phase(k, phase);
                        }
                    }
                    Some((k, Part::Reasoning { .. })) => {
                        a.parts.update(k, |part| if let Part::Reasoning { text, completed, .. } = part {
                            if let Some(f) = full { *text = f; } else { super::shrink_string_slack(text); }
                            *completed = Some(now);
                        });
                    }
                    _ => {
                        let f = full?;
                        let idx = a.parts.len();
                        let part = if want_text {
                            Part::Text { text: f }
                        } else {
                            Part::Reasoning { text: f, started: now, completed: Some(now) }
                        };
                        a.push_part(part);
                        if want_text && let Some(phase) = super::TextPhase::parse(&d["native"]["phase"]) {
                            a.set_text_phase(idx, phase);
                        }
                    }
                }
                Some(msg_at)
            }
            "session.tool.input.started" | "session.tool.called" => {
                let (msg_at, a) = self.assistant_at(&mid)?;
                let id = s(&d["id"]);
                let found_idx = a.parts.iter().position(|p| matches!(p, Part::Tool { id: tid, .. } if *tid == id));
                match found_idx {
                    Some(pi) => {
                        if ty == "session.tool.called" {
                            a.parts.update(pi, |part| {
                                if let Part::Tool { name, status, title, payload, .. } = part {
                                    *status = ToolStatus::Running;
                                    // `packages/client/src/solid/data.ts:1254-1261`: record when the tool began running.
                                    *title = payload.set_called(name, &d["input"], now);
                                }
                            });
                        }
                    }
                    None => {
                        let name = s(&d["name"]);
                        let ran = (ty == "session.tool.called").then_some(now);
                        let (title, payload) = ToolPayload::from_values(&name, &d["input"], &Value::Null, None, None, ran);
                        a.push_part(Part::Tool {
                            id,
                            title,
                            name,
                            status: if ty == "session.tool.called" { ToolStatus::Running } else { ToolStatus::Pending },
                            files: Vec::new(),
                            payload,
                        });
                    }
                }
                Some(msg_at)
            }
            "session.tool.progress" => {
                let (msg_at, a) = self.assistant_at(&mid)?;
                let id = s(&d["id"]);
                let hit = a.parts.update_each(|_, p| {
                    // Progress counts only while the call runs, as the official reducer takes it:
                    // a late report never rewrites a finished call (a completed script reading
                    // as backgrounded).
                    if let Part::Tool { id: tid, payload, status, .. } = p
                        && *tid == id
                        && *status == ToolStatus::Running
                        && d["metadata"].is_object()
                    {
                        payload.replace_metadata(&d["metadata"]);
                        return true;
                    }
                    false
                });
                hit.then_some(msg_at)
            }
            "session.tool.success" | "session.tool.failed" => {
                let (msg_at, a) = self.assistant_at(&mid)?;
                let id = s(&d["id"]);
                a.parts.update_each(|_, p| {
                    if let Part::Tool { id: tid, status, files, payload, .. } = p
                        && *tid == id
                    {
                        *status = if ty == "session.tool.success" { ToolStatus::Completed } else { ToolStatus::Error };
                        payload.finish_call(
                            d["metadata"].is_object().then_some(&d["metadata"]),
                            (ty == "session.tool.failed").then_some(&d["error"]),
                            &d["content"],
                        );
                        let got = parse_attachments(&d["content"]);
                        if !got.is_empty() {
                            *files = got;
                        }
                        return true;
                    }
                    false
                });
                Some(msg_at)
            }
            "session.step.ended" | "session.step.failed" => {
                let (msg_at, a) = self.assistant_at(&mid)?;
                clear_streaming_message(&mid);
                a.completed = Some(now);
                a.cost = d["cost"].as_f64().unwrap_or(a.cost);
                if d["tokens"].is_object() {
                    a.tokens = Some(Tokens::parse(&d["tokens"]));
                }
                a.retry = None;
                if d["files"].is_array() {
                    a.changed = strings(&d["files"]);
                }
                if ty == "session.step.failed" {
                    a.error = Some(d["error"]["message"].as_str().unwrap_or("The step failed").to_owned());
                    a.failure = StepError::parse(&d["error"]);
                }
                a.shrink_settled();
                Some(msg_at)
            }
            "session.compaction.started" | "session.compaction.delta" | "session.compaction.ended" | "session.compaction.failed" => {
                let (skip, unpacked) = if self.has_cold() { self.prepare_compaction_event(ty, d) } else { (false, false) };
                if skip { return None; }
                (compaction::apply(&mut self.messages, ty, d, now) || unpacked).then_some(0)
            }
            "session.revert.committed" => {
                let to = d["to"].as_str();
                let unpacked = self.has_cold() && to.is_some_and(|b| self.messages.first().is_none_or(|f| b <= f.id())) && self.unpack_all() > 0;
                let at = self.visible_len(to);
                if at == self.messages.len() { return unpacked.then_some(0); }
                clear_streaming_transcript(&self.messages[at..]);
                self.messages.truncate(at);
                if self.messages.capacity() > self.messages.len().saturating_add(32) { self.messages.shrink_to_fit(); }
                Some(0)
            }
            _ => None,
        }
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

fn message_eq(a: &Message, b: &Message) -> bool {
    match (a, b) {
        (Message::User { id: ai, text: at }, Message::User { id: bi, text: bt }) => ai == bi && at == bt,
        (Message::Assistant(a), Message::Assistant(b)) => assistant_eq(a, b),
        (Message::Note { id: ai, text: at, failed: af, step: as_ }, Message::Note { id: bi, text: bt, failed: bf, step: bs }) => {
            ai == bi && at == bt && af == bf && assistant_eq(as_, bs)
        }
        (
            Message::Compaction(Compaction { id: ai, status: ast, manual: am, summary: asu, tokens: at, native: an, error: ae, created: ac }),
            Message::Compaction(Compaction { id: bi, status: bst, manual: bm, summary: bsu, tokens: bt, native: bn, error: be, created: bc }),
        ) => ai == bi && ast == bst && am == bm && asu == bsu && at == bt && an == bn && ae == be && ac == bc,
        (Message::Notice(a), Message::Notice(b)) => a == b,
        _ => false,
    }
}

fn assistant_eq(a: &Assistant, b: &Assistant) -> bool {
    let Assistant { id: ai, completed: ac, parts: ap, text_phases: atp, cost: aco, tokens: at, error: ae, failure: af, retry: ar, created: acr, first_token: aft, streamed: as_, model: am, agent: aag, changed: ach } = a;
    let Assistant { id: bi, completed: bc, parts: bp, text_phases: btp, cost: bco, tokens: bt, error: be, failure: bf, retry: br, created: bcr, first_token: bft, streamed: bs, model: bm, agent: bag, changed: bch } = b;
    ai == bi && ac == bc && acr == bcr && aft == bft && as_ == bs && aco.to_bits() == bco.to_bits()
        && atp == btp && at == bt && ae == be && af == bf && ar == br && am == bm && aag == bag && ach == bch
        && ap.len() == bp.len() && ap.iter().zip(bp.iter()).all(|(x, y)| part_eq(x, y))
}

fn part_eq(a: &Part, b: &Part) -> bool {
    match (a, b) {
        (Part::Text { text: x }, Part::Text { text: y }) => x == y,
        (Part::Reasoning { text: xt, started: xs, completed: xc }, Part::Reasoning { text: yt, started: ys, completed: yc }) => xt == yt && xs == ys && xc == yc,
        (Part::Tool { id: xi, name: xn, status: xs, title: xt, files: xf, payload: xp }, Part::Tool { id: yi, name: yn, status: ys, title: yt, files: yf, payload: yp }) => {
            xi == yi && xn == yn && xs == ys && xt == yt && xf == yf && xp == yp
        }
        _ => false,
    }
}

fn restamp_message(m: &mut Message) {
    match m {
        Message::Assistant(a) => a.restamp_parts(),
        Message::Note { step, .. } => step.restamp_parts(),
        _ => {}
    }
}

/// Text and reasoning parts whose `session.{text,reasoning}.started` this client saw
/// (`packages/client/src/solid/data.ts:616-624`, `opencode#68097`).
fn streaming_parts() -> &'static Mutex<HashSet<(String, bool, usize)>> {
    static PARTS: OnceLock<Mutex<HashSet<(String, bool, usize)>>> = OnceLock::new();
    PARTS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn stream_ordinal(parts: &[Part], is_text: bool, ordinal: Option<usize>) -> usize {
    ordinal.unwrap_or_else(|| {
        let kind = |p: &Part| if is_text { matches!(p, Part::Text { .. }) } else { matches!(p, Part::Reasoning { .. }) };
        parts.iter().filter(|p| kind(p)).count().saturating_sub(1)
    })
}

fn mark_streaming(mid: &str, is_text: bool, ordinal: usize) {
    let mut set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    if set.len() >= 4096 {
        set.clear();
    }
    set.insert((mid.to_owned(), is_text, ordinal));
}

fn is_streaming(mid: &str, is_text: bool, ordinal: usize) -> bool {
    let set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    !set.is_empty() && set.iter().any(|(m, t, o)| *t == is_text && *o == ordinal && m == mid)
}

fn unmark_streaming(mid: &str, is_text: bool, ordinal: usize) {
    let mut set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    if !set.is_empty() {
        set.retain(|(m, t, o)| !(*t == is_text && *o == ordinal && m == mid));
    }
}

fn clear_streaming_message(id: &str) {
    retain_streaming_parts(id, &[]);
}

fn retain_streaming_parts(id: &str, keep: &[(bool, usize)]) {
    let mut set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    if set.is_empty() {
        return;
    }
    set.retain(|(mid, is_text, ord)| mid != id || keep.contains(&(*is_text, *ord)));
}

fn clear_streaming_messages(ids: &HashSet<String>) {
    if ids.is_empty() {
        return;
    }
    let mut set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    if set.is_empty() {
        return;
    }
    set.retain(|(mid, _, _)| !ids.contains(mid));
}

fn clear_streaming_transcript(messages: &[Message]) {
    let mut set = streaming_parts().lock().unwrap_or_else(PoisonError::into_inner);
    if set.is_empty() { return; }
    set.retain(|(mid, _, _)| !messages.iter().rev().any(|m| matches!(m, Message::Assistant(a) if a.id == *mid)));
    if set.is_empty() && set.capacity() > 64 { set.shrink_to_fit(); }
}
