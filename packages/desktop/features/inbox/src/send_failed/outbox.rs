//! The outbox's way to the server: idempotent prompt admissions, each kept as a durable row
//! (`store.rs`) before its write can leave. The writer never sees a new ID until its complete
//! request and editable draft are committed. One outbox per server, shared by its windows: a
//! window that closes mid-send leaves its prompts to the others and to the next launch.

use std::cell::RefCell;
use std::collections::HashMap;

use opencode_kit::client::Write;
use opencode_kit::model::{Delivery, InboxItem, Message, Transcript};
use opencode_ui::prompt_history::Entry;

mod restore;
mod wake;

use self::restore::{edit_in_composer, matches_restored};
pub(super) use self::restore::restore_rejection;
pub use self::restore::{restore_draft, retry_restored};
pub(super) use super::machine::Operation;
use super::store::{self, Forward, Mail, Store};
use super::{AfterCheck, Event, Log, Phase, Retry, SendFailedHost, Sent, State, machine};

const MAX_LISTENED_TOKENS: usize = 64;
thread_local! { static LISTENED_TOKENS: RefCell<Vec<(u64, String)>> = const { RefCell::new(Vec::new()) }; }

fn note_listened(unsent: &Log, server: &str, token: u64) {
    if token != 0 {
        LISTENED_TOKENS.with_borrow_mut(|s| {
            if !s.iter().any(|(t, srv)| *t == token && srv == server) {
                if s.len() >= MAX_LISTENED_TOKENS { s.clear(); }
                s.push((token, server.to_owned()));
            }
        });
    }
    unsent.listened_token.set(Some(token));
}

fn ensure_listened(host: &dyn SendFailedHost, server: &str, token: u64) {
    let unsent = host.unsent_untracked();
    if token != 0 && LISTENED_TOKENS.with_borrow(|s| s.iter().any(|(t, srv)| *t == token && srv == server)) {
        unsent.listened_token.set(Some(token));
        return;
    }
    let Some(waker) = host.waker() else { return };
    store::listen(server, Some(waker));
    note_listened(unsent, server, token);
}

impl Log {
    /// Session IDs referenced by any entry currently retained in this outbox log.
    pub fn session_ids(&self) -> impl Iterator<Item = &str> {
        self.sent.iter().map(|s| s.session.as_str())
    }

    pub(super) fn get_mut(&mut self, id: &str) -> Option<&mut Sent> {
        let &i = self.index.get(id)?;
        self.sent.get_mut(i)
    }

    pub(super) fn reindex(&mut self) {
        if self.sent.is_empty() {
            self.index = HashMap::new();
            return;
        }
        self.index.clear();
        self.index.reserve(self.sent.len());
        for (i, s) in self.sent.iter().enumerate() {
            self.index.insert(s.id.clone(), i);
        }
    }

    pub(super) fn sort_by_seq(&mut self) {
        self.sent.sort_by_key(|s| s.seq);
        self.reindex();
    }

    pub(super) fn remove_entry(&mut self, id: &str) -> Option<Sent> {
        let &at = self.index.get(id)?;
        let s = self.sent.remove(at);
        self.reindex();
        Some(s)
    }

    /// Another window's outbox of the same server, joining this one (`windows::peer`): prompts
    /// this copy doesn't hold yet come in, keeping `Open` whenever either side already loaded
    /// this server's rows and merging any in-flight reads so nothing stays stuck in `Reading`.
    pub fn absorb(&mut self, from: Log) {
        self.restores.extend(from.restores);
        for s in from.sent {
            if !self.store.cancelled(&s.id) && !self.store.cancelled_session(&s.session) && !self.index.contains_key(&s.id) {
                self.index.insert(s.id.clone(), self.sent.len());
                self.sent.push(s);
            }
        }
        self.sent.retain(|s| !from.store.cancelled(&s.id) && !from.store.cancelled_session(&s.session));
        self.sort_by_seq();
        self.store.absorb(from.store);
        self.listened_token.set(None);
    }
}

