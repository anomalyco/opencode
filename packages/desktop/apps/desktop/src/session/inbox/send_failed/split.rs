//! Unloaded `wasm32` (`rune_wasm_split`) handlers and fallback UI for `opencode-feature-inbox`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)` so `main.wasm` can keep
//! `s.inboxes` synchronized, probe persisted outbox metadata read-only, render compact loading or
//! retry chrome, and queue/guard interactive requests while `#[rune::split("inbox")]` loads — all
//! without coercing `&App` to `&dyn QueueHost` or `&dyn SendFailedHost`.

use std::hash::{Hash, Hasher};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use opencode_feature_inbox::queue::{Removed, machine};
use opencode_feature_inbox::send_failed::{Phase, SendFailedHost, Sent};
use opencode_i18n::t;
use opencode_kit::client::{Prompt, Write};
use opencode_kit::model::{self, Delivery, InboxChange, InboxItem, Message, NoticeEffect};
use opencode_kit::wire_error::WireError;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::prompt_history::Entry;
use opencode_ui::style::{UI_MED, UI_SMALL, dock_w};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Key, KeyEvent, Tracked, Transition, Tx, col, row, text};
use rustc_hash::FxHasher;

use crate::jobs::Apply;
use crate::queue::split::lazy::{
    ItemOp, PendingAction, PendingDraft, PendingFirst, PendingItem, PendingOutboxAction,
    PendingReorder, PendingReplayStart, PendingSend, PendingSendFailed, PendingSendId,
    PendingUnwithdraw, SendOp, is_stale, push_non_send, reload_or_toast, request_load, retry_load,
    take_pending_send,
};
use crate::queue::split::{INBOX_SPLIT, ready_module};
use crate::queue::{QUEUE_OPS, QueueHost};
use crate::servers::runtime::same_peer_key;
use crate::surfaces::split::{
    ActionOrigin, LoadPhase, MAX_PENDING_ACTIONS, reload_browser_page, skeleton_bar,
    toast_load_failure,
};
use crate::{App, Route, Source};

fn is_journalable_write(w: &Write) -> bool {
    matches!(
        w,
        Write::Send { .. }
            | Write::StartAs { .. }
            | Write::StartInNewWorktree { .. }
            | Write::SendFromRevert { .. }
    )
}

pub(crate) fn composer_fingerprint(s: &App) -> u64 {
    let mut h = FxHasher::default();
    let entry = Entry::of(Tracked::untracked(&s.composer));
    entry.text.hash(&mut h);
    entry.pills.len().hash(&mut h);
    let attach = &s.composer_ext.attach;
    attach.files.len().hash(&mut h);
    for f in &attach.files {
        (f.name.as_str(), f.mime.as_str(), f.bytes.len()).hash(&mut h);
    }
    attach.paths.len().hash(&mut h);
    for p in &attach.paths {
        (p.name.as_str(), p.path.as_str(), p.mime.as_str()).hash(&mut h);
    }
    attach.context.len().hash(&mut h);
    if let Some(q) = s.kernel.slots.try_untracked(&crate::quote::QUOTE) {
        q.items.len().hash(&mut h);
        for item in &q.items {
            item.key.hash(&mut h);
        }
    }
    if let Some(menu) = s.kernel.slots.try_untracked(&crate::add_menu::ADD_MENU) {
        menu.shell().hash(&mut h);
    }
    h.finish()
}

fn composer_empty(s: &App) -> bool {
    s.composer.text.is_empty()
        && !s.composer_ext.attach.any()
        && !s.has_any_draft_blobs()
        && !s.kernel.slots.get(&crate::quote::QUOTE).any()
        && crate::session::composer::secrets::capture(s).is_empty()
}

