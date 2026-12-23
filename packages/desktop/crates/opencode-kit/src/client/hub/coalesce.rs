//! Bounded, barrier-preserving SSE event coalescing for `EventHub` and `ServerPeer`.

use std::collections::VecDeque;
use std::sync::Arc;

use super::HUB_AT;
#[cfg(not(target_arch = "wasm32"))]
use super::SseStreamFilter;
#[cfg(not(target_arch = "wasm32"))]
use crate::client::ToolEventKind;
#[cfg(not(target_arch = "wasm32"))]
use crate::client::sse::ToolNameCache;
use crate::client::{Incoming, StreamDelta};
#[cfg(not(target_arch = "wasm32"))]
use crate::model::PreparedToolProgress;

/// Maximum number of newest queued entries scanned when coalescing an incoming event, keeping
/// every push O(1) while still collapsing bursts interleaved across many concurrent subagents.
const MAX_COALESCE_SCAN: usize = 256;

/// True for any stream message that must act as a coalescing barrier when filtered out of a
/// single-type subscription (`Sub::only.is_some()`).
pub(super) fn is_coalesce_barrier(m: &Incoming) -> bool {
    match m {
        Incoming::Delta(_) | Incoming::ToolProgress { .. } => false,
        Incoming::Event { ty, .. } => !matches!(
            ty.as_str(),
            "session.tool.progress" | "session.text.delta" | "session.reasoning.delta"
        ),
        _ => true,
    }
}

fn deltas_match(p: &StreamDelta, n: &StreamDelta) -> bool {
    p.kind == n.kind
        && !p.session_id.is_empty()
        && !p.assistant_message_id.is_empty()
        && p.session_id == n.session_id
        && p.assistant_message_id == n.assistant_message_id
        && p.ordinal == n.ordinal
        && p.part_id == n.part_id
        && p.location == n.location
}

fn can_coalesce_delta(prev: &Incoming, next: &Incoming) -> bool {
    match (prev, next) {
        (Incoming::Delta(p), Incoming::Delta(n)) => deltas_match(p, n),
        (
            Incoming::Event {
                ty: prev_ty,
                data: prev_data,
            },
            Incoming::Event {
                ty: next_ty,
                data: next_data,
            },
        ) => {
            if prev_ty != next_ty
                || !matches!(
                    prev_ty.as_str(),
                    "session.text.delta" | "session.reasoning.delta"
                )
            {
                return false;
            }
            let (Some(pm), Some(nm)) = (prev_data.as_object(), next_data.as_object()) else {
                return false;
            };
            let same_id = |k: &str| {
                pm.get(k)
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| !s.is_empty())
                    && pm.get(k) == nm.get(k)
            };
            same_id("sessionID")
                && same_id("assistantMessageID")
                && pm.get("ordinal") == nm.get("ordinal")
                && pm.get("partID") == nm.get("partID")
                && pm.get("delta").is_some_and(serde_json::Value::is_string)
                && nm.get("delta").is_some_and(serde_json::Value::is_string)
        }
        _ => false,
    }
}

/// Non-empty `(sessionID, assistantMessageID, id)` key for a coalescable `session.tool.progress`
/// event carrying an object `metadata` payload.
fn tool_progress_key(m: &Incoming) -> Option<(&str, &str, &str)> {
    match m {
        Incoming::ToolProgress {
            session_id,
            assistant_message_id,
            id,
            ..
        } if !session_id.is_empty() && !assistant_message_id.is_empty() && !id.is_empty() => {
            Some((session_id, assistant_message_id, id))
        }
        Incoming::Event { ty, data } if ty == "session.tool.progress" => {
            let obj = data.as_object()?;
            if !obj
                .get("metadata")
                .is_some_and(serde_json::Value::is_object)
            {
                return None;
            }
            let sid = obj
                .get("sessionID")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())?;
            let mid = obj
                .get("assistantMessageID")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())?;
            let id = obj
                .get("id")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())?;
            Some((sid, mid, id))
        }
        _ => None,
    }
}

