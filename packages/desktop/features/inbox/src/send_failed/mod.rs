//! The outbox: every prompt this app sent that the server hasn't confirmed, one copy for all of a
//! server's windows (`windows::peer`). Each prompt's way is the machine in `machine.rs`; its row
//! in the database is `store.rs`'s. An absent HTTP reply isn't a rejected prompt: check inbox
//! admission and the exact message before replaying a journaled request with its original ID.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use opencode_kit::client::{PathAttachment, Prompt, Server, Write};
use opencode_kit::model::{Attachment, Inbox, InboxItem, ModelRef, PromptComment, Transcript};
use rune::TextEdit;
use opencode_kit::async_task::{AsyncLatest, AsyncQueue};
use opencode_ui::prompt_history::Entry;

pub mod machine;
mod ops;
pub mod outbox;
pub mod reason;
pub mod receipt;
pub mod row;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod split_bridge;
pub mod store;
pub mod view;

pub use machine::{AfterCheck, Phase, SLOW_SEND, SlowSend};
pub use opencode_storage::StorageOp;
pub use opencode_runtime::SendResult;
#[cfg(not(target_arch = "wasm32"))]
pub use ops::{
    accept_send, admitted_send, check_sends, drop_cancelled, edit_failed_send, judge_sends_by_inbox,
    judge_sends_by_page, poll_sends, retry_send, send_failed, step_send,
};
#[cfg(not(target_arch = "wasm32"))]
pub use outbox::{
    enqueue_prepared, enqueue_prompt, enqueue_prompt_first, listen_outbox, open_outbox, outbox_action, pump_outbox, release_prepared, remap_first_after, restore_draft, retry_restored,
    show_outbox, steer_waiting_outbox, tick_outbox,
};
#[cfg(not(target_arch = "wasm32"))]
pub use view::{footer, footer_version};
#[cfg(target_arch = "wasm32")]
pub use split_bridge::{
    accept_send, admitted_send, check_sends, drop_cancelled, edit_failed_send, enqueue_prepared,
    enqueue_prompt, enqueue_prompt_first, footer, footer_version, judge_sends_by_inbox,
    judge_sends_by_page, listen_outbox, open_outbox, outbox_action, poll_sends, pump_outbox,
    release_prepared, remap_first_after, restore_draft, retry_restored, retry_send, send_failed,
    show_outbox, steer_waiting_outbox, step_send, tick_outbox,
};

use machine::Event;
use ops::check_sends_if_idle;

const KEEP: usize = 32;

/// Object-safe host boundary for the durable prompt outbox, delivery receipt checks, retry/edit
/// recovery, and send status footers.
///
/// Every transition, poll, outbox action, and receipt check operates on `&dyn SendFailedHost` /
/// `&mut dyn SendFailedHost`. Generic `H: SendFailedHost + 'static` bounds appear strictly on
/// `rune::El` view wrappers in [`view`].
pub trait SendFailedHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback {
    /// Durable outbox log (tracked read).
    fn unsent(&self) -> &Log;
    /// Durable outbox log without subscribing view regions to writes (used by `tick_outbox`).
    fn unsent_untracked(&self) -> &Log { self.unsent() }
    /// Mutable durable outbox log.
    fn unsent_mut(&mut self) -> &mut Log;

    /// Per-session server inbox items and waiting notices.
    fn inboxes(&self) -> &HashMap<String, Inbox>;
    /// Mutable per-session inbox map.
    fn inboxes_mut(&mut self) -> &mut HashMap<String, Inbox>;

    /// Loaded session transcripts.
    fn transcripts(&self) -> &HashMap<String, Transcript>;
    /// Mutable session transcripts.
    fn transcripts_mut(&mut self) -> &mut HashMap<String, Transcript>;
    /// Removes message `id` from `session`'s transcript, dropping an empty un-synced shell.
    fn remove_transcript_echo(&mut self, session: &str, id: &str) { store::remove_transcript_echo(self, session, id); }

    /// Stable window identifier used to adopt legacy per-window outbox rows on open.
    fn window_id(&self) -> &str { "" }
    /// Window peer token identifying which window's writer sent an in-flight prompt.
    fn peer_token(&self) -> u64 { 0 }
    /// Runs a storage-thread outbox operation (defaults to [`opencode_storage`] process runner).
    fn with_storage(&self, op: StorageOp) { opencode_storage::with_storage(op); }
    /// Active route's draft document key, cleared in the same transaction as the first outbox row.
    fn active_draft_document(&self) -> Option<String> { None }
    /// Hands off a draft document to an outbox row and returns the settled draft journal revision.
    fn hand_off_draft_doc(&mut self, key: &str) -> u64 { opencode_platform::storage::hand_off_doc(key) }