pub(crate) fn restore_draft_lite(s: &mut App, sent: Sent) {
    s.composer_ext.attach.echoes.retain(|e| e.1 != sent.id);
    s.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).remove(&sent.draft, false);
    if !composer_empty(s) {
        return;
    }
    let caret = sent.draft.text.len();
    sent.draft.put(&mut s.composer, caret);
    for f in sent.files {
        s.composer_ext.attach.add(f);
    }
    for p in sent.paths {
        s.composer_ext.attach.add_path(p);
    }
    if let Some(prompt) = sent.prompt {
        for quote in prompt.comments {
            s.kernel.slots.get_mut(&crate::quote::QUOTE).push(quote);
        }
        if !prompt.secrets.is_empty() {
            let key = crate::session::composer::secrets::scope_key(s);
            crate::session::composer::secrets::restore_for(s, key, prompt.secrets);
        }
    }
}

pub(crate) fn restore_draft_if_empty(s: &mut App, session: &str, sent: Sent) -> bool {
    let here = matches!(
        Tracked::untracked(&s.route),
        Route::Session { server, id }
            if id == session && same_peer_key(server, s.checkout.active_untracked())
    );
    if !here || !composer_empty(s) {
        return false;
    }
    restore_draft_lite(s, sent);
    true
}

/// Probes IndexedDB/storage metadata in read-only mode so an empty outbox never downloads `inbox`.
fn probe_outbox_non_empty(base: String, on_hit: impl FnOnce() + Send + 'static) {
    opencode_storage::with_storage(Box::new(move |storage| {
        if let Some(rows) = storage.outbox().rows(&base) {
            if !rows.is_empty() {
                on_hit();
            }
            return;
        }
        let base_inner = base;
        storage.outbox().load(Some(Box::new(move || {
            opencode_storage::with_storage(Box::new(move |storage| {
                if storage.outbox().rows(&base_inner).is_some_and(|rows| !rows.is_empty()) {
                    on_hit();
                }
            }));
        })));
    }));
}

fn finish_inbox_lite(s: &mut App, sid: &str, change: InboxChange) -> bool {
    let seen: Vec<String> = match (s.inboxes.get(sid), s.transcripts.get(sid)) {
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
        let Some(inbox) = s.inboxes.get_mut(sid) else { return false };
        if !seen.is_empty() {
            inbox.retain_items(|i| !seen.iter().any(|id| id == &i.id));
            inbox.settle_notices(|id| seen.iter().any(|x| x == id));
            for id in &seen {
                model::forget_inbox_payload(id);
            }
        }
        inbox.take_notice_effects()
    };
    let notices = !delivered.is_empty();
    for NoticeEffect::ToTranscript(n) in delivered {
        if let Some(t) = s.transcripts.get_mut(sid) && !t.contains_id(&n.id) {
            t.messages.push(Message::Notice(n));
        }
    }
    match change {
        InboxChange::None => notices,
        InboxChange::Changed => true,
        InboxChange::Delivered(item) => {
            if !item.files.is_empty() {
                model::set_user_files(&item.id, item.files);
            }
            if let Some(t) = s.transcripts.get_mut(sid) && !t.contains_id(&item.id) {
                t.messages.push(Message::User { id: item.id, text: item.text.into() });
            }
            true
        }
    }
}

pub(crate) fn open_outbox(s: &mut App) {
    let key = s.checkout.active_untracked().clone();
    let live_send = matches!(Tracked::untracked(&s.source), Source::Live { allow_send: true, .. });
    let base = if live_send && s.persists() { SendFailedHost::outbox_server(s) } else { None };
    let probe = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
        if live_send && !st.lazy.opened_outbox.iter().any(|k| same_peer_key(k, &key)) {
            st.lazy.opened_outbox.push(key.clone());
        }
        base.and_then(|base| {
            if st.lazy.probed_outbox.iter().any(|(k, b)| same_peer_key(k, &key) && b == &base) {
                None
            } else {
                st.lazy.probed_outbox.push((key, base.clone()));
                Some((base, Arc::clone(&st.lazy.probe_hit), st.lazy.schedule_poll.clone()))
            }
        })
    };
    if let Some((base, hit, schedule)) = probe {
        let deliver = Mutex::new(s.deliverer());
        probe_outbox_non_empty(base, move || {
            hit.store(true, Ordering::Release);
            if let Some(sched) = schedule {
                sched();
            } else {
                let job: Apply = Box::new(|app: &mut App, tx: &mut Tx| {
                    if ready_module(app).is_none() {
                        request_load(app, false, false, Some(tx));
                    }
                });
                match deliver.lock() {
                    Ok(send) => send(job),
                    Err(poisoned) => (poisoned.into_inner())(job),
                }
            }
        });
    }
}