/// Merges adjacent `Incoming::Delta`, fallback `session.text.delta` / `session.reasoning.delta`,
/// or matching `Incoming::ToolProgress` events in place, keeping `prev`'s `hubAt` timestamp so
/// `stream.paint` latency reflects the oldest unshown delta.
pub fn try_coalesce_delta(prev: &mut Incoming, next: &Incoming) -> bool {
    if let (Incoming::Delta(p), Incoming::Delta(n)) = (&mut *prev, next) {
        if deltas_match(p, n) {
            p.delta.push_str(&n.delta);
            return true;
        }
        return false;
    }
    if let (
        Incoming::ToolProgress {
            session_id: psid,
            assistant_message_id: pmid,
            id: pid,
            location: ploc,
            raw_metadata: pmeta,
            prepared: pprep,
        },
        Incoming::ToolProgress {
            session_id: nsid,
            assistant_message_id: nmid,
            id: nid,
            location: nloc,
            raw_metadata: nmeta,
            prepared: nprep,
        },
    ) = (&mut *prev, next)
    {
        if !psid.is_empty()
            && !pmid.is_empty()
            && !pid.is_empty()
            && psid == nsid
            && pmid == nmid
            && pid == nid
        {
            *pmeta = nmeta.clone();
            *pprep = nprep.clone();
            *ploc = nloc.clone();
            return true;
        }
        return false;
    }
    if !can_coalesce_delta(prev, next) {
        return false;
    }
    if let (
        Incoming::Event {
            data: prev_data, ..
        },
        Incoming::Event {
            data: next_data, ..
        },
    ) = (prev, next)
        && let (Some(pm), Some(nm)) = (prev_data.as_object_mut(), next_data.as_object())
        && let (Some(serde_json::Value::String(dst)), Some(serde_json::Value::String(src))) =
            (pm.get_mut("delta"), nm.get("delta"))
    {
        dst.push_str(src);
        return true;
    }
    false
}

enum CoalesceMatch {
    Replace(usize),
    MergeDelta(usize),
}

fn find_coalesce_target(
    queue: &VecDeque<Incoming>,
    next: &Incoming,
    floor: usize,
) -> Option<CoalesceMatch> {
    let len = queue.len();
    let start = len.saturating_sub(MAX_COALESCE_SCAN).max(floor.min(len));
    if start >= len {
        return None;
    }

    if let Some((sid, mid, id)) = tool_progress_key(next) {
        for idx in (start..len).rev() {
            match &queue[idx] {
                Incoming::ToolProgress {
                    session_id: psid,
                    assistant_message_id: pmid,
                    id: pid,
                    ..
                } => {
                    if psid == sid && pmid == mid && pid == id {
                        return Some(CoalesceMatch::Replace(idx));
                    }
                }
                Incoming::Delta(_) => {}
                Incoming::StepStreamed(step) => {
                    if step.session_id == sid {
                        return None;
                    }
                }
                Incoming::PartLifecycle(lc) => {
                    if lc.session_id == sid {
                        return None;
                    }
                }
                Incoming::UsageUpdated(usage) => {
                    if usage.session_id == sid {
                        return None;
                    }
                }
                Incoming::ToolEvent(ev) => {
                    if ev.session_id == sid {
                        return None;
                    }
                }
                Incoming::Event {
                    ty: pty,
                    data: pdata,
                } => {
                    if pty == "session.deleted" {
                        return None;
                    }
                    if pdata.get("sessionID").and_then(serde_json::Value::as_str) == Some(sid) {
                        match pty.as_str() {
                            "session.tool.progress" => {
                                if pdata
                                    .get("assistantMessageID")
                                    .and_then(serde_json::Value::as_str)
                                    == Some(mid)
                                    && pdata.get("id").and_then(serde_json::Value::as_str)
                                        == Some(id)
                                {
                                    return Some(CoalesceMatch::Replace(idx));
                                }
                            }
                            "session.text.delta" | "session.reasoning.delta" => {}
                            // Any other event for the same session (tool.called/success/failed,
                            // step.*, execution.*, revert.*, compaction.*, etc.) is a hard barrier.
                            _ => return None,
                        }
                    }
                }
                // Non-event stream lifecycle / status messages act as hard barriers.
                _ => return None,
            }
        }
        return None;
    }

    let sid = match next {
        Incoming::Delta(delta) if !delta.session_id.is_empty() => delta.session_id.as_str(),
        Incoming::Event { ty, data }
            if matches!(
                ty.as_str(),
                "session.text.delta" | "session.reasoning.delta"
            ) =>
        {
            data.get("sessionID")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())?
        }
        _ => return None,
    };
    for idx in (start..len).rev() {
        let prev = &queue[idx];
        match prev {
            Incoming::ToolProgress { session_id, .. } => {
                if session_id == sid {
                    return None;
                }
            }
            Incoming::Delta(p) => {
                if p.session_id == sid {
                    return can_coalesce_delta(prev, next)
                        .then_some(CoalesceMatch::MergeDelta(idx));
                }
            }
            Incoming::StepStreamed(step) => {
                if step.session_id == sid {
                    return None;
                }
            }
            Incoming::PartLifecycle(lc) => {
                if lc.session_id == sid {
                    return None;
                }
            }
            Incoming::UsageUpdated(usage) => {
                if usage.session_id == sid {
                    return None;
                }
            }
            Incoming::ToolEvent(ev) => {
                if ev.session_id == sid {
                    return None;
                }
            }
            Incoming::Event {
                ty: pty,
                data: pdata,
            } => {
                if pty == "session.deleted" {
                    return None;
                }
                if pdata.get("sessionID").and_then(serde_json::Value::as_str) == Some(sid) {
                    return can_coalesce_delta(prev, next)
                        .then_some(CoalesceMatch::MergeDelta(idx));
                }
            }
            _ => return None,
        }
    }
    None
}