    /// Whether the app is running against an offline fixture.
    fn is_fixture(&self) -> bool { false }
    /// Whether the server link is currently down/reconnecting.
    fn is_reconnect_down(&self) -> bool { false }
    /// Active live OpenCode server client, if connected to a live server.
    fn live_server(&self) -> Option<Server>;
    /// Stable outbox storage key (`"sidecar"` for the managed local sidecar, else `server.base`).
    fn outbox_server(&self) -> Option<String> { self.live_server().map(|s| s.base) }
    /// Positively-owned legacy managed-sidecar URLs and whether `DEFAULT_SERVER` hashes may adopt.
    fn outbox_sidecar_adopt(&self) -> (Vec<String>, bool) { (Vec::new(), false) }
    /// Records the live managed sidecar URL for exact adoption after a future port change.
    fn note_outbox_sidecar_url(&mut self, _url: &str) {}
    /// Whether `session`'s resident transcript is still an un-synced cold boot preview.
    fn is_transcript_cold(&self, _session: &str) -> bool { false }
    /// Whether the live server connection permits sending prompts (`allow_send`).
    fn live_allow_send(&self) -> bool { false }
    /// Live server write channel sender, if connected and writable.
    fn live_writer(&self) -> Option<AsyncQueue<Write>> { None }
    /// Queues a write directly on the host (used by local non-journaled retry).
    fn write(&mut self, write: Write) -> bool;
    /// Builds the write used to send `prompt` to `session`.
    fn send_write(&self, session: &str, prompt: Prompt) -> Write { Write::Send { session: session.to_owned(), prompt } }

    /// Whether the window currently shows `session` on the checked-out server (`Route::here`).
    fn is_session_here(&self, session: &str) -> bool;
    /// Whether this window holds an active pending start for `session` (`Starts::has`).
    fn is_session_starting(&self, _session: &str) -> bool { false }

    /// Active composer text editor.
    fn composer(&self) -> &TextEdit;
    /// Mutable active composer text editor.
    fn composer_mut(&mut self) -> &mut TextEdit;
    /// Composer file attachments currently staged.
    fn composer_files(&self) -> &[Attachment];
    /// Composer path attachments currently staged.
    fn composer_paths(&self) -> &[PathAttachment];
    /// Whether any composer attachments (files, paths, context, uploads) are currently staged.
    fn composer_has_attachments(&self) -> bool;
    /// Whether composer selection context or in-flight uploads are staged (for restored-draft match).
    fn composer_has_context_or_uploads(&self) -> bool { false }
    /// Composer quote comments currently staged.
    fn composer_quotes(&self) -> Vec<PromptComment> { Vec::new() }
    /// Whether any quote comments are currently staged in the composer.
    fn composer_has_quotes(&self) -> bool { false }
    /// Clears staged composer files, paths, and quotes when retrying a restored failed draft.
    fn clear_composer_attachments_and_quotes(&mut self);
    /// Appends a file attachment to the composer.
    fn add_composer_file(&mut self, file: Attachment);
    /// Appends a path attachment to the composer.
    fn add_composer_path(&mut self, path: PathAttachment);
    /// Appends a quote comment to the composer.
    fn push_composer_quote(&mut self, _: PromptComment) {}
    /// Drops any pending local mention echo entries associated with message `id`.
    fn retain_echoes_without(&mut self, _: &str) {}
    /// Removes a rejected/restored prompt from recall history (`removeHistoryEntry`, `model.ts:306`).
    fn remove_prompt_history(&mut self, _: &Entry) {}
    /// Restores a rejected prompt into a non-active `session`'s parked draft when empty.
    fn restore_inactive_draft(&mut self, _session: &str, _entry: Entry, _files: Vec<Attachment>, _paths: Vec<PathAttachment>, _quotes: Vec<PromptComment>) {}
    /// Currently selected composer `(agent, model)` pair (used by `retry_restored`).
    fn picked_choice(&self) -> (Option<String>, Option<ModelRef>) { (None, None) }
    /// Notified when prompt `id`'s [`SendResult`] changes (e.g. quote comment editor send waiter).
    fn on_send_result(&mut self, _id: &str, _result: SendResult) {}
    /// Whether `session` currently has a live run under way (`App::busy`).
    fn is_session_busy(&self, _session: &str) -> bool { false }
    /// Whether `session`'s queue state machine has a rewrite/mutation in flight; while true,
    /// [`pump_outbox`] waits so new admissions cannot race with an active `rewrite_queue`.
    fn is_queue_busy(&self, _session: &str) -> bool { false }
    /// Notified when a queue-first prompt (`Alt+Enter`, `#63109`) is admitted after `after`
    /// anchors; `force` is true when `session`'s inbox has not yet been synced from the server.
    fn on_admitted_first(&mut self, _session: &str, _id: &str, _after: Vec<String>, _force: bool) {}
}

