//! Rewinding a session to a user message, undoing that rewind from its toast, and `/undo` +
//! `/redo`, matching OpenCode Desktop (`packages/app/src/session/revert.ts`,
//! `packages/session-ui/src/message/message-content.tsx`, `packages/app/src/composer/submit.ts`).
//! Each session's operations are [`machine::SessionRevert`] (`session/revert-machine.ts`).
//!
//! Acting updates the timeline and composer on the press: messages from the boundary onward
//! leave on the timeline's growth spring, the rewound prompt returns to the composer, and the
//! `"Reverted"` toast offers `"Undo"`. If the server refuses, or doesn't answer in 30 s, the
//! timeline, running state and composer draft roll back and a failure toast reports why. An
//! undelivered prompt is withdrawn instead, its words back in the composer once the server lets
//! it go.

pub mod machine;
pub mod limit_recall;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::time::Duration;

use opencode_kit::client::{PathAttachment, Ticket, TicketKind, Write};
use opencode_kit::mention::{self, MentionKind};
use opencode_kit::model::{self, Attachment, Inbox, Message, PromptComment, SessionInfo, Transcript};
use opencode_kit::wire_error::WireError;
use opencode_runtime::{ContextFile, DehydratedFile};
use opencode_ui::popup::{Align, Item, Menu};
use rune::machine::Attempt;
use rune::{El, Tx, icon};
use rune_theme_opencode::icons as ic;
use serde_json::Value;
use session_view::palette::Pal;

pub use session_view::composer::history::Entry;

use machine::{Doubt, Effect, Event, Operation, Rollback, SessionRevert, State};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedDraft {
    pub entry: Entry,
    pub caret: usize,
    pub files: Vec<Attachment>,
    /// Durable SQLite blob attachment `(slot, stub)` entries not yet hydrated into `files`.
    pub dehydrated: Vec<(usize, DehydratedFile)>,
    pub paths: Vec<PathAttachment>,
    /// The staged code-context cards the draft carries, which a rewind must not drop.
    pub context: Vec<ContextFile>,
    pub quotes: Vec<PromptComment>,
}

impl SavedDraft {
    /// The same words, pills, files, paths, context and quotes, wherever the caret is.
    pub fn same_words(&self, other: &SavedDraft) -> bool {
        self.entry == other.entry
            && self.files == other.files
            && self.dehydrated == other.dehydrated
            && self.paths == other.paths
            && self.context == other.context
            && self.quotes == other.quotes
    }

    pub fn is_empty(&self) -> bool {
        self.entry.text.trim().is_empty()
            && self.files.is_empty()
            && self.dehydrated.is_empty()
            && self.paths.is_empty()
            && self.context.is_empty()
            && self.quotes.is_empty()
    }
}

/// The Rewound toast's Undo: the server, session and rewind (`attempt`) it undoes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoRewind {
    pub server: String,
    pub session: String,
    pub attempt: Attempt,
}

#[derive(Default)]
pub struct RewindState {
    /// The message whose menu is open: `(session_id, message_id)`.
    pub menu: Option<(String, String)>,
    /// Each `(server, session)`'s rewinds, undos and redos (`machine.rs`).
    pub(crate) sessions: HashMap<(String, String), SessionRevert>,
    /// Failed step keys (`{server}\0{session_id}:{assistant_id}:{created_ms}`) whose prompt was
    /// already recalled on a limit/Go refusal.
    pub(crate) recalled: HashSet<String>,
    /// Bounded MRU cache of each session's newest visible user ID (interior-mutable so `&self`
    /// row-stamp reads never bump `REWIND`'s tracked slot version).
    latest_user: RefCell<Vec<LatestUser>>,
}

impl RewindState {
    /// A rewind, undo or redo of `session` is on its way on any server (conservative guard for
    /// callers without a server key).
    pub fn busy(&self, session: &str) -> bool {
        self.sessions.iter().any(|((_, s), r)| s.as_str() == session && r.running())
    }
    /// A rewind, undo or redo of `session` on `server` is on its way: another waits for it.
    pub fn busy_on(&self, server: &str, session: &str) -> bool {
        self.get_session(server, session).is_some_and(SessionRevert::running)
    }
    pub fn menu_is(&self, session: &str, message_id: &str) -> bool {
        self.menu.as_ref().is_some_and(|(s, m)| s == session && m == message_id)
    }
    pub fn menu_open_on(&self, message_id: &str) -> bool { self.menu.as_ref().is_some_and(|(_, m)| m == message_id) }

    fn get_session(&self, server: &str, session: &str) -> Option<&SessionRevert> { self.sessions.iter().find_map(|((srv, sid), rev)| (srv.as_str() == server && sid.as_str() == session).then_some(rev)) }
}