pub(crate) fn enqueue_start(s: &mut App, sent: Sent, write: &Write) -> bool {
    if !is_journalable_write(write) { return false; }
    if is_stale(s) {
        toast_load_failure(s, "Outbox", true);
        return false;
    }
    if matches!(Tracked::untracked(&s.route), Route::Draft(_))
        && sent.draft == Entry::of(Tracked::untracked(&s.composer))
    {
        s.sync_history();
        let req = PendingReplayStart { origin: ActionOrigin::capture(s), draft_fp: composer_fingerprint(s) };
        let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
        st.lazy.pending.retain(|a| !matches!(a, PendingAction::ReplayStart(_)));
        push_non_send(&mut st.lazy.pending, PendingAction::ReplayStart(Box::new(req)));
    }
    request_load(s, true, true, None);
    false
}

pub(crate) fn enqueue_prompt(s: &mut App, sent: Sent, write: Write) -> bool {
    if matches!(write, Write::StartAs { .. } | Write::StartInNewWorktree { .. }) {
        return enqueue_start(s, sent, &write);
    }
    if !is_journalable_write(&write) { return false; }
    queue_send(s, sent, write, false, false)
}

fn queue_send(s: &mut App, sent: Sent, write: Write, admitted: bool, first: bool) -> bool {
    if is_stale(s) {
        toast_load_failure(s, "Outbox", true);
        return false;
    }
    if s.kernel.slots.try_untracked(&INBOX_SPLIT).is_some_and(|st| st.lazy.pending.len() >= MAX_PENDING_ACTIONS) {
        toast_load_failure(s, "Outbox", false);
        return false;
    }
    let mut placeholder = sent.clone();
    placeholder.journaled = true;
    placeholder.phase = Phase::Waiting { why: String::new() };
    let id = sent.id.clone();
    s.unsent.note(placeholder);
    s.sync_history();
    let entry = PendingSend {
        origin: ActionOrigin::capture(s),
        server: s.checkout.active_untracked().clone(),
        sent,
        write,
        admitted,
        first,
    };
    let st = s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT);
    st.lazy.last_sent_id = Some(id);
    st.lazy.pending.push_back(PendingAction::Send(Box::new(entry)));
    request_load(s, true, true, None);
    true
}

pub(crate) fn admit_with(s: &mut App, sid: &str, mut prompt: Prompt, delivery: Delivery, first: bool) -> bool {
    prompt.delivery = Some(delivery);
    let id = prompt.id.clone().unwrap_or_default();
    let files = s.composer_ext.attach.files.clone();
    let item = InboxItem {
        id: id.clone(),
        text: prompt.display_text.clone().unwrap_or_else(|| prompt.text.clone()),
        delivery,
        files: files.clone(),
    };
    let sent = Sent::new(sid, &id, Entry::of(&s.composer), files, prompt.attachments.clone(), true).with_prompt(&prompt);
    let write = s.send_write(sid, prompt);
    let journaled = s.can_write();
    if journaled {
        let paths = sent.paths.clone();
        if !is_journalable_write(&write) || !queue_send(s, sent, write, true, first) {
            s.composer_ext.attach.paths.extend(paths);
            return false;
        }
    } else {
        let is_fixture = matches!(*s.source, Source::Fixture);
        if !is_fixture && !s.write(write) { return false; }
        s.unsent.note(sent);
        s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.last_sent_id = Some(id.clone());
    }
    model::set_user_files(&id, std::mem::take(&mut s.composer_ext.attach.files));
    model::set_user_comments(&id, s.kernel.slots.get_mut(&crate::quote::QUOTE).take());
    s.clear_line_comments(sid);
    s.inboxes.entry(sid.to_owned()).or_default().upsert(item);
    s.composer.clear();
    if delivery == Delivery::Steer {
        s.steered(sid, &id);
    } else if first && !journaled {
        first_queued(s, sid, &id, Vec::new(), false);
    } else if delivery == Delivery::Queue {
        request_load(s, false, false, None);
    }
    true
}