/// The window's server's outbox: its stored prompts are read on the storage thread, after
/// the first frame, and come in through [`super::poll_sends`].
pub fn open_outbox(host: &mut dyn SendFailedHost) {
    if !host.live_allow_send() { return; }
    let Some(server) = host.live_server() else { return };
    let live_base = server.base;
    let Some(base) = host.outbox_server() else { return };
    let (waker, token) = (host.waker(), host.peer_token());
    let has_waker = waker.is_some();
    let is_sidecar = base == opencode_kit::servers::ServerKey::SIDECAR;
    if host.unsent_untracked().store.server() == Some(base.as_str()) {
        if is_sidecar { host.note_outbox_sidecar_url(&live_base); }
        let wake_now = host.unsent_untracked().store.has_ready_read() || store::has_mail();
        store::listen(&base, waker.clone());
        if has_waker { note_listened(host.unsent_untracked(), &base, token); }
        if wake_now && let Some(w) = waker { w(); }
        return;
    }
    if let Some(prev) = host.unsent_untracked().store.server() { opencode_storage::release_outbox_lease(prev); }
    *host.unsent_mut() = Log::default();
    if !host.persists() { return; }
    let window = host.window_id().to_owned();
    let (adopt_urls, adopt_default_hash) = if is_sidecar || base.starts_with("sidecar:") || base.contains("://") { host.outbox_sidecar_adopt() } else { (Vec::new(), false) };
    store::listen(&base, waker);
    if has_waker { note_listened(host.unsent_untracked(), &base, token); }
    let op = host.unsent_mut().store.start_read(base, &adopt_urls, adopt_default_hash, &window);
    if is_sidecar { host.note_outbox_sidecar_url(&live_base); }
    host.with_storage(op);
}

/// This window is woken when the storage thread answers its server's outbox.
pub fn listen_outbox(host: &dyn SendFailedHost) {
    let unsent = host.unsent_untracked();
    if let Some(server) = unsent.store.server() {
        let waker = host.waker();
        let has_waker = waker.is_some();
        store::listen(server, waker.clone());
        if has_waker { note_listened(unsent, server, host.peer_token()); }
        if (unsent.store.has_ready_read() || store::has_mail()) && let Some(w) = waker { w(); }
    }
}

/// What the storage thread sent back for this server: its stored prompts, a row that couldn't
/// be saved, a writer that was gone.
pub(super) fn take_mail(host: &mut dyn SendFailedHost) -> bool {
    let (server, read_ready, mail_ready) = {
        let unsent = host.unsent_untracked();
        let Some(server) = unsent.store.server() else { return false };
        let token = host.peer_token();
        if unsent.listened_token.get() != Some(token) {
            ensure_listened(host, server, token);
        }
        let read_ready = unsent.store.has_ready_read();
        let mail_ready = store::has_mail();
        if !read_ready && !mail_ready {
            return false;
        }
        (server.to_owned(), read_ready, mail_ready)
    };
    let mut changed = false;
    if read_ready {
        let (reads, deletes) = host.unsent_mut().store.take_ready_reads();
        for op in deletes {
            host.with_storage(op);
        }
        let (oks, errs): (Vec<_>, Vec<_>) = reads.into_iter().partition(Result::is_ok);
        for rows in oks.into_iter().chain(errs) {
            stored_prompts(host, &server, rows);
            changed = true;
        }
    }
    if mail_ready {
        let mail = store::take(&server);
        changed |= !mail.is_empty();
        for m in mail {
            match m {
                Mail::NotSaved { id, handoff } => {
                    if let Some(s) = host.unsent_mut().get_mut(&id) {
                        s.row = store::Row::None;
                    }
                    super::step_send(host, &id, Event::NotSaved { handoff });
                }
                Mail::NotSent { id, handoff } => {
                    super::step_send(host, &id, Event::NotSent { why: super::reason::WAITING_FOR_CONNECTION, handoff });
                }
            }
        }
    }
    changed
}