/// Object-safe host boundary for session timeline Rewind (`/undo`, `/redo`, `"Reverted"` toast,
/// staged revert commits, and user/assistant message actions menus).
pub trait RewindHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback {
    fn rewind(&self) -> &RewindState;
    fn rewind_mut(&mut self) -> &mut RewindState;
    fn session(&self, session: &str) -> Option<&SessionInfo>;
    fn set_session_revert(&mut self, session: &str, revert: Option<String>);
    fn transcript(&self, session: &str) -> Option<&Transcript>;
    /// Truncates `session`'s loaded hot messages to `keep`, recording the edit when shortened.
    fn truncate_transcript(&mut self, session: &str, keep: usize);
    fn inbox(&self, session: &str) -> Option<&Inbox>;
    fn inbox_mut(&mut self, session: &str) -> Option<&mut Inbox>;
    /// Whether `message_id` is an optimistic transcript echo still awaiting server promotion.
    fn is_unpromoted_prompt(&self, _session: &str, _message_id: &str) -> bool { false }
    fn rewind_server(&self) -> &str;
    /// Runs `f` checked out on `server`, restoring the previous checkout afterwards.
    /// Returns `false` when this window has no half for `server`. Active-server calls run
    /// directly via `on_server` without calling this hook.
    fn with_rewind_server(&mut self, server: &str, f: &mut dyn FnMut(&mut dyn RewindHost)) -> bool {
        let _ = (server, f);
        false
    }
    /// Whether `session`'s composer or parked draft slot belongs to `rewind_server()`.
    fn owns_draft(&self, _session: &str) -> bool { true }
    fn capture_draft(&self, session: &str) -> SavedDraft;
    fn apply_draft(&mut self, session: &str, draft: SavedDraft);
    fn exit_shell(&mut self) {}
    fn mention_title(&self, _session_id: &str) -> Option<String> { None }
    fn resolve_skill_id(&self, _name_or_id: &str) -> Option<&str> { None }
    fn stop_running_family(&mut self, _session: &str) -> Vec<String> { Vec::new() }
    fn restore_running(&mut self, _sessions: Vec<String>) {}
    fn is_simulated(&self) -> bool { false }
    fn assistive(&self) -> bool { false }
    fn clear_playback(&mut self, _session: &str) {}
    fn send_write(&mut self, _write: Write) -> bool { false }
    fn status_text(&self) -> &str { "" }
    fn format_wire_error(&self, err: &WireError) -> String { err.to_string() }
    fn touch_peer(&mut self) {}
    fn toast_rewound(&mut self, undo: UndoRewind) -> u64;
    fn toast_rewind_failed(&mut self, title: String, description: String) -> u64;
    fn toast_dismiss_id(&mut self, id: u64);
    fn dismiss_rewound_toast(&mut self, session: &str);
    fn popup_open_at(&self, _anchor: &str) -> bool { false }
    fn dismiss_popup(&mut self, _tx: &mut Tx) {}
    fn open_message_popup(&mut self, _menu: Menu, _anchor: String, _session: String, _message_id: String, _tx: &mut Tx) {}
    fn queue_pending(&mut self, _session: &str, _message_id: &str, _tx: &mut Tx) {}
    fn withdraw_pending(&mut self, _session: &str, _message_id: &str, _tx: &mut Tx) {}
    fn fork_from_message(&mut self, _session: &str, _message_id: &str, _tx: &mut Tx) {}
}

fn on_server<R>(host: &mut dyn RewindHost, server: &str, f: impl FnOnce(&mut dyn RewindHost) -> R) -> Option<R> {
    if host.rewind_server() == server {
        return Some(f(host));
    }
    let mut slot = Some(f);
    let mut out = None;
    let ran = host.with_rewind_server(server, &mut |h| {
        if let Some(cb) = slot.take() {
            out = Some(cb(h));
        }
    });
    ran.then_some(out).flatten()
}

fn session_revert_owned(host: &dyn RewindHost, session: &str) -> Option<String> { host.session(session).and_then(|i| i.revert().map(str::to_owned)) }

/// Whether `session` is a root session (subagent sessions hide rewind and fork).
pub fn can_rewind_session(host: &dyn RewindHost, session: &str) -> bool { host.session(session).is_none_or(|i| i.parent.is_none()) }

/// Visible user messages before `session`'s staged revert boundary, in chronological order.
pub fn visible_user_ids(host: &dyn RewindHost, session: &str) -> Vec<String> {
    let revert = host.session(session).and_then(SessionInfo::revert);
    let Some(t) = host.transcript(session) else { return Vec::new() };
    t.visible_user_message_ids(revert).into_iter().map(str::to_owned).collect()
}

/// What `/undo` rewinds to (`revert-machine.ts` `undo.requested`): the newest user message
/// before the session's boundary, an undelivered one in the inbox included (which Undo withdraws).
fn undo_target(host: &dyn RewindHost, session: &str) -> Option<String> {
    let boundary = host.session(session).and_then(SessionInfo::revert);
    let waiting = host
        .inbox(session)
        .into_iter()
        .flat_map(|i| i.items.iter().map(|i| i.id.as_str()))
        .rfind(|id| boundary.is_none_or(|b| *id < b));
    if let Some(id) = waiting { return Some(id.to_owned()); }
    with_latest_user_id(host, session, |l| l.map(str::to_owned))
}

/// Whether `/undo` and `⌘K → Undo` are enabled on the open session.
pub fn can_undo_session(host: &dyn RewindHost) -> bool {
    let Some(id) = host.active_session_id() else { return false };
    can_rewind_session(host, id) && !host.rewind().busy_on(host.rewind_server(), id) && undo_target(host, id).is_some()
}