pub(crate) fn apply_inbox(s: &mut App, ty: &str, data: &serde_json::Value, sid: &str) -> bool {
    let settled = if ty == "session.inbox.enqueued"
        && data["item"]["type"] == "user"
        && let Some(id) = data["inboxID"].as_str()
        && (s.unsent.state(id).is_some() || matches!(*s.source, Source::Fixture))
    {
        s.prompt_accepted(sid, id)
    } else if ty == "session.inbox.cancelled" && let Some(id) = data["inboxID"].as_str() {
        let dropped = take_pending_send(s, id).is_some();
        if dropped { let _ = s.unsent.take(id); }
        dropped
    } else {
        false
    };
    if ty != "session.inbox.enqueued" {
        let id = data["inboxID"].as_str().unwrap_or("");
        if ty == "session.inbox.delivered" { model::forget_inbox_payload(id); }
        let relevant = s.inboxes.get(sid).is_some_and(|ib| {
            ib.items.iter().any(|i| i.id == id)
                || ib.waiting_notices().any(|n| n.id == id)
                || ib.compaction.as_deref() == Some(id)
                || (!id.is_empty() && ib.has_pending_list_read() && matches!(ty, "session.inbox.cancelled" | "session.inbox.delivered"))
        });
        if !relevant { return settled; }
    }
    let change = s.inboxes.entry(sid.to_owned()).or_default().apply(ty, data);
    let finished = finish_inbox_lite(s, sid, change);
    let queued = (ty == "session.inbox.enqueued" && data["item"]["type"] == "user" && Delivery::parse(&data["item"]["delivery"]) == Some(Delivery::Queue))
        || (ty == "session.inbox.delivery.changed" && Delivery::parse(&data["delivery"]) == Some(Delivery::Queue));
    if queued { request_load(s, false, false, None); }
    finished || settled
}

pub(crate) fn inbox_landed(s: &mut App, ty: &str, data: &serde_json::Value, sid: &str) -> bool {
    let id = data["inboxID"].as_str().unwrap_or("");
    let settled = match ty {
        "session.inbox.enqueued" => send_id_op(s, id, SendOp::Admitted),
        "session.inbox.delivered" => send_id_op(s, id, SendOp::Accept),
        _ => false,
    };
    let queued_now = !id.is_empty()
        && ((ty == "session.inbox.delivery.changed" && Delivery::parse(&data["delivery"]) == Some(Delivery::Queue))
            || (ty == "session.inbox.enqueued" && data["item"]["type"] == "user" && Delivery::parse(&data["item"]["delivery"]) == Some(Delivery::Queue)));
    if queued_now { request_load(s, false, false, None); }
    crate::rewind::inbox_changed(s, sid);
    settled || queued_now
}

pub(crate) fn inbox_listed(s: &mut App, sid: &str, rows: &[serde_json::Value], since: u64) {
    if !s.inboxes.get(sid).map_or(since == 0, |ib| ib.accepts_listing(since)) { return; }
    let (dropped, ids) = {
        let ib = s.inboxes.entry(sid.to_owned()).or_default();
        let dropped = ib.merge_listed(rows, since);
        let ids: Vec<String> = ib.items.iter().filter(|i| ib.item_revision(&i.id) == Some(since)).map(|i| i.id.clone()).collect();
        (dropped, ids)
    };
    let kept = s.unsent.keep_in_inbox(sid, dropped);
    if !kept.is_empty() {
        let ib = s.inboxes.entry(sid.to_owned()).or_default();
        for item in kept { if !ib.items.iter().any(|i| i.id == item.id) { ib.upsert(item); } }
    }
    let _ = finish_inbox_lite(s, sid, InboxChange::Changed);
    crate::windows::peer::touch(s);
    let _ = judge_sends_by_inbox(s, sid, &ids);
    let has_queued = Tracked::untracked(&s.inboxes).get(sid).is_some_and(|ib| ib.queued().next().is_some());
    if has_queued || Tracked::untracked(&s.unsent).session_ids().next().is_some() {
        request_load(s, false, false, None);
    }
    crate::rewind::inbox_changed(s, sid);
}