/// A prompt's phase without its data, as the timeline asks about it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum State {
    #[default]
    Sending,
    Unconfirmed,
    Failed,
    Accepted,
    Waiting,
}

/// The composer draft a prompt's words left, cleared in the transaction of its first row so a
/// crash never finds them both in the outbox and back in the composer (a second send).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum LeftDraft {
    #[default]
    None,
    /// Handed off from draft document `key` at journal revision `rev`; cleared with the first row.
    Pending { key: String, rev: u64 },
}

/// One prompt in the outbox: what was typed, what went out, and where it is (`phase`).
#[derive(Clone)]
pub struct Sent {
    pub session: String,
    pub id: String,
    pub draft: Entry,
    pub files: Vec<Attachment>,
    pub paths: Vec<PathAttachment>,
    /// Sent while its session was busy: once the server has it, it waits in the inbox.
    pub inbox: bool,
    pub prompt: Option<Prompt>,
    pub phase: Phase,
    /// Kept in the outbox across launches and sent again until the server has it; a fixture's
    /// or story's local send only rolls back.
    pub journaled: bool,
    pub(crate) operation: outbox::Operation,
    /// Its place in the server's outbox, across launches.
    pub(crate) seq: i64,
    /// Whether it has a row: later steps change its columns.
    pub(crate) row: store::Row,
    /// How many times it was handed to a writer (`Phase::Sending`'s `handoff`).
    pub(crate) handoffs: u32,
    /// The composer draft handed off to this outbox row, if still pending first-row commit.
    pub(crate) left_draft: LeftDraft,
}

/// Whether a receipt check is out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Check {
    #[default]
    Idle,
    /// Asked; `again` when an unconfirmed prompt joined while it was out.
    Checking { again: bool },
}

/// When the outbox may pump again after a failed send.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Retry {
    #[default]
    Ready,
    Backoff { attempts: u32, until: f64 },
}

#[derive(Default)]
struct ReceiptCheck {
    phase: Check,
    receipts: AsyncLatest<receipt::Batch>,
    /// Set to `true` only after `receipts` publishes a result and before waking the window, so
    /// in-flight receipt HTTP requests never cause parked servers to spin while awaiting a reply.
    ready: Arc<AtomicBool>,
}

/// Tri-state readiness of a server's outbox (`inbox.sends` + `inbox.outbox`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OutboxReadiness {
    Idle,
    ReadyNow,
    DueClock(f64),
}

#[derive(Default)]
pub struct Log {
    pub(crate) store: store::Store,
    pub(crate) retry: Retry,
    sent: Vec<Sent>,
    index: HashMap<String, usize>,
    checks: HashMap<String, ReceiptCheck>,
    pub(crate) restores: Vec<Arc<crate::queue::restore::RestoreFence>>,
    pub(crate) listened_token: std::cell::Cell<Option<u64>>,
}

impl Log {
    /// A journaled prompt is still on its way: the outbox keeps pumping.
    pub fn waiting_for_link(&self) -> bool {
        self.sent.iter().any(|s| s.journaled && matches!(s.phase, Phase::Sending { .. } | Phase::Waiting { .. } | Phase::Unconfirmed { .. }))
    }