/// Whether `/redo` and `⌘K → Redo` are enabled on the open session.
pub fn can_redo_session(host: &dyn RewindHost) -> bool {
    let Some(id) = host.active_session_id() else { return false };
    can_rewind_session(host, id) && !host.rewind().busy_on(host.rewind_server(), id) && host.session(id).is_some_and(SessionInfo::has_revert)
}

/// Builds the composer draft to restore from user message `(id, body)` using `host` for
/// session-mention titles and skill ID resolution.
pub fn draft_from_message(host: &dyn RewindHost, id: &str, body: &str) -> SavedDraft { draft_from_message_with(id, body, |sid| host.mention_title(sid), |val| host.resolve_skill_id(val).map(str::to_owned)) }

/// Pure builder for restoring a [`SavedDraft`] from user message `(id, body)`.
pub fn draft_from_message_with(
    id: &str,
    body: &str,
    mention_title: impl Fn(&str) -> Option<String>,
    resolve_skill_id: impl Fn(&str) -> Option<String>,
) -> SavedDraft {
    let paths = mention::user_path_attachments(id).to_vec();
    let mut clean = body;
    for p in paths.iter().rev() {
        let line = format!("Attached file: `{}`", p.path);
        if let Some(head) = clean.strip_suffix(&line) {
            clean = head.strip_suffix('\n').unwrap_or(head);
        }
    }
    let (shown, pills) = restore_pills(id, clean, mention_title, resolve_skill_id);
    let caret = shown.len();
    SavedDraft {
        entry: Entry { text: shown, pills },
        caret,
        files: model::user_files(id).to_vec(),
        dehydrated: Vec::new(),
        paths,
        context: Vec::new(),
        quotes: model::user_comments(id).to_vec(),
    }
}

/// Rewinds `session` to user message `message_id` (the message menu's Undo or Revert to here),
/// or withdraws it when it's still in the inbox.
pub fn rewind_to(host: &mut dyn RewindHost, session: &str, message_id: &str, _tx: &mut Tx) {
    close_message_menu(host);
    if !can_rewind_session(host, session) || host.rewind().busy_on(host.rewind_server(), session) { return; }
    // An undelivered inbox prompt has no history to rewind: withdraw it into the composer.
    if let Some(item) = host.inbox(session).and_then(|i| i.items.iter().find(|x| x.id == message_id)).cloned() {
        let mut draft = draft_from_message(host, &item.id, &item.text);
        if draft.files.is_empty() { draft.files = item.files; }
        let operation = Operation::Withdraw { message: message_id.to_owned(), draft };
        let now = host.clock();
        step_revert(host, session, Event::Requested { operation, now });
        return;
    }
    let Some(body) = host.transcript(session).and_then(|t| {
        t.messages.iter().find_map(|m| match m {
            Message::User { id, text } if id == message_id => Some(text.as_cow().into_owned()),
            _ => None,
        })
    }) else {
        return;
    };
    if host.is_unpromoted_prompt(session, message_id) {
        let (draft, now) = (draft_from_message(host, message_id, &body), host.clock());
        step_revert(host, session, Event::Requested { operation: Operation::Withdraw { message: message_id.to_owned(), draft }, now });
        return;
    }

    let prior = session_revert_owned(host, session);
    let owns = host.owns_draft(session);
    let prior_draft = if owns { host.capture_draft(session) } else { SavedDraft::default() };
    let restored = draft_from_message(host, message_id, &body);
    let stopped = host.stop_running_family(session);
    let server = host.rewind_server().to_owned();
    let attempt = host.rewind_mut().sessions.entry((server.clone(), session.to_owned())).or_default().next_attempt();

    // Shown on the press: the rows leave, the prompt comes back, the toast offers Undo.
    if host.is_simulated() { host.clear_playback(session); }
    host.set_session_revert(session, Some(message_id.to_owned()));
    if owns { host.exit_shell(); host.apply_draft(session, restored.clone()); }
    let toast = host.toast_rewound(UndoRewind { server, session: session.to_owned(), attempt });

    let rollback = Rollback { revert: prior.clone(), stopped, draft: owns.then(|| prior_draft.clone()), left: Some(restored.clone()), toast: Some(toast) };
    let operation = Operation::Rewind { message: message_id.to_owned(), prior, draft: prior_draft, restored, rollback };
    let now = host.clock();
    step_revert(host, session, Event::Requested { operation, now });
}

/// `/undo` and `⌘K → Undo`: rewinds to the newest user message before the session's boundary,
/// or withdraws it when it's still undelivered (`revert-machine.ts` `undo.requested`).
pub fn undo_last(host: &mut dyn RewindHost, tx: &mut Tx) -> bool {
    let Some(session) = host.active_session_id().map(str::to_owned) else { return false };
    if host.rewind().busy_on(host.rewind_server(), &session) { return false; }
    let Some(last) = undo_target(host, &session) else { return false };
    rewind_to(host, &session, &last, tx);
    true
}

/// Alias for [`undo_last`].
pub fn undo(host: &mut dyn RewindHost, tx: &mut Tx) -> bool { undo_last(host, tx) }