pub(crate) fn prompt_delivered(s: &mut App, sid: &str, id: &str) -> Option<InboxItem> {
    let removed = s.inboxes.get_mut(sid).and_then(|i| i.remove(id));
    if let Some(item) = &removed {
        if !item.files.is_empty() { model::set_user_files(id, item.files.clone()); }
        model::forget_inbox_payload(id);
    }
    removed
}

pub(crate) fn prompt_delivered_landed(s: &mut App, sid: &str, id: &str, had: bool) {
    if !id.is_empty() { let _ = send_id_op(s, id, SendOp::Accept); }
    if had || QueueHost::queue_ops(s).contains_key(sid) { crate::rewind::inbox_changed(s, sid); }
}

pub(crate) fn settle_inbox(s: &mut App, sid: &str, fetched: &[String]) {
    let mut removed = false;
    if let Some(ib) = s.inboxes.get_mut(sid) {
        removed = ib.retain_items(|i| !fetched.contains(&i.id));
        ib.settle_notices(|id| fetched.iter().any(|f| f == id));
        ib.take_notice_effects();
    }
    if removed && QueueHost::queue_ops(s).contains_key(sid) { crate::rewind::inbox_changed(s, sid); }
}

pub(crate) fn first_queued(s: &mut App, sid: &str, id: &str, after: Vec<String>, force: bool) {
    if is_stale(s) { return; }
    s.sync_history();
    let entry = PendingFirst { origin: ActionOrigin::capture_for_session(s, Some(sid)), server: s.checkout.active_untracked().clone(), session: sid.to_owned(), id: id.to_owned(), after, force };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::First(Box::new(entry)));
    request_load(s, false, false, None);
}

pub(crate) fn steer_first(s: &mut App, sid: &str) {
    let Some(first_id) = Tracked::untracked(&s.inboxes).get(sid).and_then(|ib| ib.queued().next()).map(|i| i.id.clone()) else { return };
    queue_item_op(s, sid, &first_id, ItemOp::SteerFirst, None);
}

pub(crate) fn queue_item_op(s: &mut App, sid: &str, id: &str, op: ItemOp, tx: Option<&mut Tx>) {
    if is_stale(s) { toast_load_failure(s, "Prompt queue", true); return; }
    s.sync_history();
    let entry = PendingItem { origin: ActionOrigin::capture_for_session(s, Some(sid)), session: sid.to_owned(), id: id.to_owned(), op };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::Item(Box::new(entry)));
    request_load(s, true, true, tx);
}

pub(crate) fn queue_draft_op(s: &mut App, sid: &str, id: &str, edit: bool, tx: Option<&mut Tx>) {
    if is_stale(s) { toast_load_failure(s, "Prompt queue", true); return; }
    s.sync_history();
    let entry = PendingDraft { origin: ActionOrigin::capture(s), session: sid.to_owned(), id: id.to_owned(), draft_fp: composer_fingerprint(s), edit };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::Draft(Box::new(entry)));
    request_load(s, true, true, tx);
}

pub(crate) fn edit_queued(s: &mut App, sid: &str, id: &str) -> bool {
    queue_draft_op(s, sid, id, true, None);
    false
}

pub(crate) fn reorder_queued(s: &mut App, sid: &str, ids: Vec<String>) {
    if is_stale(s) { toast_load_failure(s, "Prompt queue", true); return; }
    s.sync_history();
    let entry = PendingReorder { origin: ActionOrigin::capture_for_session(s, Some(sid)), session: sid.to_owned(), ids };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::Reorder(Box::new(entry)));
    request_load(s, true, true, None);
}