/// The server's stored prompts are in: each takes its place before the ones sent since
/// (it's older), a write out when the app quit checks first, and the outbox may pump.
fn stored_prompts(host: &mut dyn SendFailedHost, server: &str, rows: Result<Vec<Sent>, String>) {
    let rows = match rows {
        Ok(rows) => rows,
        Err(e) => {
            // Storage that can't keep them: fall back to memory only when no other read for this
            // server is still in flight (never downgrade an already-open store).
            let fell_back = {
                let unsent = host.unsent_mut();
                let can_fallback = matches!(&unsent.store, Store::Reading { server: s, load } if s.as_str() == server && load.reads.is_empty());
                if can_fallback {
                    opencode_kernel::diag_eprintln!("opencode-rune: outbox not readable, kept in memory: {e}");
                    unsent.store = Store::Memory;
                }
                can_fallback
            };
            if fell_back {
                show_outbox(host);
                pump_outbox(host);
            }
            return;
        }
    };
    {
        let unsent = host.unsent_mut();
        if unsent.store.server() != Some(server) {
            return;
        }
        unsent.store = Store::Open { server: server.to_owned() };
        for mut s in rows {
            if unsent.get(&s.id).is_some() {
                continue;
            }
            machine::step(&mut s, Event::Reopened);
            unsent.note(s);
        }
        unsent.sort_by_seq();
    }
    if server.starts_with("sidecar:") { host.note_outbox_sidecar_url(server); }
    show_outbox(host);
    pump_outbox(host);
}

/// Each unsent prompt where it waits: a follow-up behind steers already waiting waits with
/// them, as the server will deliver it after them (t1361); the rest show as their bubble.
pub fn show_outbox(host: &mut dyn SendFailedHost) {
    let pending: Vec<Sent> = host
        .unsent()
        .sent
        .iter()
        .filter(|s| s.journaled && s.phase != Phase::Accepted)
        .cloned()
        .collect();
    let max_seq_by_session_id: Option<HashMap<(&str, &str), i64>> = (pending.len() > 8).then(|| {
        let mut map: HashMap<(&str, &str), i64> = HashMap::with_capacity(pending.len());
        for p in &pending {
            map.entry((p.session.as_str(), p.id.as_str())).and_modify(|hi| if p.seq > *hi { *hi = p.seq; }).or_insert(p.seq);
        }
        map
    });
    let has_later = |session: &str, id: &str, seq: i64| match &max_seq_by_session_id {
        Some(map) => map.get(&(session, id)).is_some_and(|&hi| hi > seq),
        None => pending.iter().any(|p| p.session == session && p.id == id && p.seq > seq),
    };
    let mut max_tx_seq: HashMap<&str, Option<i64>> = HashMap::new();
    for s in &pending {
        if !matches!(s.phase, Phase::Failed { .. }) {
            let already_in_inbox = host.inboxes().get(&s.session).is_some_and(|i| i.items.iter().any(|i| i.id == s.id));
            if already_in_inbox {
                continue;
            }
            let delivery = s.prompt.as_ref().and_then(|p| p.delivery).unwrap_or(Delivery::Steer);
            let has_steering = host.inboxes().get(&s.session).is_some_and(|i| i.steering().next().is_some());
            if s.inbox && (delivery == Delivery::Queue || has_steering || host.is_session_busy(&s.session)) {
                let item = InboxItem { id: s.id.clone(), text: s.draft.text.clone(), files: s.files.clone(), delivery };
                let later_pos = (delivery == Delivery::Queue)
                    .then(|| {
                        host.inboxes().get(&s.session).and_then(|inbox| {
                            inbox.items.iter().position(|other| {
                                other.delivery == Delivery::Queue && has_later(&s.session, &other.id, s.seq)
                            })
                        })
                    })
                    .flatten();
                let inbox = host.inboxes_mut().entry(s.session.clone()).or_default();
                match later_pos {
                    Some(at) => inbox.insert_at(at, item),
                    None => inbox.upsert(item),
                }
                opencode_kit::model::set_user_files(&s.id, s.files.clone());
                opencode_kit::mention::set_user_path_attachments(&s.id, s.paths.clone());
                if let Some(p) = &s.prompt {
                    opencode_kit::model::set_user_comments(&s.id, p.comments.clone());
                }
                continue;
            }
        }
        let has_t = host.transcripts().contains_key(&s.session) && !host.is_transcript_cold(&s.session);
        let show_new = host.is_session_here(&s.session) && (s.creates() || host.is_session_starting(&s.session));
        if (!has_t && !show_new) || host.transcripts().get(&s.session).is_some_and(|t| t.contains_id(&s.id)) {
            continue;
        }
        let t = host.transcripts_mut().entry(s.session.clone()).or_insert_with(|| Transcript::new(s.session.clone(), vec![]));
        let msg = Message::User { id: s.id.clone(), text: s.draft.text.clone().into() };
        let later_pos = match &max_seq_by_session_id {
            Some(map) => {
                let hi = max_tx_seq.entry(s.session.as_str()).or_insert_with(|| {
                    t.messages.iter().filter_map(|m| map.get(&(s.session.as_str(), m.id())).copied()).max()
                });
                let pos = if hi.is_some_and(|v| v > s.seq) {
                    t.messages.iter().position(|m| map.get(&(s.session.as_str(), m.id())).is_some_and(|&seq| seq > s.seq))
                } else {
                    None
                };
                if let Some(&s_max) = map.get(&(s.session.as_str(), s.id.as_str())) {
                    *hi = Some(hi.map_or(s_max, |v| v.max(s_max)));
                }
                pos
            }
            None => t.messages.iter().position(|m| has_later(&s.session, m.id(), s.seq)),
        };
        match later_pos {
            Some(at) => t.messages.insert(at, msg),
            None => t.messages.push(msg),
        }
        t.bump_structural_rev();
        opencode_kit::model::set_user_files(&s.id, s.files.clone());
        if let Some(p) = &s.prompt {
            opencode_kit::model::set_user_comments(&s.id, p.comments.clone());
        }
    }
}