/// `/redo` and `⌘K → Redo`: restores every reverted message at once and leaves the composer alone.
pub fn redo_revert(host: &mut dyn RewindHost, _tx: &mut Tx) -> bool {
    let Some(session) = host.active_session_id().map(str::to_owned) else { return false };
    if !can_rewind_session(host, &session) || host.rewind().busy_on(host.rewind_server(), &session) { return false; }
    let Some(prior) = session_revert_owned(host, &session) else { return false };
    host.set_session_revert(&session, None);
    let rollback = Rollback { revert: Some(prior), ..Rollback::default() };
    let now = host.clock();
    step_revert(host, &session, Event::Requested { operation: Operation::Redo { rollback }, now });
    true
}

/// Alias for [`redo_revert`].
pub fn redo(host: &mut dyn RewindHost, tx: &mut Tx) -> bool { redo_revert(host, tx) }

/// `Undo` on the `"Reverted"` toast: bound to its session and rewind, even after switching
/// tabs, and puts back the unsent draft that was in the composer. An older toast's Undo, or
/// one whose rewind another boundary replaced, does nothing.
pub fn undo_rewind(host: &mut dyn RewindHost, undo: UndoRewind, _tx: &mut Tx) {
    let (attempt, prior) = match host.rewind().get_session(&undo.server, &undo.session).map(|r| r.state.clone()) {
        Some(State::Restored { attempt, prior, .. }) if attempt == undo.attempt => (attempt, prior),
        Some(State::Running { attempt, operation: Operation::Rewind { prior, .. }, .. }) if attempt == undo.attempt => (attempt, prior),
        _ => return,
    };
    let UndoRewind { server, session, .. } = undo;
    let ran = on_server(host, &server, |h| {
        let draft = h.owns_draft(&session).then(|| h.capture_draft(&session));
        let rollback = Rollback { revert: session_revert_owned(h, &session), draft, ..Rollback::default() };
        h.set_session_revert(&session, prior);
        let now = h.clock();
        step_revert(h, &session, Event::ToastUndo { attempt, now, rollback });
    })
    .is_some();
    if !ran {
        host.rewind_mut().sessions.remove(&(server, session));
        host.toast_fail(opencode_i18n::t!("common.requestFailed").to_owned(), opencode_i18n::t!("rune.send.disconnected").to_owned());
    }
}

/// Steps `session`'s revert machine on the currently checked-out server and carries out what it says.
fn step_revert(host: &mut dyn RewindHost, session: &str, event: Event) {
    let key = (host.rewind_server().to_owned(), session.to_owned());
    let effects = host.rewind_mut().sessions.entry(key).or_default().step(event);
    for effect in effects { revert_effect(host, session, effect); }
    host.touch_peer();
}

fn revert_effect(host: &mut dyn RewindHost, session: &str, effect: Effect) {
    match effect {
        Effect::Run { attempt, operation } => {
            let write = match &operation {
                Operation::Withdraw { message, .. } => Write::Cancel { session: session.to_owned(), item: message.clone() },
                Operation::Rewind { message, .. } => Write::RevertStage { session: session.to_owned(), message: message.clone(), settle: true },
                Operation::Redo { .. } | Operation::UndoRewind { prior: None, .. } => Write::RevertClear(session.to_owned()),
                Operation::UndoRewind { prior: Some(prior), .. } => Write::RevertStage { session: session.to_owned(), message: prior.clone(), settle: false },
            };
            // The fixture and the storybook act as if the server agreed at once.
            if host.is_simulated() { step_revert(host, session, Event::Succeeded { attempt }); return; }
            let ticket = Ticket { kind: TicketKind::Revert, session: session.to_owned(), attempt: attempt.0 };
            if !host.send_write(Write::Tracked { ticket, write: Box::new(write) }) {
                let why = host.status_text().to_owned();
                let now = host.clock();
                step_revert(host, session, Event::Failed { attempt, why, now });
            }
        }
        Effect::Undo { rollback, why } => {
            if let Some(rollback) = rollback {
                host.set_session_revert(session, rollback.revert);
                host.restore_running(rollback.stopped);
                if let Some(id) = rollback.toast { host.toast_dismiss_id(id); }
                // Only while the composer still holds what the press put there: words typed
                // while waiting stay, as when a rolled-back rewind lands late.
                if let Some(draft) = rollback.draft
                    && host.owns_draft(session)
                    && rollback.left.as_ref().is_none_or(|left| host.capture_draft(session).same_words(left))
                {
                    host.apply_draft(session, draft);
                }
            }
            let why = why.split_once(": ").map_or(why.as_str(), |(_, why)| why).to_owned();
            let id = host.toast_rewind_failed(opencode_i18n::t!("common.requestFailed").to_owned(), why);
            let key = (host.rewind_server().to_owned(), session.to_owned());
            if let Some(r) = host.rewind_mut().sessions.get_mut(&key) { r.set_doubt_toast(id); }
        }
        // `revert.ts` `restore`: the withdrawn prompt replaces the draft.
        Effect::RestoreMessage { message, draft } => {
            if let Some(inbox) = host.inbox_mut(session) { inbox.remove(&message); }
            model::set_user_files(&message, Vec::new());
            if host.owns_draft(session) { host.exit_shell(); host.apply_draft(session, draft); }
        }
        Effect::RestoreDraft { draft } if host.owns_draft(session) => host.apply_draft(session, draft),
        Effect::RestoreDraft { .. } => {}
        // The server holds the boundary of a rewind that was rolled back: it shows, and its
        // prompt comes back unless something was typed over the rolled-back draft since.
        Effect::Land { attempt, boundary, rolled_back, restored } => {
            host.set_session_revert(session, Some(boundary));
            if host.owns_draft(session) && host.capture_draft(session).same_words(&rolled_back) { host.exit_shell(); host.apply_draft(session, restored); }
            let server = host.rewind_server().to_owned();
            let _ = host.toast_rewound(UndoRewind { server, session: session.to_owned(), attempt });
        }
        Effect::DismissToast => host.dismiss_rewound_toast(session),
        Effect::DismissToastId(id) => host.toast_dismiss_id(id),
    }
}