pub(crate) fn unwithdraw(s: &mut App, sid: &str, removed: Removed) {
    if is_stale(s) { toast_load_failure(s, "Prompt queue", true); return; }
    s.sync_history();
    let entry = PendingUnwithdraw { origin: ActionOrigin::capture_for_session(s, Some(sid)), server: s.checkout.active_untracked().clone(), session: sid.to_owned(), removed, draft_fp: composer_fingerprint(s) };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::Unwithdraw(Box::new(entry)));
    request_load(s, true, true, None);
}

pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let plain = !ev.mods.shift && !ev.mods.alt;
    if ev.key != Key::Up || !plain || !(ev.mods.cmd || ev.mods.ctrl) { return false; }
    let Route::Session { id: sid, .. } = Tracked::untracked(&s.route).clone() else { return false };
    let Some(first_id) = Tracked::untracked(&s.inboxes).get(&sid).and_then(|ib| ib.queued().next()).map(|i| i.id.clone()) else { return false };
    tx.instant();
    queue_draft_op(s, &sid, &first_id, true, Some(tx));
    true
}

pub(crate) fn send_failed(s: &mut App, id: &str, err: &WireError) -> bool {
    let Some(sent) = s.unsent.get(id) else { return false };
    if sent.phase == Phase::Accepted { return true; }
    if is_stale(s) { toast_load_failure(s, "Outbox", true); return true; }
    s.sync_history();
    let entry = PendingSendFailed { origin: ActionOrigin::capture(s), server: s.checkout.active_untracked().clone(), id: id.to_owned(), error: err.clone() };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::SendFailed(Box::new(entry)));
    request_load(s, true, true, None);
    true
}

pub(crate) fn send_id_op(s: &mut App, id: &str, op: SendOp) -> bool {
    if id.is_empty() { return false; }
    if take_pending_send(s, id).is_some() {
        if let Some(mut sent) = s.unsent.take(id) { sent.phase = Phase::Accepted; s.unsent.note(sent); }
        return true;
    }
    if s.unsent.get(id).is_none() || is_stale(s) { return false; }
    s.sync_history();
    let entry = PendingSendId { origin: ActionOrigin::capture(s), server: s.checkout.active_untracked().clone(), id: id.to_owned(), op };
    push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::SendId(Box::new(entry)));
    request_load(s, false, false, None);
    true
}

pub(crate) fn judge_sends_by_page(s: &mut App, msgs: &[Message]) -> bool {
    if Tracked::untracked(&s.unsent).session_ids().next().is_none() { return false; }
    let mut changed = false;
    for m in msgs {
        let hit = send_id_op(s, m.id(), SendOp::Accept);
        changed = changed || hit;
    }
    changed
}

pub(crate) fn judge_sends_by_inbox(s: &mut App, sid: &str, ids: &[String]) -> bool {
    if Tracked::untracked(&s.unsent).session_ids().next().is_none() { return false; }
    let mut changed = false;
    for id in ids {
        let present = Tracked::untracked(&s.inboxes).get(sid).is_some_and(|ib| ib.item_revision(id).is_some());
        if present {
            let hit = send_id_op(s, id, SendOp::Admitted);
            changed = changed || hit;
        }
    }
    changed
}

pub(crate) fn outbox_action(s: &mut App, id: &str, action: &str) {
    if action == "outbox-delete" && let Some(session) = take_pending_send(s, id) {
        let _ = s.unsent.take(id);
        if let Some(ib) = s.inboxes.get_mut(&session) { ib.remove(id); }
        SendFailedHost::remove_transcript_echo(s, &session, id);
        return;
    }
    if action == "outbox-retry" {
        if is_stale(s) {
            if !reload_browser_page() { toast_load_failure(s, "Outbox", true); }
            return;
        }
        request_load(s, true, true, None);
        return;
    }
    if is_stale(s) { toast_load_failure(s, "Outbox", true); return; }
    if s.unsent.durable(id).is_some() {
        s.sync_history();
        let entry = PendingOutboxAction { origin: ActionOrigin::capture(s), server: s.checkout.active_untracked().clone(), id: id.to_owned(), action: action.to_owned() };
        push_non_send(&mut s.kernel.slots.get_or_default_mut_untracked(&INBOX_SPLIT).lazy.pending, PendingAction::OutboxAction(Box::new(entry)));
        request_load(s, true, true, None);
    }
}