/// A new session's first prompt that must wait for its worktree or its folder's MCP servers
/// (`new_session`): its row is written now, Preparing, so a kill while it waits loses
/// nothing, and it goes once [`release_prepared`] says so. False when the outbox can't
/// take it (a read-only window, the storage in memory still takes it for the run).
pub fn enqueue_prepared(host: &mut dyn SendFailedHost, sent: Sent, write: Write) -> bool {
    enqueue_prompt_as(host, sent, write, true, false)
}

/// Prompt `id`, Preparing, may go: on to `directory` (its new worktree, made now) when given.
pub fn release_prepared(host: &mut dyn SendFailedHost, id: &str, directory: Option<String>) {
    if let Some(dir) = directory
        && let Some(s) = host.unsent_mut().get_mut(id)
    {
        s.operation = Operation::Start(dir);
    }
    super::step_send(host, id, Event::Prepared);
    pump_outbox(host);
}

/// Takes `sent`, to go out as `write`: its row is committed on the storage thread and, when
/// it's next in line, the write leaves from there once the row is durable. The UI thread
/// writes nothing. False only for a write the outbox doesn't keep.
pub fn enqueue_prompt(host: &mut dyn SendFailedHost, sent: Sent, write: Write) -> bool {
    enqueue_prompt_as(host, sent, write, false, false)
}

/// Like [`enqueue_prompt`], but marks the queued follow-up for Alt+Enter queue-first (`#63109`):
/// orders it ahead of any queued follow-ups still waiting in the outbox for the same session and
/// persists queue-first intent so it moves to the front of the server's queue once admitted.
pub fn enqueue_prompt_first(host: &mut dyn SendFailedHost, sent: Sent, write: Write) -> bool {
    enqueue_prompt_as(host, sent, write, false, true)
}

/// Allocates a `seq` strictly before `next` and strictly after `prev` (if any). Returns
/// `(seq, true)` when `next - prev <= 1`, signaling that entries from `next` onward must shift by
/// `+1024` and be re-persisted.
pub fn allocate_seq_between(prev: Option<i64>, next: i64) -> (i64, bool) {
    match prev {
        None => (next.saturating_sub(1024), false),
        Some(prev) if next.saturating_sub(prev) > 1 => (prev + (next - prev) / 2, false),
        Some(prev) => (prev.saturating_add(512), true),
    }
}

/// Appends `new_id` to `op`'s `SendFirst.after` anchor list when `op` is an earlier queue-first
/// entry now ordered behind `new_seq`, returning `true` when `op` changed.
pub fn record_first_after(op: &mut Operation, seq: i64, new_seq: i64, new_id: &str) -> bool {
    if seq > new_seq
        && let Some(after) = op.first_after_mut()
        && !after.iter().any(|id| id == new_id)
    {
        after.push(new_id.to_owned());
        return true;
    }
    false
}