/// `Incoming::Settled` for a revert ticket.
pub fn revert_settled(host: &mut dyn RewindHost, session: &str, attempt: u32, result: Result<(), WireError>) {
    let attempt = Attempt(attempt);
    let event = match result {
        Ok(()) => Event::Succeeded { attempt },
        Err(e) => Event::Failed { attempt, why: host.format_wire_error(&e), now: host.clock() },
    };
    step_revert(host, session, event);
}

/// Each frame: an operation past its 30 s bound fails as it got. True when one did.
pub fn revert_timeouts(host: &mut dyn RewindHost, tx: &mut Tx) -> bool {
    let now = host.clock();
    let due: Vec<(String, String)> = host
        .rewind()
        .sessions
        .iter()
        .filter(|(_, r)| r.due().is_some_and(|d| now + 1e-9 >= d))
        .map(|(key, _)| key.clone())
        .collect();
    let changed = !due.is_empty();
    for key in due {
        let ran = on_server(host, &key.0, |h| step_revert(h, &key.1, Event::Due { now })).is_some();
        if !ran { host.rewind_mut().sessions.remove(&key); }
    }
    if let Some(next) = host.rewind().sessions.values().filter_map(SessionRevert::due).reduce(f64::min) {
        tx.wake_after(Duration::from_secs_f64((next - now).max(0.0)));
    }
    changed
}

pub fn set_session_revert(host: &mut dyn RewindHost, session: &str, revert: Option<String>) { host.set_session_revert(session, revert); }

/// Commits a staged revert locally right before sending a new prompt (`composer/submit.ts`),
/// so the reverted tail is dropped and the new prompt isn't hidden behind the old boundary.
pub fn commit_staged_revert(host: &mut dyn RewindHost, session: &str) -> bool {
    let Some(boundary) = session_revert_owned(host, session) else { return false };
    host.set_session_revert(session, None);
    step_revert(host, session, Event::Committed);
    if let Some(inbox) = host.inbox_mut(session) { inbox.retain_items(|i| i.id < boundary); }
    if let Some(keep) = host.transcript(session).map(|t| t.visible_len(Some(&boundary))) {
        host.truncate_transcript(session, keep);
    }
    host.dismiss_rewound_toast(session);
    true
}

/// Opens message `message_id`'s menu from its footer's actions, as Desktop's `Menu` opens from
/// its trigger (`message-content.tsx:426-503`), or closes it when it's the one open.
pub fn toggle_message_menu(host: &mut dyn RewindHost, session: &str, message_id: &str, tx: &mut Tx) {
    let key = menu_key(message_id);
    if host.rewind().menu_is(session, message_id) && host.popup_open_at(&key) {
        tx.instant();
        host.dismiss_popup(tx);
        return;
    }
    let Some(menu) = message_menu(host, session, message_id) else { return };
    host.rewind_mut().menu = Some((session.to_owned(), message_id.to_owned()));
    host.open_message_popup(menu, key, session.to_owned(), message_id.to_owned(), tx);
}

/// Callback invoked by the host when a message popup opened via
/// [`RewindHost::open_message_popup`] closes or selects an item.
pub fn on_message_menu_picked(host: &mut dyn RewindHost, session: &str, message_id: &str, picked: Option<&str>, tx: &mut Tx) {
    close_message_menu(host);
    if let Some(id) = picked {
        run_message_item(host, session, message_id, id, tx);
    }
}

pub fn close_message_menu(host: &mut dyn RewindHost) { host.rewind_mut().menu = None; }

/// What a `session.revert.*` event says of the session's boundary: `Some(Some(id))` staged at
/// `id`, `Some(None)` cleared or committed.
pub fn reported(ty: &str, data: &Value) -> Option<Option<String>> {
    match ty {
        "session.revert.staged" => Some(data["revert"]["messageID"].as_str().map(str::to_owned)),
        "session.revert.cleared" | "session.revert.committed" => Some(None),
        _ => None,
    }
}

/// A `session.revert.*` event in this window: its machine takes the echo of its own request, or
/// a change from elsewhere. While its later requests are still out, the boundary it shows is
/// the last one's, which a stale echo mustn't overwrite: that boundary is returned.
pub fn landed(host: &mut dyn RewindHost, ty: &str, data: &Value, sid: &str) -> Option<Option<String>> {
    let reported = reported(ty, data)?;
    if host.rewind().get_session(host.rewind_server(), sid).is_none() { return None; }
    let event = if ty == "session.revert.committed" { Event::Committed } else { Event::Reported(reported) };
    step_revert(host, sid, event);
    host.rewind().get_session(host.rewind_server(), sid)?.expected().cloned()
}