pub(crate) fn tick_outbox(s: &mut App, tx: &mut Tx) -> bool {
    let unsent = Tracked::untracked(&s.unsent);
    if unsent.session_ids().next().is_none() { return false; }
    if unsent.waiting_for_link() || unsent.slow_writes(*Tracked::untracked(&s.clock)) {
        request_load(s, false, false, Some(tx));
    }
    false
}

pub(crate) fn pump_outbox(s: &mut App) -> bool {
    if Tracked::untracked(&s.unsent).waiting_for_link() { request_load(s, false, false, None); }
    false
}

pub(crate) fn check_sends(s: &mut App) {
    if Tracked::untracked(&s.unsent).waiting_for_link() { request_load(s, false, false, None); }
}

pub(crate) fn show_outbox(s: &mut App) {
    if Tracked::untracked(&s.unsent).session_ids().next().is_some() { request_load(s, false, false, None); }
}

pub(crate) fn rows(s: &App, sid: &str) -> Vec<machine::Row> {
    let has_queued = s.inboxes.get(sid).is_some_and(|i| i.queued().next().is_some());
    if has_queued || s.kernel.slots.try_untracked(&QUEUE_OPS).is_some_and(|ops| ops.has(s, sid)) {
        let _ = s.kernel.slots.try_get(&INBOX_SPLIT);
    }
    Vec::new()
}

