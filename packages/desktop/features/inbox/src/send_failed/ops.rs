//! Outbox state transitions, write-failure verdicts, delivery receipt polling, and retry/edit
//! handlers for [`super::SendFailedHost`].
//!
//! Extracted from `send_failed/mod.rs` so `wasm32` builds can route these entrypoints through
//! [`super::split_bridge`] while native builds re-export them directly.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use opencode_kit::async_task::AsyncLatest;
use opencode_kit::model::{Delivery, InboxItem, Message, Transcript};
use opencode_kit::wire_error::WireError;

use super::machine::{self, Effect, Event, Found, Verdict};
use super::{Check, Phase, Retry, SendFailedHost, Sent, SlowSend, State, outbox, reason, receipt, store};

/// Steps prompt `id`'s machine and carries out what it says.
pub(super) fn step_send(host: &mut dyn SendFailedHost, id: &str, event: Event) -> bool {
    let (before, after, effects) = {
        let Some(s) = host.unsent_mut().get_mut(id) else { return false };
        let before = s.result();
        let effects = machine::step(s, event);
        let after = s.result();
        (before, after, effects)
    };
    let changed = !effects.is_empty();
    for effect in effects {
        send_effect(host, id, effect);
    }
    if let Some(result) = after.filter(|r| before != Some(*r)) {
        host.on_send_result(id, result);
    }
    changed
}

fn send_effect(host: &mut dyn SendFailedHost, id: &str, effect: Effect) {
    match effect {
        Effect::Save => {
            if let Some(op) = host.unsent_mut().persist_op(id, None) {
                host.with_storage(op);
            }
        }
        Effect::Check => check_sends(host),
        Effect::Defer => outbox::defer_outbox(host),
        Effect::Outbox => {
            if let Some(session) = host.unsent().get(id).map(|s| s.session.clone())
                && let Some(i) = host.inboxes_mut().get_mut(&session)
            {
                i.remove(id);
            }
            outbox::show_outbox(host);
        }
        Effect::ShowFailed => fail_send(host, id),
        Effect::Restore => outbox::restore_rejection(host, id),
        Effect::Run(action) => outbox::run_outbox_action(host, id, action),
        Effect::Accepted { late } => {
            if let Some(session) = host.unsent().get(id).filter(|s| s.journaled).map(|s| s.session.clone()) {
                opencode_platform::telemetry::send_receipt(&session, id, "accepted", 0);
                host.unsent_mut().retry = Retry::Ready;
            }
            if late { host.toast_say(opencode_i18n::t!("rune.sendFailed.alreadySent.title").into(), opencode_i18n::t!("rune.sendFailed.alreadySent.description").into()); }
        }
        Effect::Slow => {}
    }
}

/// A prompt write's error (`Incoming::SendFailed`).
pub(super) fn send_failed(host: &mut dyn SendFailedHost, id: &str, error: &WireError) -> bool {
    let (why, verdict) = {
        let Some(sent) = host.unsent().get(id) else { return false };
        if sent.phase == Phase::Accepted {
            return true;
        }
        opencode_kernel::diag_eprintln!("opencode-rune: prompt send failed: {error}");
        let why = if error.is_skill_load_error() {
            error.message().map(str::to_owned).unwrap_or_else(|| reason::words(error).to_owned())
        } else {
            reason::words(error).to_owned()
        };
        if sent.journaled {
            let code = error.status();
            opencode_platform::telemetry::send_receipt(&sent.session, id, "write failed", code.unwrap_or(0));
            let not_started = match sent.operation {
                outbox::Operation::Start(_) => error.method == "POST" && error.path == "/api/session",
                outbox::Operation::Worktree { .. } | outbox::Operation::Revert => false,
                _ => true,
            };
            let verdict = if error.is_skill_load_error() || code.is_some_and(|n| (400..500).contains(&n) && !matches!(n, 408 | 425 | 429)) {
                Verdict::Rejected
            } else if code.is_none() && error.failed_for_sure() && not_started {
                Verdict::Unsent
            } else {
                Verdict::Lost
            };
            (why, verdict)
        } else {
            (why, if error.failed_for_sure() { Verdict::Unsent } else { Verdict::Lost })
        }
    };
    step_send(host, id, Event::WriteFailed { why, verdict });
    true
}

/// A successful read or reconnect retries receipts, with one bounded batch per session.
pub(super) fn check_sends(host: &mut dyn SendFailedHost) {
    start_checks(host, true);
}

/// Pumping must not queue another check every frame while this session's read is out.
pub(super) fn check_sends_if_idle(host: &mut dyn SendFailedHost) {
    start_checks(host, false);
}