    /// Non-mutating O(1) tri-state readiness probe for parked server halves (`inbox.sends` +
    /// `inbox.outbox`), scoped to this server's own mailbox and completed receipt checks.
    pub fn parked_readiness(&self, server_base: Option<&str>, now: f64) -> OutboxReadiness {
        let base = self.store.server().or(server_base);
        if base.is_some_and(store::has_mail_for)
            || self.store.has_ready_read()
            || self.restores.iter().any(|r| r.ready())
            || self.checks.values().any(|c| c.ready.load(Ordering::Acquire))
        {
            return OutboxReadiness::ReadyNow;
        }
        if self.sent.is_empty() {
            return OutboxReadiness::Idle;
        }
        if self.slow_writes(now) {
            return OutboxReadiness::ReadyNow;
        }
        let mut earliest = self.slow_next().1;
        if self.waiting_for_link() {
            match self.retry {
                Retry::Ready => return OutboxReadiness::ReadyNow,
                Retry::Backoff { until, .. } if now >= until => return OutboxReadiness::ReadyNow,
                Retry::Backoff { until, .. } => {
                    earliest = Some(earliest.map_or(until, |e| e.min(until)));
                }
            }
        }
        earliest.map_or(OutboxReadiness::Idle, OutboxReadiness::DueClock)
    }

    /// True while the storage thread is still loading this server's persisted outbox rows.
    pub fn is_reading(&self) -> bool {
        matches!(self.store, store::Store::Reading { .. })
    }

    /// Most recent outbox entry ID recorded for `session`, if any.
    pub fn latest_for_session(&self, session: &str) -> Option<&str> {
        self.sent.iter().rev().find(|s| s.session == session).map(|s| s.id.as_str())
    }

    /// True while `session` has any unresolved, failed, or recoverable outbox entry (excludes `Accepted`).
    pub fn has_unresolved_for_session(&self, session: &str) -> bool {
        self.checks.contains_key(session)
            || self.sent.iter().any(|s| s.session == session && s.phase != Phase::Accepted)
    }

    /// True while the outbox holds a live create write (`Start` or `Worktree`) for `session`.
    pub fn has_pending_start(&self, session: &str) -> bool {
        self.sent.iter().any(|s| {
            s.session == session
                && s.operation.creates()
                && matches!(s.phase, Phase::Preparing | Phase::Waiting { .. } | Phase::Sending { .. } | Phase::Unconfirmed { .. })
        })
    }

    pub fn note(&mut self, s: Sent) {
        self.sent.retain(|x| x.id != s.id);
        self.sent.push(s);
        self.sent.sort_by_key(|x| x.seq);
        if self.sent.len() > KEEP {
            // Never discard words the user still needs to recover.
            if let Some(i) = self.sent.iter().position(|x| x.phase == Phase::Accepted) {
                self.sent.remove(i);
            }
        }
        self.reindex();
    }

    pub fn state(&self, id: &str) -> Option<State> {
        self.get(id).map(Sent::state)
    }

    pub fn get(&self, id: &str) -> Option<&Sent> {
        self.index.get(id).and_then(|&i| self.sent.get(i))
    }

    pub fn durable(&self, id: &str) -> Option<&Sent> {
        self.get(id).filter(|s| s.journaled && s.phase != Phase::Accepted)
    }

    pub fn journaled(&self, id: &str) -> bool {
        self.get(id).is_some_and(|s| s.journaled)
    }

    /// Each poll: a prompt sending longer than [`SLOW_SEND`] says so (`view::footer`); when the
    /// next one will. True when a footer changed.
    pub fn tell_slow(&mut self, now: f64) -> (bool, Option<f64>) {
        let mut changed = false;
        let mut next: Option<f64> = None;
        for s in &mut self.sent {
            if !matches!(s.phase, Phase::Sending { .. }) {
                continue;
            }
            if !machine::step(s, Event::Tick { now }).is_empty() {
                changed = true;
            }
            if let Phase::Sending { slow: SlowSend::Waiting { since }, .. } = s.phase {
                next = Some(next.map_or(since + SLOW_SEND, |n: f64| n.min(since + SLOW_SEND)));
            }
        }
        (changed, next)
    }

    /// Whether [`Self::tell_slow`] would change anything at `now`.
    pub fn slow_writes(&self, now: f64) -> bool {
        self.sent.iter().any(|s| match s.phase {
            Phase::Sending { slow: SlowSend::Unstamped, .. } => true,
            Phase::Sending { slow: SlowSend::Waiting { since }, .. } => now + 1e-9 >= since + SLOW_SEND,
            _ => false,
        })
    }

    /// What [`Self::tell_slow`] returns when it changes nothing: when the next prompt turns slow.
    pub fn slow_next(&self) -> (bool, Option<f64>) {
        let next = self
            .sent
            .iter()
            .filter_map(|s| match s.phase {
                Phase::Sending { slow: SlowSend::Waiting { since }, .. } => Some(since + SLOW_SEND),
                _ => None,
            })
            .reduce(f64::min);
        (false, next)
    }