pub(crate) fn panel(s: &App, p: &Pal, sid: &str) -> El {
    let has_queued = s.inboxes.get(sid).is_some_and(|i| i.queued().next().is_some());
    let shell = col().key("queue").w_full().max_w(dock_w()).radius(10.0).clip_soft(0.0);
    if !has_queued { return shell.h(0.0); }
    let (phase, kick) = match s.kernel.slots.try_get(&INBOX_SPLIT) {
        Some(st) => (st.phase, st.phase == LoadPhase::Idle && !st.lazy.view_requested.replace(true)),
        None => (LoadPhase::Idle, true),
    };
    if kick {
        s.later(Box::new(|app: &mut App, tx: &mut Tx| {
            if ready_module(app).is_none() { request_load(app, false, false, Some(tx)); }
        }));
    }
    let inner = match phase {
        LoadPhase::Failed { stale } => {
            let (status, key, label, handler): (&'static str, &'static str, &'static str, fn(&mut App, &mut Tx)) = if stale {
                ("Update ready", "inbox-split-reload", t!("rune.plugins.reload"), reload_or_toast)
            } else {
                ("Couldn't load queue", "inbox-split-retry", t!("common.retry"), retry_load)
            };
            row()
                .key("queue-split-failed")
                .role("status")
                .label_static(status)
                .w_full()
                .h(33.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .child(text(status).font(UI_SMALL).color(p.muted).grow(1.0).shrink().min_w(0.0).truncate_fade())
                .child(action_button(p, key, label, handler))
        }
        LoadPhase::Idle | LoadPhase::Requested { .. } | LoadPhase::Initialized => row()
            .key("queue-split-loading")
            .role("status")
            .label_static(t!("common.loading"))
            .w_full()
            .h(33.0)
            .px(10.0)
            .center_y()
            .child(skeleton_bar(p, 160.0, 10.0, 0.55).grow(1.0).shrink().min_w(24.0)),
    };
    shell
        .role("list")
        .label_static(t!("rune.queue.label"))
        .mb(-12.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_in(p.border))
        .transition(Transition::none())
        .pt(6.0)
        .pb(18.0)
        .child(inner)
}

pub(crate) fn footer_version(s: &App, id: &str) -> u64 {
    if s.unsent.get(id).is_none() { return 0; }
    let tag = s.kernel.slots.try_get(&INBOX_SPLIT).map_or(0u64, |st| match st.phase {
        LoadPhase::Idle => 0,
        LoadPhase::Requested { .. } => 1,
        LoadPhase::Initialized => 2,
        LoadPhase::Failed { stale: false } => 3,
        LoadPhase::Failed { stale: true } => 4,
    });
    tag | 8
}

pub(crate) fn footer(s: &App, p: &Pal, id: &str) -> Option<El> {
    let sent = s.unsent.get(id)?;
    if matches!(sent.phase, Phase::Accepted | Phase::Preparing) { return None; }
    let phase = s.kernel.slots.try_get(&INBOX_SPLIT).map_or(LoadPhase::Idle, |st| st.phase);
    match phase {
        LoadPhase::Failed { stale } => {
            let (status, key, label, handler): (&'static str, &'static str, &'static str, fn(&mut App, &mut Tx)) = if stale {
                ("Update ready", "inbox-footer-reload", t!("rune.plugins.reload"), reload_or_toast)
            } else {
                ("Couldn't load", "inbox-footer-retry", t!("common.retry"), retry_load)
            };
            Some(
                with_prefixed_key("send-status-", id, |k| row().key(k))
                    .h(20.0)
                    .gap(8.0)
                    .center_y()
                    .child(text(status).font(UI_SMALL).color(p.faint))
                    .child(action_button(p, key, label, handler)),
            )
        }
        LoadPhase::Requested { .. } if sent.journaled && !sent.inbox && !sent.creates() => Some(
            with_prefixed_key("send-status-", id, |k| row().key(k))
                .h(20.0)
                .gap(8.0)
                .center_y()
                .child(text(t!("rune.sendFailed.sending")).font(UI_SMALL).color(p.faint)),
        ),
        _ => None,
    }
}

pub(crate) fn newest_send(s: &App, before: Option<&str>) -> Option<String> {
    s.kernel.slots.try_untracked(&INBOX_SPLIT)?.lazy.last_sent_id.as_ref().filter(|id| Some(id.as_str()) != before).cloned()
}

pub(crate) fn alternate_hint_fallback<H: QueueHost + 'static>(p: &Pal, room_key: &str, sm: bool, steer: bool, has_queue: bool) -> Option<El> {
    let word = if steer { t!("ui.promptInput.steer") } else { t!("ui.promptInput.queue") };
    let labels = opencode_ui::keymap::Bind::SubmitAlternate.keycaps();
    let keys = if labels.is_empty() { 0.0 } else { 6.0 + opencode_ui::keycap::chord_width(&labels, opencode_ui::keycap::Size::Sm) };
    let width = rune::text::measure(word, &[], UI_MED, None).0 + 12.0 + 10.0;
    let tier = rune::memo::layout_with(room_key, move |r| {
        if r[2] < width { 0u8 } else if sm && r[2] >= width + keys { 2u8 } else { 1u8 }
    })
    .unwrap_or(if sm { 2 } else { 1 });
    let shown = match tier { 0 => return None, 2 => labels, _ => Vec::new() };
    let hint = row()
        .key("alternate-delivery")
        .role("button")
        .label_static(word)
        .h(24.0)
        .px(6.0)
        .mr(10.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .transition(Transition::opacity())
        .on_press(|s: &mut H, tx: &mut Tx| QueueHost::submit_alternate(s, tx))
        .child(text(word).font(UI_MED).color(p.faint))
        .children((!shown.is_empty()).then(|| opencode_ui::keycap::chord(p, &shown, opencode_ui::keycap::Size::Sm, opencode_ui::keycap::Tone::Row)));
    Some(if has_queue {
        hint.help(word)
            .help_keys(opencode_ui::keymap::Bind::SubmitAlternate.keycaps())
            .help_row(t!("session.queue.first"))
            .help_keys(opencode_ui::keymap::Bind::SubmitFirst.keycaps())
            .help_above()
    } else if steer {
        hint.help(t!("ui.promptInput.steerHint")).help_above()
    } else {
        hint
    })
}

fn action_button(p: &Pal, key: &'static str, label: &'static str, on_press: fn(&mut App, &mut Tx)) -> El {
    row()
        .key(key)
        .role("button")
        .label_static(label)
        .help(label)
        .h(20.0)
        .px(6.0)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(on_press)
        .child(text(label).font(UI_SMALL).color(p.text))
}
