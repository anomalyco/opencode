//! Live session transcript state, page merging, gap barrier, and `/api/event` application.

mod append_proof;
mod delta_events;
mod eq;
pub(super) mod order;
mod retained;
mod streaming;
mod tool_events;
pub(crate) use self::streaming::store_bytes as streaming_store_bytes;

pub use self::append_proof::TextAppendProof;
pub use self::order::message_created;
pub(super) use self::append_proof::{AppendEvent, TextAppendTracker};
pub(super) use self::retained::shrink_messages_slack;

use std::collections::{BTreeSet, HashSet};

use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

use self::streaming::{
    clear_streaming_message, clear_streaming_messages, clear_streaming_transcript,
    retain_streaming_parts,
};

use self::eq::message_eq;
use self::order::{all_unique_non_empty, merge_open_assistant_parts, restamp_message};
use super::{
    Assistant, CompactionStatus, Message, OptTimestamp, Part, Retry, StepError, Tokens, ToolStatus,
    compaction, intern_agent, model_of, notice, s, set_user_agent, set_user_created, strings, tool,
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
    /// Monotonic structural revision bumped on creation, page merge/replace, cold pack/unpack, and message list mutations.
    pub(super) structural_rev: u64,
    /// Incremental `O(1)` / `O(log T)` index sidecar (auto-resyncs on external direct `messages` edits).
    pub(super) index: super::turn::IndexCell,
}