/// Computes a durable `seq` strictly before the earliest non-terminal queued follow-up for
/// `session` (and strictly after any earlier entry such as a steer or another session's prompt).
/// Returns `(seq, bumped_ids)` where any `bumped_ids` had their `seq` shifted and must be re-put.
fn seq_before_queued(sent: &mut [Sent], session: &str, exclude: Option<&str>) -> (i64, Vec<String>) {
    let pos = sent.iter().position(|s| {
        exclude != Some(s.id.as_str())
            && s.journaled
            && s.session == session
            && s.inbox
            && !matches!(s.phase, Phase::Accepted | Phase::Failed { .. } | Phase::Preparing)
            && s.prompt.as_ref().and_then(|p| p.delivery) == Some(Delivery::Queue)
    });
    let Some(at) = pos else {
        return (store::next_seq(), Vec::new());
    };
    let (seq, bump) = allocate_seq_between(at.checked_sub(1).map(|i| sent[i].seq), sent[at].seq);
    if !bump {
        return (seq, Vec::new());
    }
    let mut bumped = Vec::new();
    for s in &mut sent[at..] {
        s.seq = s.seq.saturating_add(1024);
        s.row = store::Row::None;
        bumped.push(s.id.clone());
    }
    (seq, bumped)
}

fn persist_ids(host: &mut dyn SendFailedHost, ids: Vec<String>) {
    for id in ids {
        if let Some(op) = host.unsent_mut().persist_op(&id, None) {
            host.with_storage(op);
        }
    }
}

fn enqueue_prompt_as(host: &mut dyn SendFailedHost, mut sent: Sent, write: Write, preparing: bool, first: bool) -> bool {
    sent.operation = match write {
        Write::Send { .. } => Operation::Send,
        Write::StartAs { directory, .. } => Operation::Start(directory),
        Write::StartInNewWorktree { project, from, branch, .. } => Operation::Worktree { project, from, branch },
        Write::SendFromRevert { .. } => Operation::Revert,
        _ => return false,
    };
    if first {
        sent.operation = sent.operation.into_first();
    }
    sent.journaled = true;
    let (seq, bumped) = if first {
        seq_before_queued(&mut host.unsent_mut().sent, &sent.session, None)
    } else {
        (store::next_seq(), Vec::new())
    };
    sent.seq = seq;
    // Earlier queue-first entries for the same session stay ordered behind this newer queue-first.
    let updated_after: Vec<String> = if first {
        let mut ids = Vec::new();
        for other in &mut host.unsent_mut().sent {
            if other.journaled
                && other.session == sent.session
                && !matches!(other.phase, Phase::Accepted | Phase::Failed { .. })
                && record_first_after(&mut other.operation, other.seq, seq, &sent.id)
            {
                ids.push(other.id.clone());
            }
        }
        ids
    } else {
        Vec::new()
    };
    persist_ids(host, bumped);
    persist_ids(host, updated_after);
    // Words that leave the composer leave its saved draft in the same transaction as their row.
    if host.is_session_here(&sent.session)
        && !host.composer().text.is_empty()
        && Entry::of(host.composer()) == sent.draft
        && !host.unsent().store.is_memory()
        && let Some(key) = host.active_draft_document()
    {
        let rev = host.hand_off_draft_doc(&key);
        sent.left_draft = super::LeftDraft::Pending { key, rev };
    }
    let offline = host.is_reconnect_down() || host.live_writer().is_none();
    sent.phase = if preparing {
        Phase::Preparing
    } else {
        Phase::Waiting { why: if offline { super::reason::WAITING_FOR_CONNECTION.into() } else { String::new() } }
    };
    let (id, session) = (sent.id.clone(), sent.session.clone());
    let unsent = host.unsent_mut();
    if !preparing { unsent.retry = Retry::Ready; }
    unsent.note(sent);
    opencode_platform::telemetry::send_receipt(&session, &id, "saved", 0);
    pump_outbox(host);
    // Not its turn (offline, or behind another): its row holds it until it is.
    if host.unsent().state(&id) == Some(State::Waiting)
        && let Some(op) = host.unsent_mut().persist_op(&id, None)
    {
        host.with_storage(op);
    }
    true
}

