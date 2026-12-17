//! The outbox: every prompt this app sent that the server hasn't confirmed, one copy for all of a
//! server's windows (`windows::peer`). Each prompt's way is the machine in `machine.rs`; its row
//! in the database is `store.rs`'s. An absent HTTP reply isn't a rejected prompt: check inbox
//! admission and the exact message before replaying a journaled request with its original ID.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use opencode_kit::client::{PathAttachment, Prompt, Server, Write};
use opencode_kit::model::{Attachment, Delivery, Inbox, InboxItem, Message, PromptComment, Transcript};
use opencode_kit::wire_error::WireError;
use rune::TextEdit;
use rune::task::Queue;
use opencode_ui::prompt_history::Entry;

pub mod machine;
pub mod outbox;
pub mod reason;
pub mod receipt;
pub mod row;
pub mod store;
pub mod view;

pub use machine::{AfterCheck, Phase, SLOW_SEND, SlowSend};
pub use opencode_storage::StorageOp;
pub use opencode_runtime::SendResult;
pub use outbox::{
    enqueue_prepared, enqueue_prompt, enqueue_prompt_first, listen_outbox, open_outbox, outbox_action, pump_outbox, release_prepared, remap_first_after, restore_draft, retry_restored,
    show_outbox, steer_waiting_outbox, tick_outbox,
};
pub use view::{footer, footer_version};

use machine::{Effect, Event, Found, Verdict};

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
    fn live_writer(&self) -> Option<Queue<Write>> { None }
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
    /// Clears staged composer files, paths, quotes, and secrets when retrying a restored failed draft.
    fn clear_composer_attachments_and_quotes(&mut self);
    /// Appends a file attachment to the composer.
    fn add_composer_file(&mut self, file: Attachment);
    /// Appends a path attachment to the composer.
    fn add_composer_path(&mut self, path: PathAttachment);
    /// Appends a quote comment to the composer.
    fn push_composer_quote(&mut self, _: PromptComment) {}
    /// Attached environment secrets currently staged in the composer.
    fn composer_secrets(&self) -> Vec<opencode_kit::model::AttachedSecret> { Vec::new() }
    /// Restores attached environment secrets into `session` (or the active composer when `None`).
    fn restore_composer_secrets(&mut self, _session: Option<&str>, _: Vec<opencode_kit::model::AttachedSecret>) {}
    /// Drops any pending local mention echo entries associated with message `id`.
    fn retain_echoes_without(&mut self, _: &str) {}
    /// Removes a rejected/restored prompt from recall history (`removeHistoryEntry`, `model.ts:306`).
    fn remove_prompt_history(&mut self, _: &Entry) {}
    /// Restores a rejected prompt into a non-active `session`'s parked draft when empty; true if written.
    fn restore_inactive_draft(&mut self, _session: &str, _entry: Entry, _files: Vec<Attachment>, _paths: Vec<PathAttachment>, _quotes: Vec<PromptComment>) -> bool { false }
    /// Whether the restored prompt still has the composer's selection.
    fn matches_choice(&self, prompt: &Prompt) -> bool;
    fn compact_choice(&self) -> Option<bool>;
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
    receipts: rune::Latest<receipt::Batch>,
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
    pub(crate) sent: Vec<Sent>,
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
    }

    pub fn state(&self, id: &str) -> Option<State> {
        self.get(id).map(Sent::state)
    }

    pub fn get(&self, id: &str) -> Option<&Sent> {
        self.sent.iter().find(|s| s.id == id)
    }

    pub fn durable(&self, id: &str) -> Option<&Sent> {
        self.sent.iter().find(|s| s.journaled && s.id == id && s.phase != Phase::Accepted)
    }

    pub fn journaled(&self, id: &str) -> bool {
        self.sent.iter().any(|s| s.id == id && s.journaled)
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
        let at = self.sent.iter().position(|s| s.id == id)?;
        let mut s = self.sent.remove(at);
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

/// Steps prompt `id`'s machine and carries out what it says.
pub fn step_send(host: &mut dyn SendFailedHost, id: &str, event: Event) -> bool {
    let (before, after, effects) = {
        let Some(s) = host.unsent_mut().sent.iter_mut().find(|s| s.id == id) else { return false };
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

/// How prompt `id`'s send ended so far.
pub fn send_result(host: &dyn SendFailedHost, id: &str) -> Option<SendResult> {
    host.unsent().get(id).and_then(Sent::result)
}

/// The prompt the outbox took last, if it took one since it held `before`.
pub fn newest_send(host: &dyn SendFailedHost, before: Option<&str>) -> Option<String> {
    host.unsent().sent.last().map(|s| s.id.clone()).filter(|id| Some(id.as_str()) != before)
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
pub fn send_failed(host: &mut dyn SendFailedHost, id: &str, error: &WireError) -> bool {
    let (why, verdict) = {
        let Some(sent) = host.unsent().get(id) else { return false };
        if sent.phase == Phase::Accepted {
            return true;
        }
        opencode_kernel::diag_eprintln!("opencode-rune: prompt send failed: {error}");
        let why = if error.is_compact_unavailable() { opencode_i18n::t!("rune.composer.compact.unavailable").to_owned() } else if error.is_skill_load_error() {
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
            let verdict = if error.is_skill_load_error() || error.is_compact_unavailable() || code.is_some_and(|n| (400..500).contains(&n) && !matches!(n, 408 | 425 | 429)) {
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
pub fn check_sends(host: &mut dyn SendFailedHost) {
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
        check.receipts = rune::Latest::new(notify);
        check.receipts.request(ask, move |ask| {
            receipt::read_batch(&|path| server.read_media_refs(path), &session, ask, pending)
        });
    }
}

/// Drains storage mail and completed delivery receipt checks. A slow session's read never
/// holds another session's receipts (or new prompts) behind it.
pub fn poll_sends(host: &mut dyn SendFailedHost) -> bool {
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
pub fn judge_sends_by_page(host: &mut dyn SendFailedHost, _session: &str, messages: &[Message]) -> bool {
    messages.iter().fold(false, |changed, message| changed | accept_send(host, message.id()))
}

/// Marks any outbox prompt present in an inbox listing as admitted.
pub fn judge_sends_by_inbox(host: &mut dyn SendFailedHost, session: &str, ids: &[String]) -> bool {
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
pub fn admitted_send(host: &mut dyn SendFailedHost, id: &str) -> bool {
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
pub(crate) fn drop_cancelled(host: &mut dyn SendFailedHost, session: &str, id: &str) -> bool {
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
pub fn accept_send(host: &mut dyn SendFailedHost, id: &str) -> bool {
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
pub fn retry_send(host: &mut dyn SendFailedHost, id: &str) {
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
pub fn edit_failed_send(host: &mut dyn SendFailedHost, id: &str) {
    let Some(sent) = host.unsent().get(id).filter(|s| s.state() == State::Failed).cloned() else { return };
    if !host.is_session_here(&sent.session) || !host.composer().text.is_empty() || host.composer_has_attachments() {
        return;
    }
    outbox::restore_draft(host, sent);
    host.composer_mut().focused = true;
}