static NEXT_TRANSCRIPT_REV: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[inline]
pub(super) fn next_transcript_rev() -> u64 {
    NEXT_TRANSCRIPT_REV.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Transcript {
    /// Structural revision of this transcript's message list (`0` is never returned).
    #[inline]
    pub fn structural_rev(&self) -> u64 { self.structural_rev }

    /// Advances [`Self::structural_rev`] and invalidates the incremental index after direct
    /// external in-place mutations to `self.messages`.
    #[inline]
    pub fn bump_structural_rev(&mut self) {
        self.structural_rev = next_transcript_rev();
        self.index.get_mut().invalidate();
    }

    #[inline]
    pub(super) fn advance_structural_rev(&mut self) {
        self.structural_rev = next_transcript_rev();
    }

    /// Verified append-only lineage proof for `Part::Text` at `(message, part)`.
    pub fn text_append_proof(&self, message: usize, part: usize) -> Option<TextAppendProof> {
        self.text_append_lineage(message, part).map(|(proof, _)| proof)
    }

    /// Verified append proof and the byte length *before* this epoch. Unlike
    /// `prev_len`, that boundary survives several appends between paints.
    pub fn text_append_lineage(&self, message: usize, part: usize) -> Option<(TextAppendProof, usize)> {
        let Message::Assistant(a) = self.messages.get(message)? else { return None };
        let Some(Part::Text { text }) = a.parts.get(part) else { return None };
        let part_gen = a.part_gen(part)?;
        self.append_proofs.proof_for(&a.id, part, part_gen, text.len())
    }

    /// Verified append-only lineage proof for `Part::Reasoning` at `(message, part)`.
    pub fn reasoning_append_proof(&self, message: usize, part: usize) -> Option<TextAppendProof> {
        self.reasoning_append_lineage(message, part).map(|(proof, _)| proof)
    }

    /// Verified append proof and the byte length *before* this epoch for `Part::Reasoning`.
    /// Unlike `prev_len`, that boundary survives several appends between paints.
    pub fn reasoning_append_lineage(&self, message: usize, part: usize) -> Option<(TextAppendProof, usize)> {
        let Message::Assistant(a) = self.messages.get(message)? else { return None };
        let Some(Part::Reasoning { text, .. }) = a.parts.get(part) else { return None };
        let part_gen = a.part_gen(part)?;
        self.append_proofs.proof_for(&a.id, part, part_gen, text.len())
    }

    /// Owned heap bytes retained by the per-transcript streaming append-proof sidecar (including the final delivery).
    pub fn append_proof_bytes(&self) -> usize { self.append_proofs.heap_bytes() }

    fn last_assistant_mut(&mut self) -> Option<(usize, &mut Assistant)> {
        self.messages.iter_mut().enumerate().rev().find_map(|(i, m)| match m {
            Message::Assistant(a) => Some((i, a)),
            _ => None,
        })
    }

    #[inline(never)]
    fn assistant_at(&mut self, id: &str) -> Option<(usize, &mut Assistant)> {
        let idx = self
            .hot_index_of(id)
            .filter(|&i| matches!(self.messages.get(i), Some(Message::Assistant(a)) if a.id == id))
            .or_else(|| {
                self.messages.iter().enumerate().rev().find_map(|(i, m)| match m {
                    Message::Assistant(a) if a.id == id => Some(i),
                    _ => None,
                })
            })?;
        match self.messages.get_mut(idx) {
            Some(Message::Assistant(a)) => Some((idx, a)),
            _ => None,
        }
    }

    #[inline]
    fn with_assistant_mut(&mut self, id: &str, f: impl FnOnce(&mut Assistant)) -> Option<usize> {
        let (at, a) = self.assistant_at(id)?;
        f(a);
        self.index.get_mut().on_meta_only(true, &self.messages, self.structural_rev);
        Some(at)
    }

    /// The assistant step still producing output, if any.
    pub fn busy(&self) -> bool {
        // A notice (a model switched with the prompt) doesn't end the turn it lands in.
        let last = self.messages.iter().rev().find(|m| !matches!(m, Message::Notice(_)));
        matches!(last, Some(Message::Assistant(a)) if a.completed.is_none() && !a.has_error())
            || matches!(last, Some(Message::User { .. }))
    }

    /// The latest assistant step while it's unfinished: the reply whose calls are running.
    pub fn open_reply(&self) -> Option<&Assistant> {
        self.messages.iter().rev().find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        }).filter(|a| a.completed.is_none())
    }

    /// What a stream that drops now leaves mid-text: the assistant steps still open, and
    /// ([`UNSEEN`]) any step the drop hides the start of, until the next page read says.
    pub fn open_steps(&self) -> HashSet<String> {
        self.index.with_synced(&self.messages, self.structural_rev, |idx| {
            let mut out = HashSet::with_capacity(idx.open_step_count() + 1);
            for &mi in idx.incomplete_steps() {
                if let Some(Message::Assistant(a)) = self.messages.get(mi)
                    && a.completed.is_none()
                    && !a.has_error()
                {
                    out.insert(a.id.clone());
                }
            }
            out.insert(UNSEEN.to_owned());
            out
        })
    }

    /// [`Transcript::apply_from`] after the stream dropped while the steps in `gapped` were open
    /// (the catching-up barrier). OpenCode's deltas carry no offset, so one heard after the gap
    /// can't be told apart from one the gap swallowed: a gapped step's deltas are held back, and
    /// its text grows again only from whole text (`*.ended`, a page read). What it shows stays a
    /// prefix of what it ends as: nothing lost into the middle, nothing said twice. Returns the
    /// earliest modified message index when changed, and whether the step ended without its whole
    /// text (its page should be read again).
    pub fn apply_caught_from(&mut self, ty: &str, d: &Value, now: i64, gapped: &mut HashSet<String>) -> (Option<usize>, bool) {
        let mid = d["assistantMessageID"].as_str().unwrap_or("");
        // A step heard of only after the drop, mid-text, may have started in the gap: its start
        // is gone, so it's gapped too. One whose start is heard now began after it.
        if gapped.contains(UNSEEN) && !mid.is_empty() && !self.contains_id(mid) && matches!(ty, "session.text.delta" | "session.reasoning.delta") {
            gapped.insert(mid.to_owned());
        }
        if !gapped.contains(mid) {
            return (self.apply_from(ty, d, now), false);
        }
        match ty {
            "session.text.delta" | "session.reasoning.delta" => (None, false),
            "session.step.ended" | "session.step.failed" => {
                gapped.remove(mid);
                (self.apply_from(ty, d, now), true)
            }
            _ => (self.apply_from(ty, d, now), false),
        }
    }

    /// Builds a ready-to-adopt [`Transcript`] off the UI thread (on a page worker): shrinks
    /// `messages` to exact capacity, restamps assistant/note part generations, and pre-builds the
    /// incremental [`TranscriptIndex`] (`Send`) so initial adoption via [`Self::adopt_prepared`]
    /// moves `messages` and `index` directly with zero UI-thread `HashMap` rebuild or reallocation.
    /// Returns `Err(messages)` (still shrunk to exact capacity) when `messages` is empty or holds
    /// duplicate/empty IDs.
    pub fn prepare_page(session: String, mut messages: Vec<Message>) -> Result<Self, Vec<Message>> {
        messages.shrink_to_fit();
        if messages.is_empty() || !all_unique_non_empty(&messages) {
            return Err(messages);
        }
        for m in &mut messages {
            restamp_message(m);
        }
        Ok(Self::new(session, messages))
    }

    /// Adopts a worker-prepared [`Transcript`] (from [`Self::prepare_page`]): when `self` is
    /// empty and hot and `prepared`'s pre-built index is still synced, moves `messages`,
    /// `structural_rev`, and `index` in O(1) without rebuilding the index or reallocating `Vec`.
    /// Otherwise falls back to [`Self::merge_from`].
    pub fn adopt_prepared(&mut self, mut prepared: Self) -> usize {
        if !self.has_cold()
            && self.messages.is_empty()
            && !prepared.has_cold()
            && !prepared.messages.is_empty()
            && prepared.index.get_mut().is_synced(&prepared.messages, prepared.structural_rev)
        {
            clear_streaming_transcript(&prepared.messages);
            self.append_proofs.step(AppendEvent::ClearAll);
            self.messages = prepared.messages;
            self.advance_structural_rev();
            self.index = prepared.index;
            self.index.get_mut().on_meta_only(true, &self.messages, self.structural_rev);
            return 0;
        }
        self.merge_from(prepared.messages)
    }

    /// Prepends deduplicated older hot `prefix` messages before `self.messages[0]`, updating the
    /// incremental index in place via `on_prepend` instead of invalidating and rebuilding it.
    pub fn prepend_hot_messages(&mut self, mut prefix: Vec<Message>) -> usize {
        if prefix.is_empty() { return 0; }
        let added = prefix.len();
        let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
        let mut combined = Vec::with_capacity(added.saturating_add(self.messages.len()));
        combined.append(&mut prefix);
        combined.append(&mut self.messages);
        self.messages = combined;
        self.advance_structural_rev();
        self.index.get_mut().on_prepend(was_synced, added, &self.messages, self.structural_rev);
        added
    }

    fn update_gapped_from_page(&self, fresh: &[Message], gapped: &mut HashSet<String>) {
        let unseen = gapped.remove(UNSEEN);
        for m in fresh {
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
    }

    /// [`Transcript::merge`] after a dropped stream (which, like any page read, keeps the text a
    /// step shows where the page's copy is only a start of it): an open step this page brings
    /// that the drop hid joins the barrier, and a step the page says ended leaves it.
    pub fn merge_caught(&mut self, fresh: Vec<Message>, gapped: &mut HashSet<String>) {
        self.update_gapped_from_page(&fresh, gapped);
        self.merge(fresh);
    }

    /// Like [`Self::merge_caught`], adopting a worker-prepared [`Transcript`] via
    /// [`Self::adopt_prepared`].
    pub fn merge_caught_prepared(&mut self, prepared: Self, gapped: &mut HashSet<String>) -> usize {
        self.update_gapped_from_page(&prepared.messages, gapped);
        self.adopt_prepared(prepared)
    }

    pub fn merge(&mut self, fresh: Vec<Message>) { self.merge_from(fresh); }

    /// Merge a page and return the first message it may have changed. Readers can retain
    /// the prefix, including when a newest-page refresh replaces only recent messages.
    /// `usize::MAX` means every fetched copy was already superseded or the page was empty.
    pub fn merge_from(&mut self, fresh: Vec<Message>) -> usize { self.merge_inner(fresh, true) }

    /// Like [`Self::merge_from`], keeping already-loaded messages untouched while still using
    /// them as ordering anchors for newly inserted messages from a prefetched or cached page.
    pub fn merge_missing(&mut self, fresh: Vec<Message>) -> usize { self.merge_inner(fresh, false) }

    fn merge_inner(&mut self, mut fresh: Vec<Message>, replace: bool) -> usize {
        let unpacked = self.unpack_for_merge(&fresh) > 0;
        if !unpacked && !self.has_cold() && self.messages.is_empty() && all_unique_non_empty(&fresh) {
            if fresh.is_empty() { return usize::MAX; }
            clear_streaming_transcript(&fresh);
            for m in &mut fresh {
                restamp_message(m);
            }
            if fresh.capacity() > fresh.len() { fresh.shrink_to_fit(); }
            self.append_proofs.step(AppendEvent::ClearAll);
            self.messages = fresh;
            self.advance_structural_rev();
            self.index.get_mut().rebuild(&self.messages, self.structural_rev);
            return 0;
        }
        self.index.get_mut().ensure_synced(&self.messages, self.structural_rev);
        let mut changed = if unpacked { 0 } else { usize::MAX };
        let (mut cursor, mut pos, mut batch) = (None::<usize>, 0usize, DeferredMerge::default());
        let mut iter = fresh.into_iter();
        while let Some(mut m) = iter.next() {
            let cached_hit = batch.take_anchor(pos);
            pos += 1;
            let mut hit_idx = cursor
                .filter(|&next| self.messages.get(next).is_some_and(|o| o.id() == m.id()))
                .or_else(|| cached_hit.unwrap_or_else(|| self.index.get_mut().hot_index_of(m.id())));
            if let Some(index) = hit_idx {
                if batch.pending.last().is_some_and(|&(slot, _)| index < slot) {
                    hit_idx = batch.flush_and_find(m.id(), &mut self.messages, self.index.get_mut(), self.structural_rev);
                }
            } else if let Some(p) = batch.pending_index(m.id()) {
                if p + 1 == batch.pending.len() && cursor == Some(batch.pending[p].0) {
                    if replace { replace_message(&mut batch.pending[p].1, m, &mut self.append_proofs); }
                    continue;
                }
                hit_idx = batch.flush_and_find(m.id(), &mut self.messages, self.index.get_mut(), self.structural_rev);
            }
            if let Some(index) = hit_idx {
                cursor = Some(index + 1);
                if replace && let Some(old) = replace_message(&mut self.messages[index], m, &mut self.append_proofs) {
                    if batch.pending.len() <= 1 { self.index.get_mut().on_replace(index, &old, &self.messages, self.structural_rev); }
                    changed = changed.min(index);
                }
            } else {
                if matches!(m, Message::Assistant(_)) {
                    clear_streaming_message(m.id());
                    self.append_proofs.step(AppendEvent::InvalidateMessage { msg_id: m.id() });
                }
                // Place chronologically between the page's previous anchor and the earliest
                // loaded subsequent neighbor in this page (O(1) fast path for tail appends).
                let (lower, len) = (cursor.unwrap_or(0), self.messages.len());
                let at = if lower >= len { len } else {
                    let upper = batch.upper_bound(pos, m.id(), iter.as_slice(), lower, self.index.get_mut()).unwrap_or(len);
                    insert_pos_merged(&m, &self.messages, &batch.pending, lower, upper)
                };
                restamp_message(&mut m);
                if batch.pending.is_empty() && at == len && !matches!(batch.dups, DupTracker::Tracked(_)) {
                    self.messages.push(m);
                    self.index.get_mut().on_push(true, &self.messages, self.structural_rev);
                    cursor = Some(at + 1);
                } else {
                    batch.push(at, m);
                    cursor = Some(at);
                }
                changed = changed.min(at);
            }
        }
        if !batch.pending.is_empty() { batch.flush(&mut self.messages, self.index.get_mut(), self.structural_rev); }
        if changed != usize::MAX {
            self.advance_structural_rev();
        }
        shrink_messages_slack(&mut self.messages, 8);
        self.index.get_mut().on_meta_only(true, &self.messages, self.structural_rev);
        changed
    }

    /// How many messages show under a staged revert at `boundary`: those before `boundary`'s place
    /// in the transcript (`O(1)` via incremental index, `opencode#68219`).
    pub fn visible_len(&self, boundary: Option<&str>) -> usize {
        let Some(b) = boundary else { return self.messages.len() };
        self.index.with_synced(&self.messages, self.structural_rev, |idx| idx.visible_len(&self.messages, Some(b)))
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

    /// Applies one `/api/event` payload for this session; returns the earliest modified message
    /// index when anything changed (including any prior open/retrying assistant settled by
    /// `session.step.started`).
    pub fn apply_from(&mut self, ty: &str, d: &Value, now: i64) -> Option<usize> {
        if d["sessionID"].as_str() != Some(self.session.as_str()) {
            return None;
        }
        let mid = d["assistantMessageID"].as_str().unwrap_or("");
        let unpacked = self.has_cold() && !mid.is_empty() && self.unpack_to_id(mid) > 0;
        let ordinal = d["ordinal"].as_u64().map(|o| o as usize);
        let hit = self.apply_from_hot(ty, d, now, mid, ordinal);
        if unpacked { Some(0) } else { hit }
    }

    fn apply_from_hot(&mut self, ty: &str, d: &Value, now: i64, mid: &str, ordinal: Option<usize>) -> Option<usize> {
        match ty {
            "session.prompted" | "session.user.message" => {
                let id = d["messageID"].as_str().unwrap_or("");
                if id.is_empty() || self.contains_id(id) { return None; }
                super::attachment::record_user_files(id, &d["files"]);
                if super::user_files(id).is_empty()
                    && let Some(payload) = super::inbox::inbox_payload(id)
                {
                    super::attachment::record_user_files(id, &payload["files"]);
                }
                if let Some(agent) = d["metadata"]["agent"].as_str().filter(|a| !a.is_empty()) { set_user_agent(id, agent); }
                super::inbox::forget_inbox_payload(id);
                let at = self.messages.len();
                set_user_created(id, d["time"]["created"].as_i64().unwrap_or(now));
                let text = s(&d["text"]);
                crate::mention::record(id, &text, d);
                for prev in self.messages.iter_mut().rev() {
                    if let Message::User { text: prev_text, .. } = prev {
                        prev_text.settle();
                        break;
                    }
                }
                let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
                self.messages.push(Message::User { id: id.to_owned(), text: super::ProseText::live(text) });
                self.index.get_mut().on_push(was_synced, &self.messages, self.structural_rev);
                Some(at)
            }
            "session.shell.started" => {
                // `packages/client/src/solid/data.ts:1116-1128`: append composer shell command message.
                let shell = &d["shell"];
                let shell_id = shell["id"].as_str().unwrap_or("");
                let id = d["eventID"]
                    .as_str()
                    .map(|e| ["msg_", e.strip_prefix("evt_").unwrap_or(e)].concat())
                    .unwrap_or_else(|| {
                        if shell_id.is_empty() { format!("msg_shell_{now}") } else { ["msg_shell_", shell_id].concat() }
                    });
                if self.contains_id(&id) { return None; }
                let at = self.messages.len();
                let command = shell["command"].as_str().unwrap_or("");
                let status = shell["status"].as_str().unwrap_or("running");
                let msg = serde_json::json!({
                    "shellID": shell["id"],
                    "command": command,
                    "status": status,
                    "exit": shell["exit"],
                    "time": { "created": now },
                });
                let failed = status == "timeout" || (status == "exited" && shell["exit"].as_i64().is_some_and(|e| e != 0));
                let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
                self.messages.push(Message::Note {
                    text: ["$ ", command].concat(),
                    failed,
                    step: Box::new(tool::shell_step(&id, &msg)),
                    id,
                });
                self.index.get_mut().on_push(was_synced, &self.messages, self.structural_rev);
                Some(at)
            }
            "session.shell.ended" => {
                // `packages/client/src/solid/data.ts:1129-1139`: update matching composer shell message.
                let shell = &d["shell"];
                let shell_id = shell["id"].as_str().filter(|id| !id.is_empty())?;
                let find_shell = |t: &Transcript| {
                    let cached = t.index.with_synced(&t.messages, t.structural_rev, |i| i.user_shell_latest_index(shell_id));
                    cached
                        .filter(|&i| t.messages.get(i).is_some_and(|m| super::turn::user_shell_id(m) == Some(shell_id)))
                        .or_else(|| t.messages.iter().enumerate().rev().find_map(|(i, m)| (super::turn::user_shell_id(m) == Some(shell_id)).then_some(i)))
                };
                let unpacked = find_shell(self).is_none() && self.has_cold() && self.unpack_all() > 0;
                let Some(at) = find_shell(self) else { return unpacked.then_some(0); };
                let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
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
                self.index.get_mut().on_meta_only(was_synced, &self.messages, self.structural_rev);
                Some(if unpacked { 0 } else { at })
            }
            "session.step.started" => {
                // `packages/client/src/solid/data.ts:1152-1172`: use `started` and clear `completed` on retry.
                let started = d["started"].as_i64().unwrap_or(now);
                let (model, agent) = (model_of(&d["model"]), d["agent"].as_str().filter(|a| !a.is_empty()).map(intern_agent));
                match self.assistant_at(mid) {
                    // A retried step starts again under its own id.
                    Some((at, a)) => {
                        clear_streaming_message(mid);
                        a.clear_error_state();
                        a.created = started;
                        a.first_token = OptTimestamp::NONE;
                        a.streamed = OptTimestamp::NONE;
                        a.completed = OptTimestamp::NONE;
                        a.model = model.or(a.model.take());
                        a.agent = agent.or(a.agent.take());
                        a.restamp_parts();
                        self.append_proofs.step(AppendEvent::InvalidateMessage { msg_id: mid });
                        self.index.get_mut().on_step_open_changed(true, at, &self.messages, self.structural_rev);
                        Some(at)
                    }
                    None => {
                        // Settle any orphan open assistant step and clear retry on the latest assistant
                        // (`packages/client/src/solid/data.ts:1163-1167`, `opencode#68113`), tracking
                        // the earliest modified message index so incremental caches invalidate it.
                        let mut low = self.messages.len();
                        let orphan = self.index.with_synced(&self.messages, self.structural_rev, |i| i.incomplete_steps().last().copied());
                        if let Some(idx) = orphan {
                            let settled = if let Some(Message::Assistant(prev)) = self.messages.get_mut(idx)
                                && prev.completed.is_none()
                            {
                                prev.completed = OptTimestamp::some(now);
                                prev.shrink_settled();
                                clear_streaming_message(&prev.id);
                                true
                            } else {
                                false
                            };
                            if settled {
                                low = low.min(idx);
                                self.index.get_mut().on_step_open_changed(true, idx, &self.messages, self.structural_rev);
                            }
                        }
                        if let Some((idx, latest)) = self.last_assistant_mut() && latest.take_retry().is_some() {
                            low = low.min(idx);
                        }
                        self.messages.push(Message::Assistant(Assistant { id: mid.to_owned(), created: started, model, agent, ..Default::default() }));
                        self.index.get_mut().on_push(true, &self.messages, self.structural_rev);
                        Some(low)
                    }
                }
            }
            "session.step.first-token" => self.with_assistant_mut(mid, |a| {
                a.first_token = OptTimestamp::some(d["eventCreated"].as_i64().unwrap_or(now));
            }),
            "session.step.streamed" => self.with_assistant_mut(mid, |a| {
                a.streamed = OptTimestamp::some(d["eventCreated"].as_i64().unwrap_or(now));
            }),
            "session.retry.scheduled" => self.with_assistant_mut(mid, |a| a.set_retry(Retry::parse(d))),
            "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted" => {
                // The run ends, as the idle message the server records says (a shutdown resumes it).
                let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
                let before = self.messages.len();
                clear_streaming_transcript(&self.messages);
                self.advance_structural_rev();
                self.index.get_mut().on_meta_only(was_synced, &self.messages, self.structural_rev);
                let ending = !(ty == "session.execution.interrupted" && d["reason"] == "shutdown");
                if ending { self.append_proofs.step(AppendEvent::Finish(&self.messages)); }
                let pushed_idle = ending && self.apply_idle(d, ty == "session.execution.failed");
                let mut low = pushed_idle.then_some(before);
                if let Some((idx, a)) = self.last_assistant_mut() {
                    if ending { a.shrink_settled(); }
                    if a.take_retry().is_some() { low = Some(low.map_or(idx, |l| l.min(idx))); }
                }
                if ending {
                    if let Some(Message::User { text, .. }) = self.messages.iter_mut().rev().find(|m| matches!(m, Message::User { .. })) {
                        text.settle();
                    }
                    shrink_messages_slack(&mut self.messages, 8);
                }
                if pushed_idle {
                    self.index.get_mut().on_push(true, &self.messages, self.structural_rev);
                } else {
                    self.index.get_mut().on_meta_only(was_synced, &self.messages, self.structural_rev);
                }
                low
            }
            ty if notice::is_notice_event(ty) => {
                let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
                let at = self.messages.len();
                if self.apply_notice(ty, d) {
                    self.index.get_mut().on_push(was_synced, &self.messages, self.structural_rev);
                    Some(at)
                } else {
                    None
                }
            }
            "session.text.started" | "session.reasoning.started" => {
                let is_text = ty == "session.text.started";
                let phase = is_text
                    .then(|| super::TextPhase::parse(&d["native"]["phase"]))
                    .flatten();
                self.apply_part_started_hot(mid, is_text, ordinal, phase, now)
            }
            "session.text.delta" | "session.reasoning.delta" => {
                let delta = d["delta"].as_str().unwrap_or("");
                self.apply_delta_hot(mid, ty == "session.text.delta", ordinal, delta, now)
            }
            "session.text.ended" | "session.reasoning.ended" => {
                let want_text = ty == "session.text.ended";
                let full = d["text"].as_str();
                let phase = want_text
                    .then(|| super::TextPhase::parse(&d["native"]["phase"]))
                    .flatten();
                self.apply_part_ended_hot(mid, want_text, ordinal, full, phase, now)
            }
            "session.tool.input.started" | "session.tool.called" => self.apply_tool_started_or_called(mid, ty, d, now),
            "session.tool.progress" => self.apply_tool_progress_value(mid, d),
            "session.tool.success" | "session.tool.failed" => self.apply_tool_finished_value(mid, ty, d),
            "session.step.ended" | "session.step.failed" => {
                let hit = self.with_assistant_mut(mid, |a| {
                    clear_streaming_message(mid);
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
                });
                if let Some(at) = hit {
                    self.index.get_mut().on_step_open_changed(true, at, &self.messages, self.structural_rev);
                }
                hit
            }
            "session.compaction.started" | "session.compaction.delta" | "session.compaction.ended" | "session.compaction.failed" => {
                let (skip, unpacked) = if self.has_cold() { self.prepare_compaction_event(ty, d) } else { (false, false) };
                if skip { return None; }
                let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
                let before_len = self.messages.len();
                let applied = compaction::apply(&mut self.messages, ty, d, now);
                if self.messages.len() == before_len + 1 {
                    self.index.get_mut().on_push(was_synced, &self.messages, self.structural_rev);
                } else if self.messages.len() != before_len {
                    self.index.get_mut().rebuild(&self.messages, self.structural_rev);
                }
                (applied || unpacked).then_some(0)
            }
            "session.revert.committed" => {
                let to = d["to"].as_str()?;
                let unpacked = self.has_cold() && self.unpack_to_id_for_revert(to) > 0;
                // Message IDs do not sort in transcript order, so cut only at the boundary itself;
                // an unloaded boundary is replaced on the next head read (`opencode#68219`).
                let Some(at) = self.hot_index_of(to) else {
                    return unpacked.then_some(0);
                };
                let was_synced = self.index.get_mut().is_synced(&self.messages, self.structural_rev);
                clear_streaming_transcript(&self.messages[at..]);
                self.append_proofs.step(AppendEvent::ClearAll);
                if was_synced {
                    self.index.get_mut().before_truncate(at, &self.messages);
                }
                self.advance_structural_rev();
                self.messages.truncate(at);
                shrink_messages_slack(&mut self.messages, 8);
                self.index.get_mut().after_truncate(was_synced, at, &self.messages, self.structural_rev);
                Some(0)
            }
            _ => None,
        }
    }
}

/// Matches `order::PREDECESSOR_SCAN_LIMIT` for untimestamped base messages looking across deferred inserts.
const PREDECESSOR_SCAN_LIMIT: usize = 64;

/// Remaining initial hot-index anchors in `fresh`, built lazily on the first non-tail miss with
/// at least two following messages so `upper` queries stay `O(log A)` instead of `O(F²)`.
struct SuffixAnchors { entries: Vec<(usize, usize)>, head: usize, active: BTreeSet<(usize, usize)> }
#[derive(Default)] enum DupTracker { #[default] Unique, Tracked(FxHashMap<Box<str>, usize>) }
#[derive(Default)] struct DeferredMerge { pending: Vec<(usize, Message)>, dups: DupTracker, anchors: Option<SuffixAnchors> }

impl DeferredMerge {
    fn pending_index(&self, id: &str) -> Option<usize> {
        match &self.dups { DupTracker::Unique => None, DupTracker::Tracked(ids) => ids.get(id).copied() }
    }
    fn push(&mut self, slot: usize, msg: Message) {
        if let DupTracker::Tracked(ids) = &mut self.dups { ids.insert(Box::from(msg.id()), self.pending.len()); }
        self.pending.push((slot, msg));
    }
    fn take_anchor(&mut self, pos: usize) -> Option<Option<usize>> {
        let a = self.anchors.as_mut()?;
        Some(match a.entries.get(a.head).copied() {
            Some((ej, hot)) if ej == pos => { a.active.remove(&(hot, ej)); a.head += 1; Some(hot) }
            _ => None,
        })
    }
    fn upper_bound(&mut self, next_pos: usize, id: &str, rem: &[Message], lower: usize, idx: &super::turn::TranscriptIndex) -> Option<usize> {
        if let Some(a) = &self.anchors { return a.active.range((lower, 0)..).next().map(|&(h, _)| h); }
        let (first, rest) = rem.split_first()?;
        if rest.is_empty() {
            let hot = idx.hot_index_of(first.id());
            if hot.is_none() && first.id() == id { self.dups = DupTracker::Tracked(FxHashMap::default()); }
            return hot.filter(|&i| i >= lower);
        }
        let (mut entries, mut active, mut has_dup) = (Vec::new(), BTreeSet::new(), false);
        let mut seen = FxHashSet::with_capacity_and_hasher(rem.len() + 1, Default::default());
        seen.insert(id);
        for (off, msg) in rem.iter().enumerate() {
            if let Some(hot) = idx.hot_index_of(msg.id()) { entries.push((next_pos + off, hot)); active.insert((hot, next_pos + off)); }
            else if !has_dup { has_dup = !seen.insert(msg.id()); }
        }
        if has_dup { self.dups = DupTracker::Tracked(FxHashMap::default()); }
        let upper = active.range((lower, 0)..).next().map(|&(h, _)| h);
        self.anchors = Some(SuffixAnchors { entries, head: 0, active });
        upper
    }
    fn flush_and_find(&mut self, id: &str, messages: &mut Vec<Message>, idx: &mut super::turn::TranscriptIndex, rev: u64) -> Option<usize> { self.flush(messages, idx, rev); idx.hot_index_of(id) }
    fn flush(&mut self, messages: &mut Vec<Message>, idx: &mut super::turn::TranscriptIndex, rev: u64) {
        if self.pending.len() == 1 && let Some((at, msg)) = self.pending.pop() {
            messages.insert(at, msg);
            idx.on_insert(at, messages, rev);
        } else if self.pending.len() > 1 {
            let old = std::mem::take(messages);
            let mut merged = Vec::with_capacity(old.len().saturating_add(self.pending.len()));
            let (mut old_iter, mut old_pos) = (old.into_iter(), 0usize);
            for (slot, msg) in self.pending.drain(..) { merged.extend(old_iter.by_ref().take(slot - old_pos)); old_pos = slot; merged.push(msg); }
            merged.extend(old_iter);
            *messages = merged;
            idx.rebuild(messages, rev);
        }
        self.dups = DupTracker::Unique;
        self.anchors = None;
    }
}

fn replace_message(slot: &mut Message, mut m: Message, append_proofs: &mut TextAppendTracker) -> Option<Message> {
    let is_assistant = matches!(m, Message::Assistant(_)) || matches!(*slot, Message::Assistant(_));
    let mut keep_streaming: Vec<(bool, usize)> = Vec::new();
    // Keep live-streamed text when the fetched copy is behind.
    if let (Message::Assistant(old), Message::Assistant(new)) = (&*slot, &mut m)
        && new.completed.is_none() && !merge_open_assistant_parts(old, new, &mut keep_streaming) { return None; }
    // Nor rewind a compaction that ended to a copy read while it ran.
    if let (Message::Compaction(old), Message::Compaction(new)) = (&*slot, &m)
        && old.status != CompactionStatus::Running && new.status == CompactionStatus::Running { return None; }
    if is_assistant { retain_streaming_parts(m.id(), &keep_streaming); }
    if message_eq(slot, &m) { return None; }
    restamp_message(&mut m);
    if is_assistant { append_proofs.step(AppendEvent::Refresh { old: slot, new: &m }); }
    Some(std::mem::replace(slot, m))
}

fn insert_pos_merged(m: &Message, base: &[Message], pending: &[(usize, Message)], lower: usize, upper: usize) -> usize {
    if pending.is_empty() { return order::insert_pos_between(m, base, lower, upper); }
    let (low, mut at) = (lower.min(base.len()), upper.min(base.len()));
    if at <= low { return low; }
    let mt = order::own_created(m);
    while at > low {
        let idx = at - 1;
        let ot = mt.and_then(|_| order::own_created(&base[idx]).or_else(|| effective_created_merged(base, pending, idx)));
        let precedes = if let (Some(m_ts), Some(o_ts)) = (mt, ot) && m_ts != o_ts { m_ts < o_ts }
        else { order::synthetic_family(m.id()) == order::synthetic_family(base[idx].id()) && m.id() < base[idx].id() };
        if !precedes { break; }
        at = idx;
    }
    at
}

fn effective_created_merged(base: &[Message], pending: &[(usize, Message)], idx: usize) -> Option<i64> {
    let (mut b, mut p, mut steps) = (idx, pending.len(), PREDECESSOR_SCAN_LIMIT);
    while steps > 0 {
        let msg = if p > 0 && pending[p - 1].0 == b { p -= 1; &pending[p].1 } else if b > 0 { b -= 1; &base[b] } else { break };
        steps -= 1;
        if let Some(ts) = order::own_created(msg) { return Some(ts); }
    }
    None
}