/// Remaps queue-first `after` anchors on waiting outbox rows after a server rewrite replaces IDs.
pub fn remap_first_after(host: &mut dyn SendFailedHost, session: &str, moved: &[(String, String)]) {
    if moved.is_empty() {
        return;
    }
    let mut updated = Vec::new();
    for s in &mut host.unsent_mut().sent {
        if !s.journaled || s.session != session || matches!(s.phase, Phase::Accepted | Phase::Failed { .. }) {
            continue;
        }
        let Some(after) = s.operation.first_after_mut() else { continue };
        let mut changed = false;
        for anchor in after.iter_mut() {
            if let Some((_, next)) = moved.iter().find(|(old, _)| old == anchor) {
                anchor.clone_from(next);
                changed = true;
            }
        }
        if changed {
            updated.push(s.id.clone());
        }
    }
    persist_ids(host, updated);
}

/// Promotes a queued prompt that is still `Waiting` in the local outbox directly to `Steer`,
/// ordering it ahead of waiting queued prompts and persisting the updated row durably.
pub fn steer_waiting_outbox(host: &mut dyn SendFailedHost, session: &str, id: &str) -> bool {
    let Some(at) = host
        .unsent()
        .sent
        .iter()
        .position(|s| s.id == id && s.session == session && s.journaled && matches!(s.phase, Phase::Waiting { .. }))
    else {
        return false;
    };
    let (target_seq, mut bumped) = seq_before_queued(&mut host.unsent_mut().sent, session, Some(id));
    bumped.retain(|b| b != id);
    {
        let unsent = host.unsent_mut();
        let s = &mut unsent.sent[at];
        if let Some(p) = &mut s.prompt {
            p.delivery = Some(Delivery::Steer);
        }
        s.operation = std::mem::take(&mut s.operation).into_plain();
        if s.seq > target_seq {
            s.seq = target_seq;
        }
        // Full upsert so updated `prompt_json`, `seq`, and `operation_json` commit together.
        s.row = store::Row::None;
        unsent.sort_by_seq();
    }
    persist_ids(host, bumped);
    persist_ids(host, vec![id.to_owned()]);
    if let Some(inbox) = host.inboxes_mut().get_mut(session) {
        inbox.set_delivery(id, Delivery::Steer);
    }
    pump_outbox(host);
    true
}

pub(super) fn defer_outbox(host: &mut dyn SendFailedHost) {
    let now = host.clock();
    let unsent = host.unsent_mut();
    let attempts = match unsent.retry {
        Retry::Ready => 0,
        Retry::Backoff { attempts, .. } => attempts,
    };
    let delay = (0.25 * 2_f64.powi(attempts.min(5) as i32)).min(5.0);
    unsent.retry = Retry::Backoff { attempts: attempts + 1, until: now + delay };
}

/// Each frame: marks slow sends past [`super::SLOW_SEND`], pumps the outbox when backoff allows,
/// and arms the next wakeup timer.
pub fn tick_outbox(host: &mut dyn SendFailedHost, tx: &mut rune::Tx) -> bool {
    let now = host.clock();
    let slow_writes = host.unsent_untracked().slow_writes(now);
    let (mut changed, mut slow_at) = if slow_writes {
        host.unsent_mut().tell_slow(now)
    } else {
        host.unsent_untracked().slow_next()
    };
    let waiting = host.unsent().waiting_for_link();
    let was_active = slow_writes || slow_at.is_some() || waiting;
    let mut wait = if waiting { wake::RetryWait::Backoff } else { wake::RetryWait::None };
    if !waiting {
        release_lease_if_idle(host);
    } else if now >= match host.unsent().retry { Retry::Ready => now, Retry::Backoff { until, .. } => until } {
        match pump_outbox_inner(host) {
            PumpOutcome::Dispatched => {
                changed = true;
                slow_at = host.unsent_untracked().slow_next().1;
                defer_outbox(host);
            }
            PumpOutcome::Blocked => defer_outbox(host),
            PumpOutcome::AwaitingAsync => wait = wake::RetryWait::AwaitingAsync,
        }
    }
    wake::sync(host, now, slow_at, wait, was_active, tx);
    changed
}

fn release_lease_if_idle(host: &dyn SendFailedHost) {
    let unsent = host.unsent_untracked();
    let Some(server) = unsent.store.server() else { return };
    let active = unsent.sent.iter().any(|s| {
        s.journaled && matches!(s.phase, Phase::Waiting { .. } | Phase::Sending { .. } | Phase::Unconfirmed { .. })
    });
    if !active {
        opencode_storage::release_outbox_lease(server);
    }
}