/// Outcome of [`try_coalesce_stream_event`].
pub enum CoalesceOutcome {
    /// `next` merged into or replaced an earlier queued entry; carries the superseded payload so
    /// callers can drop it outside locks or off the UI thread.
    Coalesced(Incoming),
    /// No eligible earlier entry existed (or a barrier stopped the scan); carries `next` back so
    /// the caller can stamp and push it.
    Unchanged(Incoming),
}

/// Attempts to coalesce `next` into an earlier queued event in `queue` without crossing any
/// ordering barrier (same-session lifecycle/completion/step/revert/delete or non-event messages).
pub fn try_coalesce_stream_event(
    queue: &mut VecDeque<Incoming>,
    next: Incoming,
) -> CoalesceOutcome {
    try_coalesce_stream_event_from(queue, next, 0)
}

pub(super) fn try_coalesce_stream_event_from(
    queue: &mut VecDeque<Incoming>,
    mut next: Incoming,
    floor: usize,
) -> CoalesceOutcome {
    match find_coalesce_target(queue, &next, floor) {
        Some(CoalesceMatch::Replace(idx)) => {
            if let (
                Incoming::Event {
                    data: prev_data, ..
                },
                Incoming::Event {
                    data: next_data, ..
                },
            ) = (&queue[idx], &mut next)
                && let Some(hub_at) = prev_data.get(HUB_AT).cloned()
                && let Some(nm) = next_data.as_object_mut()
                && !nm.contains_key(HUB_AT)
            {
                nm.insert(HUB_AT.to_owned(), hub_at);
            }
            CoalesceOutcome::Coalesced(std::mem::replace(&mut queue[idx], next))
        }
        Some(CoalesceMatch::MergeDelta(idx)) => {
            if try_coalesce_delta(&mut queue[idx], &next) {
                CoalesceOutcome::Coalesced(next)
            } else {
                CoalesceOutcome::Unchanged(next)
            }
        }
        None => CoalesceOutcome::Unchanged(next),
    }
}

/// Per-hub state that mirrors watched active tool names and prepares surviving deferred
/// `Incoming::ToolProgress` payloads after batch coalescing on native streams (zero-sized no-op on
/// `wasm32`).
#[derive(Default)]
pub(super) struct ProgressPrep {
    #[cfg(not(target_arch = "wasm32"))]
    filter: Option<Arc<SseStreamFilter>>,
    #[cfg(not(target_arch = "wasm32"))]
    tool_names: ToolNameCache,
}

#[cfg(not(target_arch = "wasm32"))]
impl ProgressPrep {
    pub(super) fn attach_filter(&mut self, filter: &Arc<SseStreamFilter>) {
        filter.set_tool_names_bytes(self.tool_names.estimated_bytes());
        self.filter = Some(Arc::clone(filter));
    }

    pub(super) fn track_dropped(&mut self, items: &[Incoming]) {
        let mut changed = false;
        for m in items {
            changed |= track_tool_name(m, self.filter.as_deref(), &mut self.tool_names);
        }
        self.sync_bytes(changed);
    }

    pub(super) fn finish_one(
        &mut self,
        m: &mut Incoming,
        prepare: bool,
        retired_raw: &mut Vec<Arc<str>>,
    ) {
        let changed = finish_tool_progress(
            m,
            self.filter.as_deref(),
            &mut self.tool_names,
            prepare,
            retired_raw,
        );
        self.sync_bytes(changed);
    }

    pub(super) fn finish_batch(
        &mut self,
        batch: &mut VecDeque<Incoming>,
        prepare: bool,
        retired_raw: &mut Vec<Arc<str>>,
    ) {
        let mut changed = false;
        for m in batch {
            changed |= finish_tool_progress(
                m,
                self.filter.as_deref(),
                &mut self.tool_names,
                prepare,
                retired_raw,
            );
        }
        self.sync_bytes(changed);
    }