    /// Whether prompt `id` has been sending past [`SLOW_SEND`].
    pub fn slow(&self, id: &str) -> bool {
        self.get(id).is_some_and(|s| matches!(s.phase, Phase::Sending { slow: SlowSend::Slow, .. }))
    }

    pub fn sending(&self, id: &str) -> bool {
        self.state(id) == Some(State::Unconfirmed)
    }

    /// Takes prompt `id` out of the outbox, its row with it.
    pub fn take(&mut self, id: &str) -> Option<Sent> {
        let mut s = self.remove_entry(id)?;
        self.forget(&mut s);
        Some(s)
    }

    /// Filters dropped inbox items down to those still in flight for `session`.
    pub fn keep_in_inbox(&self, session: &str, old: Vec<InboxItem>) -> Vec<InboxItem> {
        old.into_iter()
            .filter(|item| {
                self.sent
                    .iter()
                    .any(|s| s.session == session && s.id == item.id && matches!(s.phase, Phase::Sending { .. } | Phase::Unconfirmed { .. } | Phase::Waiting { .. }))
            })
            .collect()
    }

    /// Window `by` closed or left the server with writes out: their replies won't come to any
    /// window, so a receipt check settles them.
    pub fn release(&mut self, by: u64) -> bool {
        let released: Vec<String> = self.sent.iter_mut().filter_map(|s| (!machine::step(s, Event::Released { by }).is_empty()).then(|| s.id.clone())).collect();
        for id in &released {
            self.persist(id, None);
        }
        !released.is_empty()
    }
}

impl Sent {
    pub fn new(session: &str, id: &str, draft: Entry, files: Vec<Attachment>, paths: Vec<PathAttachment>, inbox: bool) -> Self {
        Sent {
            session: session.into(),
            id: id.into(),
            draft,
            files,
            paths,
            inbox,
            prompt: None,
            phase: Phase::Sending { by: 0, then: None, handoff: 0, slow: SlowSend::Unstamped },
            journaled: false,
            operation: Default::default(),
            seq: store::next_seq(),
            row: store::Row::None,
            handoffs: 0,
            left_draft: LeftDraft::None,
        }
    }

    pub fn with_prompt(mut self, prompt: &Prompt) -> Self {
        self.prompt = Some(prompt.clone());
        self
    }

    pub fn state(&self) -> State {
        match self.phase {
            Phase::Waiting { .. } | Phase::Preparing => State::Waiting,
            Phase::Sending { .. } => State::Sending,
            Phase::Unconfirmed { .. } => State::Unconfirmed,
            Phase::Failed { .. } => State::Failed,
            Phase::Accepted => State::Accepted,
        }
    }

    /// What the phase says, for the bubble's status line.
    pub fn why(&self) -> &str {
        match &self.phase {
            Phase::Waiting { why } | Phase::Unconfirmed { why, .. } | Phase::Failed { why, .. } => why,
            Phase::Sending { .. } | Phase::Accepted | Phase::Preparing => "",
        }
    }

    /// How it ended so far; `None` while it's on its way for the first time.
    pub fn result(&self) -> Option<SendResult> {
        match &self.phase {
            Phase::Accepted => Some(SendResult::Accepted),
            Phase::Failed { .. } => Some(SendResult::Failed),
            Phase::Unconfirmed { .. } => Some(SendResult::Queued),
            Phase::Waiting { why } if !why.is_empty() => Some(SendResult::Queued),
            Phase::Waiting { .. } | Phase::Sending { .. } | Phase::Preparing => None,
        }
    }

    /// Whether this entry's operation creates a new session (`Start` or `Worktree`).
    pub fn creates(&self) -> bool {
        self.operation.creates()
    }

    /// The Edit or Delete waiting on the server's answer.
    pub fn then(&self) -> Option<AfterCheck> {
        match self.phase {
            Phase::Sending { then, .. } | Phase::Unconfirmed { then, .. } => then,
            _ => None,
        }
    }
}

/// How prompt `id`'s send ended so far.
pub fn send_result(host: &dyn SendFailedHost, id: &str) -> Option<SendResult> {
    host.unsent().get(id).and_then(Sent::result)
}

/// The prompt the outbox took last, if it took one since it held `before`.
pub fn newest_send(host: &dyn SendFailedHost, before: Option<&str>) -> Option<String> {
    host.unsent().sent.last().map(|s| s.id.clone()).filter(|id| Some(id.as_str()) != before)
}