fn start_checks(host: &mut dyn SendFailedHost, again: bool) {
    let Some(server) = host.live_server() else { return };
    let mut sessions: HashMap<String, Vec<String>> = HashMap::new();
    for s in &host.unsent().sent {
        if s.state() == State::Unconfirmed {
            sessions.entry(s.session.clone()).or_default().push(s.id.clone());
        }
    }
    let waker = host.waker().unwrap_or_else(|| Arc::new(|| {}));
    for (session, ask) in sessions {
        if let Some(check) = host.unsent_mut().checks.get_mut(&session)
            && let Check::Checking { again: queued } = &mut check.phase
        {
            *queued |= again;
            continue;
        }
        let pending = host.inboxes_mut().entry(session.clone()).or_default().begin_background_read();
        let check = host.unsent_mut().checks.entry(session.clone()).or_default();
        let server = server.clone();
        let ready = Arc::new(AtomicBool::new(false));
        let ready_wake = Arc::clone(&ready);
        let wake_inner = waker.clone();
        let notify: rune::Waker = Arc::new(move || {
            ready_wake.store(true, Ordering::Release);
            wake_inner();
        });
        check.phase = Check::Checking { again: false };
        check.ready = ready;
        check.receipts = AsyncLatest::new(notify);
        check.receipts.request(ask, move |ask| async move {
            receipt::read_batch(&server, &session, ask, pending).await
        });
    }
}

/// Drains storage mail and completed delivery receipt checks. A slow session's read never
/// holds another session's receipts (or new prompts) behind it.
pub(super) fn poll_sends(host: &mut dyn SendFailedHost) -> bool {
    let mut changed = crate::queue::restore::retire_restores(host);
    changed |= outbox::take_mail(host);
    if host.unsent_untracked().checks.is_empty() {
        return changed;
    }
    let ready: Vec<_> = host.unsent_untracked().checks.iter()
        .filter_map(|(session, check)| check.receipts.take().map(|r| (session.clone(), r))).collect();
    let mut again = false;
    for (session, batch) in ready {
        again |= host.unsent_mut().checks.remove(&session).is_some_and(|c| matches!(c.phase, Check::Checking { again: true }));
        if host.inboxes().get(&session).is_some_and(|ib| ib.owns_background_read(&batch.read)) {
            apply_receipts(host, &session, batch);
        }
        changed = true;
    }
    if again { check_sends_if_idle(host); }
    changed
}

fn apply_receipts(host: &mut dyn SendFailedHost, session: &str, batch: receipt::Batch) {
    for (id, since, result) in batch.results {
        // A newer SSE receipt always wins over an older absent read.
        if !host.unsent().get(&id).is_some_and(|s| s.session == session && s.state() == State::Unconfirmed) {
            continue;
        }
        let found = match result {
            Ok(receipt::Receipt::Delivered(message)) => {
                if host.transcripts().contains_key(session) && let Some(t) = host.transcripts_mut().get_mut(session) {
                    t.merge(vec![*message]);
                }
                if let Some(inbox) = host.inboxes_mut().get_mut(session) { inbox.remove(&id); }
                Found::Arrived
            }
            Ok(receipt::Receipt::Admitted(items)) => {
                let Some(inbox) = host.inboxes_mut().get_mut(session) else { continue };
                if !inbox.accepts_listing(since) { continue; }
                let dropped = inbox.merge_listed(&items, since);
                let admitted = inbox.item_revision(&id) == Some(since);
                let kept = host.unsent().keep_in_inbox(session, dropped);
                if !kept.is_empty() && let Some(inbox) = host.inboxes_mut().get_mut(session) {
                    for item in kept { inbox.upsert(item); }
                }
                if admitted { admitted_send(host, &id); }
                continue;
            }
            Ok(receipt::Receipt::Missing) => Found::Missing,
            Err(error) if error.status() == Some(404) => Found::NoSession,
            Err(error) => {
                opencode_kernel::diag_eprintln!("opencode-rune: prompt receipt unavailable: {error}");
                Found::Unknown(reason::words(&error))
            }
        };
        step_send(host, &id, Event::Checked(found));
    }
    if let Some(inbox) = host.inboxes_mut().get_mut(session) {
        inbox.end_background_read(batch.read);
    }
}

/// Positive evidence is usable even without a preceding reconnect, and from older pages.
/// Absence on a limited latest page is NOT evidence that an older prompt never arrived.
pub(super) fn judge_sends_by_page(host: &mut dyn SendFailedHost, _session: &str, messages: &[Message]) -> bool {
    messages.iter().fold(false, |changed, message| changed | accept_send(host, message.id()))
}

/// Marks any outbox prompt present in an inbox listing as admitted.
pub(super) fn judge_sends_by_inbox(host: &mut dyn SendFailedHost, session: &str, ids: &[String]) -> bool {
    ids.iter().fold(false, |changed, id| {
        let present = host.inboxes().get(session).is_some_and(|ib| ib.item_revision(id).is_some());
        changed | (present && admitted_send(host, id))
    })
}