/// A fresh read of the sessions (a reconnect's): a rolled-back rewind whose boundary the server
/// now holds landed after all.
pub fn read_sessions(host: &mut dyn RewindHost) {
    let h: &dyn RewindHost = host;
    let server = h.rewind_server();
    let doubtful: Vec<(String, Option<String>)> = h
        .rewind()
        .sessions
        .iter()
        .filter(|((srv, _), r)| srv.as_str() == server && r.doubtful())
        .map(|((_, id), _)| (id.clone(), session_revert_owned(h, id)))
        .collect();
    for (sid, revert) in doubtful {
        step_revert(host, &sid, Event::Read(revert));
    }
}

/// `sid`'s inbox changed: a withdrawal whose cancel failed, whose prompt left the inbox without
/// reaching the transcript, was cancelled after all.
pub fn inbox_changed(host: &mut dyn RewindHost, sid: &str) {
    let Some(State::Doubtful { doubt: Doubt::Withdraw { message, .. }, .. }) =
        host.rewind().get_session(host.rewind_server(), sid).map(|r| &r.state)
    else {
        return;
    };
    let message = message.clone();
    let queued = host.inbox(sid).is_some_and(|i| i.items.iter().any(|i| i.id == message));
    let delivered = host.transcript(sid).is_some_and(|t| t.messages.iter().any(|m| m.id() == message));
    if !queued && !delivered {
        step_revert(host, sid, Event::Withdrawn { message });
    }
}

/// The key of message `id`'s footer actions, which its menu opens from.
fn menu_key(id: &str) -> String { format!("user-menu-{id}") }

/// A delivered prompt's actions after Copy in its hover footer (`message-content.tsx:440-498`'s
/// items as buttons): Fork from here, then Undo on the newest prompt or Revert to here on an older
/// one, where the session can rewind (a subagent's can't fork or rewind). The row carries the menu's
/// key, so [`toggle_message_menu`] opens the menu from it. Its right-click menu has the rest.
pub fn user_actions<H: RewindHost + 'static>(host: &H, p: &Pal, session: &str, id: &str) -> Option<El> {
    if session.is_empty() || !can_rewind_session(host, session) { return None; }
    let busy = host.rewind().busy_on(host.rewind_server(), session);
    let latest = is_latest_user(host, session, id);
    let turn = host.assistive()
        .then(|| host.transcript(session).and_then(|t| t.hot_index_of(id).map(|i| session_view::timeline::turn_of(t, i).0)))
        .flatten();
    let button = |key: &str, label: &'static str, glyph: &'static rune::Icon, item: &'static str| {
        let (sid, mid) = (session.to_owned(), id.to_owned());
        let b = session_view::timeline::user_action_button(p, format!("{key}-{id}"), label);
        let b = match turn { Some(n) => b.label(format!("{label} ({n})")), None => b }
            .child(icon(glyph, 14.0).color(p.icon_muted));
        if busy {
            b.inert().opacity(0.5)
        } else {
            b.on_press(move |s: &mut H, tx: &mut Tx| run_message_item(s, &sid, &mid, item, tx))
        }
    };
    let fork = button("fork", opencode_i18n::t!("ui.message.forkMessage"), &ic::FORK, "fork");
    let revert = if latest {
        button("revert", opencode_i18n::t!("ui.message.undoMessage"), &ic::OUTLINE_UNDO, "revert")
    } else {
        button("revert", opencode_i18n::t!("ui.message.revertMessage"), &ic::RESET, "revert")
    };
    Some(rune::row().key(menu_key(id)).gap(4.0).center_y().child(fork).child(revert))
}

/// What [`user_actions`] shows for prompt `id`, for its row's memo key.
pub fn user_actions_version(host: &dyn RewindHost, session: &str, id: &str) -> u64 {
    if session.is_empty() || !can_rewind_session(host, session) { return 0; }
    let latest = is_latest_user(host, session, id);
    1 | (u64::from(latest) << 1) | (u64::from(host.rewind().busy_on(host.rewind_server(), session)) << 2) | (u64::from(host.assistive()) << 3)
}

const MAX_LATEST_USER: usize = 16;
#[derive(PartialEq, Eq)]
struct MsgKey { rev: u64, len: usize, ptr: usize, cold_len: usize, cold_last: usize, mask: u8 }
struct LatestUser {
    key: MsgKey, server: Box<str>, session: Box<str>, revert: Option<Box<str>>,
    ends: [Option<Box<str>>; 3], latest: Option<Box<str>>,
}
fn msg_key(t: &Transcript) -> (MsgKey, [Option<&str>; 3]) {
    let (m, cold) = (&t.messages, t.cold_chunks());
    let pts = [m.first(), m.get(m.len() / 2), m.last()];
    let mask = pts.iter().enumerate().fold(0u8, |a, (i, p)| a | (u8::from(matches!(p, Some(Message::User { .. }))) << i));
    let key = MsgKey { rev: t.structural_rev(), len: m.len(), ptr: m.as_ptr() as usize, cold_len: cold.len(), cold_last: cold.last().map_or(0, model::ColdChunk::ptr_id), mask };
    (key, pts.map(|p| p.map(Message::id)))
}