#[derive(Clone, Copy)]
enum PumpOutcome { Dispatched, AwaitingAsync, Blocked }

/// Sends each session's oldest eligible prompt. Its Sending row commits before its write
/// leaves; an in-flight or unconfirmed prompt blocks only its own session, even when a
/// queue-first prompt was inserted ahead of it. Queue rewrites retain the same session fence.
pub fn pump_outbox(host: &mut dyn SendFailedHost) -> bool {
    let out = pump_outbox_inner(host);
    if matches!(out, PumpOutcome::AwaitingAsync) && host.unsent_untracked().retry != Retry::Ready {
        host.unsent_mut().retry = Retry::Ready;
    }
    matches!(out, PumpOutcome::Dispatched)
}

fn pump_outbox_inner(host: &mut dyn SendFailedHost) -> PumpOutcome {
    #[cfg(target_arch = "wasm32")] super::split_bridge::retire_restores(host);
    #[cfg(not(target_arch = "wasm32"))] crate::queue::restore::retire_restores(host);
    let writer = if host.is_reconnect_down() || !host.live_allow_send() { None } else { host.live_writer() };
    let reading = writer.is_some() && matches!(host.unsent().store, Store::Reading { .. });
    let writer = match writer {
        Some(writer) if !reading => writer,
        _ => {
            if let Some(server) = host.unsent_untracked().store.server() {
                opencode_storage::release_outbox_lease(server);
            }
            return if reading { PumpOutcome::AwaitingAsync } else { PumpOutcome::Blocked };
        }
    };
    super::check_sends_if_idle(host);
    let log = host.unsent();
    let sent = &log.sent;
    let mut blocked: std::collections::HashSet<&str> = sent.iter()
        .filter(|s| s.journaled && matches!(s.phase, Phase::Sending { .. } | Phase::Unconfirmed { .. }))
        .map(|s| s.session.as_str()).chain(log.restores.iter().map(|r| r.session.as_str())).collect();
    let ready: Vec<_> = sent.iter().filter(|s| {
        s.journaled && matches!(s.phase, Phase::Waiting { .. })
            && !host.is_queue_busy(&s.session) && blocked.insert(&s.session)
    }).filter_map(|s| s.prompt.clone().map(|prompt| (s.id.clone(), s.session.clone(), prompt, s.operation.clone()))).collect();
    if ready.is_empty() {
        release_lease_if_idle(host);
        return PumpOutcome::Blocked;
    }
    // Serialize per-server outbox claim passes across duplicate browser tabs (`navigator.locks`
    // with atomic IDB fencing-token fallback); the lock releases once the claim transactions commit.
    let leased_server = if !host.unsent().store.is_memory() {
        host.unsent().store.server().map(str::to_owned)
    } else {
        None
    };
    if let Some(ref server) = leased_server {
        let wake = host.waker().map(|w| Box::new(move || w()) as Box<dyn FnOnce() + Send>);
        if opencode_storage::acquire_outbox_lease(server, wake) != opencode_storage::OutboxLease::Held {
            return PumpOutcome::AwaitingAsync;
        }
    }
    for (id, session, prompt, operation) in ready {
        let by = host.peer_token();
        let now = host.clock();
        super::step_send(host, &id, Event::Send { by, now });
        let Some(Phase::Sending { handoff, .. }) = host.unsent().get(&id).map(|s| s.phase.clone()) else { continue };
        let write = operation.write(session, prompt);
        if host.unsent().store.is_memory() {
            if writer.send(write).is_err() {
                super::step_send(host, &id, Event::NotSent { why: super::reason::WAITING_FOR_CONNECTION, handoff });
            }
            continue;
        }
        match hand_over(&writer, write, handoff) {
            Some(forward) => {
                if let Some(op) = host.unsent_mut().persist_op(&id, Some(forward)) {
                    host.with_storage(op);
                }
            }
            None => {
                super::step_send(host, &id, Event::NotSent { why: super::reason::WAITING_FOR_CONNECTION, handoff });
            }
        }
    }
    if let Some(ref server) = leased_server {
        opencode_storage::release_outbox_lease(server);
    }
    PumpOutcome::Dispatched
}