    fn sync_bytes(&self, changed: bool) {
        if changed && let Some(f) = &self.filter {
            f.set_tool_names_bytes(self.tool_names.estimated_bytes());
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl ProgressPrep {
    #[inline]
    pub(super) fn track_dropped(&mut self, _items: &[Incoming]) {}

    #[inline]
    pub(super) fn finish_one(
        &mut self,
        _m: &mut Incoming,
        _prepare: bool,
        _retired_raw: &mut Vec<Arc<str>>,
    ) {
    }

    #[inline]
    pub(super) fn finish_batch(
        &mut self,
        _batch: &mut VecDeque<Incoming>,
        _prepare: bool,
        _retired_raw: &mut Vec<Arc<str>>,
    ) {
    }
}

/// Keeps `EventHub`'s mirrored watched-session tool-name cache aligned with stream lifecycle and
/// tool-event messages processed in FIFO order. Returns `true` when `tool_names` changed.
#[cfg(not(target_arch = "wasm32"))]
fn track_tool_name(
    m: &Incoming,
    filter: Option<&SseStreamFilter>,
    tool_names: &mut ToolNameCache,
) -> bool {
    match m {
        Incoming::ToolEvent(ev) => match ev.kind {
            ToolEventKind::InputStarted | ToolEventKind::Called => {
                if let Some(name) = ev.wire_name.as_deref().filter(|s| !s.is_empty())
                    && filter.is_none_or(|f| f.is_watched(&ev.session_id))
                {
                    return tool_names.insert(
                        &ev.session_id,
                        &ev.assistant_message_id,
                        &ev.id,
                        name,
                    );
                }
                false
            }
            ToolEventKind::Success | ToolEventKind::Failed => {
                tool_names.remove(&ev.session_id, &ev.assistant_message_id, &ev.id)
            }
        },
        Incoming::Event { ty, data } => match ty.as_str() {
            "session.tool.input.started" | "session.tool.called" => {
                if let (Some(sid), Some(mid), Some(id), Some(name)) = (
                    data["sessionID"].as_str(),
                    data["assistantMessageID"].as_str(),
                    data["id"].as_str(),
                    data["name"].as_str(),
                ) && filter.is_none_or(|f| f.is_watched(sid))
                {
                    return tool_names.insert(sid, mid, id, name);
                }
                false
            }
            "session.tool.success" | "session.tool.failed" => {
                if let (Some(sid), Some(mid), Some(id)) = (
                    data["sessionID"].as_str(),
                    data["assistantMessageID"].as_str(),
                    data["id"].as_str(),
                ) {
                    return tool_names.remove(sid, mid, id);
                }
                false
            }
            "session.deleted" => {
                if let Some(sid) = data["sessionID"].as_str().filter(|s| !s.is_empty()) {
                    return tool_names.remove_session(sid);
                }
                false
            }
            _ => false,
        },
        Incoming::Opened | Incoming::Reconnected | Incoming::StreamDown(_) | Incoming::Unanswered(_) => {
            tool_names.clear()
        }
        _ => false,
    }
}

/// Updates `tool_names` for `m` and, when `prepare_progress` is true, scans a surviving deferred
/// `Incoming::ToolProgress` frame after batch coalescing. Any unneeded `raw_metadata` `Arc<str>`
/// is pushed onto `retired_raw` so the caller drops it outside `Fan`'s mutex.
#[cfg(not(target_arch = "wasm32"))]
fn finish_tool_progress(
    m: &mut Incoming,
    filter: Option<&SseStreamFilter>,
    tool_names: &mut ToolNameCache,
    prepare_progress: bool,
    retired_raw: &mut Vec<Arc<str>>,
) -> bool {
    if let Incoming::ToolProgress {
        session_id,
        assistant_message_id,
        id,
        raw_metadata,
        prepared,
        ..
    } = m
    {
        if !prepare_progress || prepared.is_some() {
            return false;
        }
        let Some(raw) = raw_metadata.as_ref() else {
            return false;
        };
        let watched = filter.is_none_or(|f| f.is_watched(session_id));
        let wants_meta = filter.is_none_or(SseStreamFilter::wants_tool_progress_meta);
        if !watched || !raw.trim_start().starts_with('{') {
            return false;
        }
        let known = tool_names.get(session_id, assistant_message_id, id);
        *prepared = Some(Arc::new(PreparedToolProgress::build_shared(
            known,
            raw,
            Some(raw),
        )));
        if !wants_meta
            && known.is_some()
            && let Some(old) = raw_metadata.take()
        {
            retired_raw.push(old);
        }
        return false;
    }
    track_tool_name(m, filter, tool_names)
}