fn latest_visible_user<'t>(t: &'t Transcript, revert: Option<&str>) -> Option<&'t str> {
    let end = match revert { None => Some(t.messages.len()), Some(b) => t.hot_index_of(b) };
    match end {
        Some(pos) => pos
            .checked_sub(1)
            .and_then(|i| t.prev_user_at_or_before(i))
            .and_then(|i| match t.messages.get(i) { Some(Message::User { id, .. }) => Some(id.as_str()), _ => None })
            .or_else(|| t.cold_chunks().iter().rev().find_map(|c| c.user_ids().last()).map(Box::as_ref)),
        None => t.visible_user_message_ids(revert).last().copied(),
    }
}

/// Runs `f` with the newest visible user message before `session`'s staged revert boundary.
/// Bypasses the cache for unloaded boundaries, whose `user_created` timestamps can change without `structural_rev`.
fn with_latest_user_id<R>(host: &dyn RewindHost, session: &str, f: impl FnOnce(Option<&str>) -> R) -> R {
    let Some(t) = host.transcript(session) else { return f(None) };
    let revert = host.session(session).and_then(SessionInfo::revert);
    if revert.is_some_and(|b| !t.contains_id(b)) { return f(t.visible_user_message_ids(revert).last().copied()); }
    let (server, (key, ends)) = (host.rewind_server(), msg_key(t));
    let cache = &host.rewind().latest_user;
    if let Ok(mut list) = cache.try_borrow_mut()
        && let Some(pos) = list.iter().rposition(|e| {
            e.key == key && e.session.as_ref() == session && e.server.as_ref() == server
                && e.revert.as_deref() == revert && e.ends.iter().zip(&ends).all(|(a, b)| a.as_deref() == *b)
        })
    {
        if pos + 1 < list.len() { let e = list.remove(pos); list.push(e); }
        return f(list.last().and_then(|e| e.latest.as_deref()));
    }
    let latest = latest_visible_user(t, revert);
    if let Ok(mut list) = cache.try_borrow_mut() {
        if let Some(pos) = list.iter().rposition(|e| e.server.as_ref() == server && e.session.as_ref() == session) { list.remove(pos); }
        else if list.len() >= MAX_LATEST_USER { list.remove(0); }
        list.push(LatestUser { key, server: server.into(), session: session.into(), revert: revert.map(Into::into), ends: ends.map(|s| s.map(Into::into)), latest: latest.map(Into::into) });
    }
    f(latest)
}

fn is_latest_user(host: &dyn RewindHost, session: &str, id: &str) -> bool { with_latest_user_id(host, session, |l| l == Some(id)) }

/// Message `mid`'s menu from its footer: [`message_items`] in a menu of their own.
fn message_menu(host: &dyn RewindHost, session: &str, mid: &str) -> Option<Menu> {
    let menu = Menu::new(opencode_i18n::t!("ui.message.moreActions")).above().align(Align::End).min_width(160.0);
    message_items(host, session, mid, menu)
}

/// Message `mid`'s items after `menu`'s, as Desktop builds them (`message-content.tsx:440-498`):
/// when it was sent (or Pending), then Move to queue on a steer, Copy message, Fork from here
/// on a delivered message, and last, after a rule, Delete on a steer or Undo (the newest prompt)
/// or Revert to here where the session can rewind. A subagent's session can't fork or rewind. A
/// reply has when it was written and Copy message.
pub fn message_items(host: &dyn RewindHost, session: &str, mid: &str, mut menu: Menu) -> Option<Menu> {
    let now_ms = host.now_ms();
    if let Some(reply) = reply_body(host, session, mid) {
        if let Some(when) = sent_label(mid, now_ms) {
            menu = menu.group(when).separator();
        }
        return Some(menu.item(Item::new("copy", opencode_i18n::t!("ui.message.copyMessage")).icon(&ic::OUTLINE_COPY).enabled(!reply.trim().is_empty())));
    }
    let delivered = message_body(host, session, mid);
    let pending = delivered.is_none();
    let body = delivered.or_else(|| pending_body(host, session, mid))?;
    let root = can_rewind_session(host, session);
    let busy = host.rewind().busy_on(host.rewind_server(), session);
    let when = if pending { opencode_i18n::t!("ui.message.pending").to_owned() } else { sent_label(mid, now_ms).unwrap_or_default() };
    if !when.is_empty() {
        menu = menu.group(when).separator();
    }
    if root && pending {
        menu = menu.item(Item::new("queue", opencode_i18n::t!("ui.message.moveToQueue")).icon(&ic::BULLET_LIST).enabled(!busy));
    }
    menu = menu.item(Item::new("copy", opencode_i18n::t!("ui.message.copyMessage")).icon(&ic::OUTLINE_COPY).enabled(!body.trim().is_empty()));
    if !root {
        // Official `timeline-actions.ts:36-45`: child sessions omit fork, revert, and pending actions.
        return Some(menu);
    }
    if pending {
        return Some(menu.separator().item(Item::new("delete", opencode_i18n::t!("ui.message.deletePending")).icon(&ic::OUTLINE_TRASH).danger(true).enabled(!busy)));
    }
    menu = menu.item(Item::new("fork", opencode_i18n::t!("ui.message.forkMessage")).icon(&ic::FORK).enabled(!busy));
    let latest = is_latest_user(host, session, mid);
    let revert = if latest {
        Item::new("revert", opencode_i18n::t!("ui.message.undoMessage")).icon(&ic::OUTLINE_UNDO).enabled(!busy)
    } else {
        Item::new("revert", opencode_i18n::t!("ui.message.revertMessage")).icon(&ic::RESET).enabled(!busy)
    };
    Some(menu.separator().item(revert))
}

