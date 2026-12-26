//! Streamed `session.inbox.*` reconciliation and revision-stamped server inbox listing merges.

use opencode_kit::model::{self, Delivery, InboxChange, InboxItem, Message};

use super::machine::{AdmittedPose, Event, Operation};
use super::{QueueHost, send_failed, step_queue, transfer};

/// `session.inbox.*` in the server's copy (`App::apply_shared`): a delivered prompt joins
/// the end of the transcript, where the server puts it.
pub fn apply_inbox(host: &mut dyn QueueHost, ty: &str, data: &serde_json::Value, sid: &str) -> bool {
    let settled = if ty == "session.inbox.enqueued"
        && data["item"]["type"] == "user"
        && let Some(id) = data["inboxID"].as_str()
        && (host.send_failed().is_some_and(|sf| sf.unsent().state(id).is_some()) || host.is_fixture())
    {
        host.on_prompt_accepted(sid, id)
    } else if ty == "session.inbox.cancelled"
        && let Some(id) = data["inboxID"].as_str()
        && let Some(sf) = host.send_failed_mut()
    {
        // Receipt polling can run before any window reacts, even for an unseen inbox row.
        #[cfg(target_arch = "wasm32")] let dropped = send_failed::split_bridge::drop_cancelled(sf, sid, id);
        #[cfg(not(target_arch = "wasm32"))] let dropped = send_failed::drop_cancelled(sf, sid, id);
        dropped
    } else {
        false
    };
    if ty != "session.inbox.enqueued" {
        let id = data["inboxID"].as_str().unwrap_or("");
        if ty == "session.inbox.delivered" {
            model::forget_inbox_payload(id);
        }
        let relevant = host.inboxes().get(sid).is_some_and(|inbox| {
            inbox.items.iter().any(|i| i.id == id)
                || inbox.waiting_notices().any(|n| n.id == id)
                || inbox.compaction.as_deref() == Some(id)
                || (!id.is_empty() && inbox.has_pending_list_read()
                    && matches!(ty, "session.inbox.cancelled" | "session.inbox.delivered"))
        });
        if !relevant {
            return settled;
        }
    }
    let change = host.inboxes_mut().entry(sid.to_owned()).or_default().apply(ty, data);
    finish_inbox(host, sid, change) || settled
}