fn move_to_inbox(host: &mut dyn SendFailedHost, sent: &Sent, skip_existing: bool) {
    host.remove_transcript_echo(&sent.session, &sent.id);
    let inbox = host.inboxes_mut().entry(sent.session.clone()).or_default();
    if skip_existing && inbox.items.iter().any(|item| item.id == sent.id) {
        return;
    }
    inbox.upsert(InboxItem {
        id: sent.id.clone(),
        text: sent.draft.text.clone(),
        files: sent.files.clone(),
        delivery: sent.prompt.as_ref().and_then(|p| p.delivery).unwrap_or(Delivery::Steer),
    });
}

/// An accepted follow-up still waits for the busy session. Move its offline echo
/// into the inbox until delivery; an already delivered message must never move back.
pub(super) fn admitted_send(host: &mut dyn SendFailedHost, id: &str) -> bool {
    let durable = host.unsent().durable(id);
    if let Some(sent) = durable
        && host.inboxes().get(&sent.session).is_some_and(|ib| {
            ib.item_revision(id).is_none() && ib.tombstone_revision(id).is_some()
        })
    {
        // A direct write acknowledgement can settle the send after removal,
        // but cannot put it back in the inbox or start a queue-first reorder.
        return accept_send(host, id);
    }
    let first_op = durable
        .and_then(|s| s.operation.first_after().map(|after| (s.session.clone(), after.to_vec())));
    let synced = first_op.as_ref().is_some_and(|(session, _)| host.inboxes().get(session).is_some_and(|i| i.synced));
    if let Some(s) = host.unsent().durable(id).filter(|s| s.inbox).cloned() {
        move_to_inbox(host, &s, true);
    }
    let changed = accept_send(host, id);
    if let Some((session, after)) = first_op {
        host.on_admitted_first(&session, id, after, !synced);
    }
    changed
}

/// A server cancellation is final. Delete the journal row and local echo now,
/// so even a pending Missing receipt has no send left to retry.
pub(super) fn drop_cancelled(host: &mut dyn SendFailedHost, session: &str, id: &str) -> bool {
    let log = host.unsent_untracked();
    if id.is_empty() || log.get(id).is_some_and(|s| s.session != session) {
        return false;
    }
    let loading = log.is_reading();
    let tracked = log.durable(id);
    let deleting = tracked.is_some_and(|s| s.row == store::Row::Written);
    let removed = tracked.is_some() && outbox::take_from_outbox(host, id).is_some();
    if loading {
        store::cancel_loading(host, id, deleting);
    }
    removed
}

/// Marks prompt `id` as admitted by the server.
pub(super) fn accept_send(host: &mut dyn SendFailedHost, id: &str) -> bool {
    step_send(host, id, Event::Admitted)
}

/// Shows prompt `id` as failed where it was: out of the inbox, its bubble in the timeline.
fn fail_send(host: &mut dyn SendFailedHost, id: &str) {
    let Some(sent) = host.unsent().get(id).cloned() else { return };
    if let Some(i) = host.inboxes_mut().get_mut(&sent.session) { i.remove(id); }
    let has_t = host.transcripts().contains_key(&sent.session) && !host.is_transcript_cold(&sent.session);
    let show_new = host.is_session_here(&sent.session) && (sent.creates() || host.is_session_starting(&sent.session));
    if (has_t || show_new) && !host.transcripts().get(&sent.session).is_some_and(|t| t.contains_id(id)) {
        let t = host.transcripts_mut().entry(sent.session.clone()).or_insert_with(|| Transcript::new(sent.session.clone(), vec![]));
        t.messages.push(Message::User { id: id.into(), text: sent.draft.text.clone().into() });
        t.bump_structural_rev();
    }
    host.retain_echoes_without(id);
    if !sent.journaled {
        host.toast_fail(opencode_i18n::t!("prompt.toast.promptSendFailed.title").into(), reason::localize(sent.why()).into());
    }
}

/// Retry on a local prompt that failed: the same request, under its own id.
pub(super) fn retry_send(host: &mut dyn SendFailedHost, id: &str) {
    let Some(sent) = host.unsent().get(id).filter(|s| s.state() == State::Failed).cloned() else { return };
    let Some(prompt) = sent.prompt.clone() else { return };
    let write = host.send_write(&sent.session, prompt);
    if !host.is_fixture() && !host.write(write) {
        return;
    }
    if sent.inbox {
        move_to_inbox(host, &sent, false);
    }
    let by = host.peer_token();
    host.unsent_mut().note(Sent { phase: Phase::Sending { by, then: None, handoff: 0, slow: SlowSend::Unstamped }, ..sent });
}

/// Moves a local failed prompt back into an empty composer for editing.
pub(super) fn edit_failed_send(host: &mut dyn SendFailedHost, id: &str) {
    let Some(sent) = host.unsent().get(id).filter(|s| s.state() == State::Failed).cloned() else { return };
    if !host.is_session_here(&sent.session) || !host.composer().text.is_empty() || host.composer_has_attachments() {
        return;
    }
    outbox::restore_draft(host, sent);
    host.composer_mut().focused = true;
}