/// An Edit or Delete the machine says to carry out now. An Edit waits while its session
/// isn't the open one.
pub(super) fn run_outbox_action(host: &mut dyn SendFailedHost, id: &str, action: AfterCheck) {
    let elsewhere = host.unsent().get(id).is_some_and(|s| !host.is_session_here(&s.session));
    if action == AfterCheck::Edit && elsewhere {
        super::step_send(host, id, Event::Parked);
        return;
    }
    remove_from_outbox(host, id, action);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutboxAction {
    Retry,
    Edit,
    Delete,
}

impl OutboxAction {
    fn parse(action: &str) -> Option<Self> {
        match action {
            "outbox-retry" => Some(Self::Retry),
            "outbox-edit" => Some(Self::Edit),
            "outbox-delete" => Some(Self::Delete),
            _ => None,
        }
    }
}

/// The bubble's or its menu's Retry now, Edit in composer or Delete.
pub fn outbox_action(host: &mut dyn SendFailedHost, id: &str, action: &str) {
    let Some(kind) = OutboxAction::parse(action) else {
        return;
    };
    let Some(s) = host.unsent().get(id).filter(|s| s.journaled).cloned() else {
        return;
    };
    match kind {
        OutboxAction::Retry => {
            if s.state() == State::Failed {
                super::step_send(host, id, Event::Retry);
                if matches!(s.phase, Phase::Failed { restored: true, .. }) && matches_restored(host, &s) {
                    host.composer_mut().clear();
                    host.clear_composer_attachments_and_quotes();
                }
            }
            host.unsent_mut().retry = Retry::Ready;
            pump_outbox(host);
        }
        OutboxAction::Edit | OutboxAction::Delete => {
            let act = if kind == OutboxAction::Edit { AfterCheck::Edit } else { AfterCheck::Delete };
            if act == AfterCheck::Edit && matches!(s.phase, Phase::Waiting { .. } | Phase::Failed { .. }) && !host.is_session_here(&s.session) {
                return;
            }
            super::step_send(host, id, Event::Act(act));
            release_lease_if_idle(host);
        }
    }
}

/// Takes prompt `id` out of the outbox and the timeline; an Edit puts its words in the
/// composer, after anything already there.
fn remove_from_outbox(host: &mut dyn SendFailedHost, id: &str, action: AfterCheck) {
    let Some(s) = take_from_outbox(host, id) else { return };
    if let Some(i) = host.inboxes_mut().get_mut(&s.session) {
        i.remove(id);
    }
    if action == AfterCheck::Edit {
        edit_in_composer(host, s);
    }
}

/// The queue owns inbox removal for a server cancellation. Only retire the send and its echo.
pub(super) fn take_from_outbox(host: &mut dyn SendFailedHost, id: &str) -> Option<Sent> {
    let (s, delete_op) = {
        let unsent = host.unsent_mut();
        let mut s = unsent.remove_entry(id)?;
        let op = unsent.forget_op(&mut s);
        (s, op)
    };
    if let Some(op) = delete_op {
        host.with_storage(op);
    }
    host.remove_transcript_echo(&s.session, id);
    host.retain_echoes_without(id);
    Some(s)
}

/// The write of hand-off `handoff`, waiting for its row: on the lane already, making its request
/// while the row commits (natively), or to go once it has (a page, whose one thread can't wait).
/// None when the lane is gone.
fn hand_over(writer: &opencode_kit::async_task::AsyncQueue<Write>, write: Write, handoff: u32) -> Option<Forward> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (gate, held) = std::sync::mpsc::sync_channel(1);
        writer.send(Write::Gated { gate: held, write: Box::new(write) }).ok()?;
        Some(Forward::Gate { gate, handoff })
    }
    #[cfg(target_arch = "wasm32")]
    Some(Forward::After { writer: writer.clone(), write: Box::new(write), handoff })
}

/// Drops and deletes every durable non-accepted outbox entry for `session` (fencing `Store::Reading`).
pub fn drop_session(host: &mut dyn SendFailedHost, session: &str) -> bool {
    let ids: Vec<String> = host.unsent_untracked().sent.iter()
        .filter(|s| s.session == session && s.journaled && s.phase != Phase::Accepted)
        .map(|s| s.id.clone())
        .collect();
    let mut dropped = false;
    for id in ids { dropped |= super::drop_cancelled(host, session, &id); }
    store::cancel_loading_session(host, session);
    dropped
}