pub(super) fn finish_inbox(host: &mut dyn QueueHost, sid: &str, change: InboxChange) -> bool {
    let seen: Vec<String> = match (host.inboxes().get(sid), host.transcripts().get(sid)) {
        (Some(inbox), Some(t)) => inbox
            .items
            .iter()
            .map(|i| i.id.as_str())
            .chain(inbox.waiting_notices().map(|n| n.id.as_str()))
            .filter(|id| t.contains_id(id))
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    let delivered = {
        let Some(inbox) = host.inboxes_mut().get_mut(sid) else { return false };
        if !seen.is_empty() {
            inbox.retain_items(|i| !seen.iter().any(|id| id == &i.id));
            inbox.settle_notices(|id| seen.iter().any(|s| s == id));
            for id in &seen {
                model::forget_inbox_payload(id);
            }
        }
        inbox.take_notice_effects()
    };
    let notices = !delivered.is_empty();
    for model::NoticeEffect::ToTranscript(n) in delivered {
        if let Some(t) = host.transcripts_mut().get_mut(sid)
            && !t.contains_id(&n.id)
        {
            t.messages.push(Message::Notice(n));
        }
    }
    let changed = match change {
        InboxChange::None => notices,
        InboxChange::Changed => true,
        InboxChange::Delivered(item) => {
            if !item.files.is_empty() {
                model::set_user_files(&item.id, item.files);
            }
            if let Some(t) = host.transcripts_mut().get_mut(sid)
                && !t.contains_id(&item.id)
            {
                t.messages.push(Message::User { id: item.id, text: item.text.into() });
            }
            true
        }
    };
    transfer::reconcile(host, sid);
    changed
}

/// After `apply_inbox`, settle handoffs even if the row was already gone
/// (packages/app/src/session/handoff.ts).
pub fn inbox_landed(host: &mut dyn QueueHost, ty: &str, data: &serde_json::Value, sid: &str) -> bool {
    let id = data["inboxID"].as_str().unwrap_or("");
    let settled = match (ty, host.send_failed_mut()) {
        #[cfg(target_arch = "wasm32")]
        ("session.inbox.enqueued", Some(sf)) => send_failed::split_bridge::admitted_send(sf, id),
        #[cfg(not(target_arch = "wasm32"))]
        ("session.inbox.enqueued", Some(sf)) => send_failed::admitted_send(sf, id),
        #[cfg(target_arch = "wasm32")]
        ("session.inbox.delivered", Some(sf)) => send_failed::split_bridge::accept_send(sf, id),
        #[cfg(not(target_arch = "wasm32"))]
        ("session.inbox.delivered", Some(sf)) => send_failed::accept_send(sf, id),
        _ => false,
    };
    let queued_now = !id.is_empty()
        && ((ty == "session.inbox.delivery.changed" && Delivery::parse(&data["delivery"]) == Some(Delivery::Queue))
            || (ty == "session.inbox.enqueued"
                && data["item"]["type"] == "user"
                && Delivery::parse(&data["item"]["delivery"]) == Some(Delivery::Queue)));
    let steered_now = !id.is_empty()
        && ((ty == "session.inbox.delivery.changed" && Delivery::parse(&data["delivery"]) == Some(Delivery::Steer))
            || (ty == "session.inbox.enqueued"
                && data["item"]["type"] == "user"
                && Delivery::parse(&data["item"]["delivery"]) == Some(Delivery::Steer)));
    // An authoritative server SSE echo confirming an optimistic Requeue or Steer ends the waiting
    // attempt immediately, while `Inbox::apply` stamped a fresh revision so no stale list or late
    // ticket reply can roll it back afterwards.
    if let Some((attempt, op)) = host.queue_ops().get(sid).and_then(|q| q.running()).map(|(a, o)| (a, o.clone())) {
        let confirmed = match op {
            Operation::Requeue { id: qid } => queued_now && qid == id,
            Operation::Steer { id: sid_op } => steered_now && sid_op == id,
            _ => false,
        };
        if confirmed {
            let now = host.clock();
            step_queue(host, sid, Event::Succeeded { attempt, now });
        }
    }
    sync_queue(host, sid, queued_now.then(|| id.to_owned()));
    settled || queued_now
}

/// Merges a server inbox snapshot whose read started at revision `since` into `sid`'s inbox,
/// ignoring stale replies from before `sid`'s inbox was pruned/recreated, preserving items touched
/// or tombstoned since `since`, and re-asserting an optimistic pose only when it was still current
/// right before `merge_listed` and `merge_listed` itself displaced it.
pub fn inbox_listed(host: &mut dyn QueueHost, sid: &str, rows: &[serde_json::Value], since: u64) {
    if !host.inboxes().get(sid).map_or(since == 0, |ib| ib.accepts_listing(since)) {
        return;
    }
    let inflight = host
        .queue_ops()
        .get(sid)
        .and_then(|q| q.running().zip(q.admitted_pose()))
        .map(|((a, o), (_, pose))| (a, o.clone(), pose.clone()));
    let rewrite_live = inflight.as_ref().is_some_and(|(a, _, _)| host.queue_runs().has(sid, *a));
    let already_delivered = |id: &str| host.transcripts().get(sid).is_some_and(|t| t.contains_id(id));
    let mut keep_steer_edit = None;
    if rewrite_live
        && let Some((_, Operation::Edit(e), _)) = &inflight
        && e.delivery == Delivery::Steer
        && !already_delivered(&e.moved_id)
    {
        keep_steer_edit = Some(InboxItem {
            id: e.moved_id.clone(),
            text: e.text.clone(),
            delivery: Delivery::Steer,
            files: e.prompt.files.clone(),
        });
    }
    let mut updated_pose_rev = None;
    let (dropped, ids) = {
        let inbox = host.inboxes_mut().entry(sid.to_owned()).or_default();
        let pose_was_current = inflight.as_ref().is_some_and(|(_, _, pose)| match pose {
            AdmittedPose::Delivery { id, mutation_rev, .. } => {
                inbox.item_revision(id) == Some(*mutation_rev)
            }
            AdmittedPose::InsertedSteerEdit { moved_id, mutation_rev } => {
                inbox.item_revision(moved_id) == Some(*mutation_rev)
            }
        });
        let dropped = inbox.merge_listed(rows, since);
        // Only rows this snapshot actually wrote prove admission. Locally retained
        // prompts and optimistic poses are not server acknowledgements.
        let ids: Vec<_> = inbox.items.iter()
            .filter(|item| inbox.item_revision(&item.id) == Some(since))
            .map(|item| item.id.clone())
            .collect();
        if pose_was_current
            && let Some((attempt, _, pose)) = &inflight
        {
            match pose {
                AdmittedPose::Delivery { id, previous, mutation_rev, .. }
                    if inbox.item_revision(id) != Some(*mutation_rev) =>
                {
                    let target = match previous {
                        Delivery::Queue => Delivery::Steer,
                        Delivery::Steer => Delivery::Queue,
                    };
                    if inbox.items.iter().any(|i| i.id == *id) {
                        inbox.set_delivery(id, target);
                        updated_pose_rev = inbox.item_revision(id).map(|r| (*attempt, r));
                    }
                }
                AdmittedPose::InsertedSteerEdit { moved_id, mutation_rev }
                    if inbox.item_revision(moved_id) != Some(*mutation_rev) =>
                {
                    if let Some(item) = keep_steer_edit {
                        inbox.upsert(item);
                        updated_pose_rev = inbox.item_revision(moved_id).map(|r| (*attempt, r));
                    }
                }
                _ => {}
            }
        }
        (dropped, ids)
    };
    if let (Some((attempt, rev)), Some(q)) = (updated_pose_rev, host.queue_ops_mut().get_mut(sid)) {
        q.update_admitted_revision(attempt, rev);
    }
    let kept = host.send_failed().map(|sf| sf.unsent().keep_in_inbox(sid, dropped)).unwrap_or_default();
    if !kept.is_empty() {
        let inbox = host.inboxes_mut().entry(sid.to_owned()).or_default();
        for item in kept {
            if !inbox.items.iter().any(|i| i.id == item.id) {
                inbox.upsert(item);
            }
        }
    }
    finish_inbox(host, sid, InboxChange::Changed);
    host.on_peer_touch();
    if let Some(sf) = host.send_failed_mut() {
        #[cfg(target_arch = "wasm32")] { send_failed::split_bridge::judge_sends_by_inbox(sf, sid, &ids); send_failed::split_bridge::check_sends(sf); }
        #[cfg(not(target_arch = "wasm32"))] { send_failed::judge_sends_by_inbox(sf, sid, &ids); send_failed::check_sends(sf); }
    }
    transfer::reconcile(host, sid);
    sync_queue(host, sid, None);
}

pub(crate) fn sync_queue(host: &mut dyn QueueHost, sid: &str, show: Option<String>) {
    if let Some(queue) = host.queue_ops().get(sid) {
        let ids = host.inboxes().get(sid).map(|i| i.queued().map(|i| i.id.clone()).collect()).unwrap_or_default();
        let delivered = queue.doubted().is_some_and(|d| host.transcripts().get(sid).is_some_and(|t| t.messages.iter().any(|m| m.id() == d)));
        step_queue(host, sid, Event::Synced { ids, delivered, show });
        if host.queue_ops().get(sid).is_some_and(super::machine::Queue::is_prunable)
            && !host.queue_runs().has_session(sid)
        {
            host.queue_ops_mut().remove(sid);
        }
    }
    let current_rows = super::edit::rows(host, sid);
    host.queue_reveals().retain_session_rows(sid, &current_rows, host.queue_ops().get(sid));
    host.on_inbox_changed(sid);
}

/// Reconciles `sid`'s shared inbox when `session.user.message` or `session.prompted` delivers
/// `id` into the transcript ahead of `session.inbox.delivered`.
pub fn prompt_delivered(host: &mut dyn QueueHost, sid: &str, id: &str) -> Option<InboxItem> {
    let removed = host.inboxes_mut().get_mut(sid).and_then(|i| i.remove(id));
    if let Some(item) = &removed {
        if !item.files.is_empty() {
            model::set_user_files(id, item.files.clone());
        }
        model::forget_inbox_payload(id);
    }
    transfer::reconcile(host, sid);
    removed
}

/// Window-local counterpart to [`prompt_delivered`].
pub fn prompt_delivered_landed(host: &mut dyn QueueHost, sid: &str, id: &str, had_inbox: bool) {
    if !id.is_empty()
        && let Some(sf) = host.send_failed_mut()
    {
        #[cfg(target_arch = "wasm32")] send_failed::split_bridge::accept_send(sf, id);
        #[cfg(not(target_arch = "wasm32"))] send_failed::accept_send(sf, id);
    }
    transfer::reconcile(host, sid);
    if had_inbox || host.queue_ops().contains_key(sid) {
        sync_queue(host, sid, None);
    }
}

/// A fetched page that already has a prompt means its delivery event was missed.
pub fn settle_inbox(host: &mut dyn QueueHost, session: &str, fetched: &[String]) {
    let mut removed = false;
    if let Some(inbox) = host.inboxes_mut().get_mut(session) {
        removed = inbox.retain_items(|i| !fetched.contains(&i.id));
        inbox.settle_notices(|id| fetched.iter().any(|f| f == id));
        inbox.take_notice_effects();
    }
    transfer::reconcile(host, session);
    if removed && host.queue_ops().contains_key(session) {
        sync_queue(host, session, None);
    }
}