/// Runs message item `id` ([`message_items`]) on message `mid`.
pub fn run_message_item(host: &mut dyn RewindHost, sid: &str, mid: &str, id: &str, tx: &mut Tx) {
    match id {
        "queue" => host.queue_pending(sid, mid, tx),
        "copy" => {
            if let Some(body) = message_body(host, sid, mid).or_else(|| pending_body(host, sid, mid)).or_else(|| reply_body(host, sid, mid)) {
                tx.copy(body);
            }
        }
        "fork" => host.fork_from_message(sid, mid, tx),
        "revert" => {
            // The menu closes in its frame, but the rows it reverts leave on their own exits, as
            // a revert from anywhere else does.
            tx.animated();
            rewind_to(host, sid, mid, tx);
        }
        "delete" => host.withdraw_pending(sid, mid, tx),
        _ => {}
    }
}

/// A reply's words: its text parts, a blank line apart.
fn reply_body(host: &dyn RewindHost, session: &str, mid: &str) -> Option<String> {
    let t = host.transcript(session)?;
    t.messages.iter().find_map(|m| match m {
        Message::Assistant(a) if a.id == mid => {
            let texts: Vec<String> = a
                .parts
                .iter()
                .filter_map(|p| match p {
                    model::Part::Text { text } if !text.is_blank() => Some(text.with_str(|s| s.trim().to_owned())),
                    _ => None,
                })
                .collect();
            Some(texts.join("\n\n"))
        }
        _ => None,
    })
}

/// An undelivered steer's words.
fn pending_body(host: &dyn RewindHost, session: &str, mid: &str) -> Option<String> {
    host.inbox(session)?.items.iter().find(|i| i.id == mid).map(|i| i.text.clone())
}

fn message_body(host: &dyn RewindHost, session: &str, mid: &str) -> Option<String> {
    let revert = host.session(session).and_then(SessionInfo::revert);
    let t = host.transcript(session)?;
    let shown = t.visible_len(revert);
    t.messages[..shown].iter().find_map(|m| match m {
        Message::User { id, text } if id == mid => Some(text.as_cow().into_owned()),
        _ => None,
    })
}

fn restore_pills(
    id: &str,
    body: &str,
    mention_title: impl Fn(&str) -> Option<String>,
    resolve_skill_id: impl Fn(&str) -> Option<String>,
) -> (String, Vec<(Range<usize>, String)>) {
    enum SpanKind<'b> {
        Recorded(MentionKind),
        Session(&'b str),
    }
    let mentions = mention::user_mentions(id);
    let attachments = model::user_file_mentions(id);
    let mut marks: Vec<(Range<usize>, SpanKind<'_>)> = session_view::user_parts::recorded_mentions(body, &mentions)
        .map(|m| (m.range.clone(), SpanKind::Recorded(m.kind.clone())))
        .collect();
    marks.extend(mention::session_tokens(body).into_iter().map(|(r, sid)| (r, SpanKind::Session(sid))));
    marks.sort_by_key(|(r, _)| r.start);
    let mut out = String::with_capacity(body.len());
    let mut pills = Vec::new();
    let mut at = 0;
    for (r, kind) in marks {
        if r.start < at {
            continue;
        }
        out.push_str(&body[at..r.start]);
        let start = out.len();
        let raw = &body[r.clone()];
        let pill_id = match kind {
            SpanKind::Session(sid) => {
                match mention_title(sid) {
                    Some(title) => out.push_str(&format!("@{title}")),
                    None => out.push_str(raw),
                }
                format!("session:{sid}")
            }
            SpanKind::Recorded(mk) => {
                match &mk {
                    MentionKind::Catalog(target) => out.push_str(&format!("@{}", target.name())),
                    _ => out.push_str(raw),
                }
                let val = raw.strip_prefix('@').unwrap_or(raw);
                match mk {
                    MentionKind::Agent => format!("agent:{val}"),
                    MentionKind::Skill => {
                        format!("skill:{}", resolve_skill_id(val).as_deref().unwrap_or(val))
                    }
                    MentionKind::File | MentionKind::Image | MentionKind::Directory => attachments
                        .get(&body[..r.start].encode_utf16().count())
                        .map_or_else(|| format!("file:{val}"), |key| format!("attachment:{key}")),
                    MentionKind::Session => format!("session:{val}"),
                    MentionKind::Catalog(target) => target.key(),
                }
            }
        };
        pills.push((start..out.len(), pill_id));
        at = r.end;
    }
    out.push_str(&body[at..]);
    (out, pills)
}

/// When a user message was sent, as its menu names it (`session_view::timeline::sent_label`).
pub fn sent_label(id: &str, now: i64) -> Option<String> { session_view::timeline::sent_label(id, now) }
