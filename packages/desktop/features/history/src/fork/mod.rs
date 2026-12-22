//! Forking a session from a user message, and the `"Fork from message"` picker dialog, matching
//! OpenCode Desktop (`packages/app/src/session/fork.ts`,
//! `packages/app/src/session/commands/fork-dialog.tsx`).
//!
//! `POST /api/session/:id/fork` with `{"before": messageID}` creates a new root session holding
//! the settled history strictly before `messageID`. Once created, it opens as a tab with that
//! prompt back in its composer ready to edit and send. One fork runs at a time (`machine.rs`).

pub mod machine;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::client::{Ticket, TicketKind, Write};
use opencode_kit::mention;

use opencode_kit::model::{
    CompactionStatus, Message, OptParentId, OptTimestamp, SessionCold, SessionInfo, SessionOutcome,
    SharedStr, Transcript, intern_parent,
};
use opencode_kit::wire_error::WireError;
use opencode_runtime::machines::fork::TargetRef;
use opencode_search::query::cycle;
use opencode_ui::dialog as dlg;
use opencode_ui::widgets::{DialogSize, dialog_window};
use rune::machine::Attempt;
use rune::{Cx, El, Key, KeyEvent, LocalTime, TextEdit, Tx, WakeKey, row, text};
use rune_theme_opencode::icons as ic;
use session_view::palette::Pal;
use session_view::style::UI;

use crate::message_nav::jump::{
    COMPACT_STRIDE, TranscriptStamp, compact_listbox_scroll, compact_window, flush_compact_gap, transcript_stamp,
};
use crate::rewind::{SavedDraft, draft_from_message_with};
use machine::{Boundary, Effect, Event, Surface, Target};

/// Overlay stack identifier for the `"Fork from message"` dialog (`opencode_kernel::OverlayStack`).
pub const FORK_OVERLAY_ID: &str = "dialog.fork";

/// Row key for the `"Full session"` option above the prompts (`FULL_SESSION_KEY`,
/// `packages/app/src/session/commands/fork-dialog.tsx:32`, `opencode#67731`): message IDs start
/// with `msg_`, so this key never collides with one.
pub const FULL_SESSION_KEY: &str = "full";

fn target_from_key(key: &str) -> Target {
    if key == FULL_SESSION_KEY {
        Target::Full
    } else {
        Target::Before(key.to_owned())
    }
}

#[derive(Clone, Debug)]
pub struct ForkableMessage {
    pub id: String,
    pub text: String,
    pub time: String,
}

/// `"Fork from message"` dialog lifecycle, replacing the parallel `open`, `active`,
/// `restore_composer`, and `slow` fields so stale modal state can never survive across close/reopen.
#[derive(Clone, Debug, Default)]
pub enum ForkModal {
    #[default]
    Closed,
    Open {
        active: Option<String>,
        restore_composer: bool,
        /// The fork on its way has taken longer than [`SLOW`]: its row says so.
        slow: bool,
    },
}

#[derive(Default)]
pub struct ForkState {
    pub modal: ForkModal,
    pub search: TextEdit,
    /// The fork on its way (`machine.rs`, `session/fork-machine.ts`).
    pub(crate) machine: machine::Fork,
    /// Fixture forks made so far, for their ids.
    made: u32,
    /// Exact inherited message count per fixture-created fork (simulated mode only).
    fixture_cut: HashMap<String, usize>,
    /// Memoized options and filtered rows (interior-mutable so `&self` reads never bump the tracked slot).
    cache: RefCell<Option<ForkCache>>,
    wake_due: Cell<Option<u64>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ForkCacheKey { transcript: TranscriptStamp, shown: usize, older: bool, locale_tag: &'static str, full_label: &'static str, sys_locale: usize }

struct ForkCache {
    key: ForkCacheKey, session: Box<str>, revert: Option<Box<str>>,
    options: Rc<[ForkableMessage]>, query: Box<str>, filtered: Rc<[ForkableMessage]>,
}

/// How long a fork runs before its row says the server is still working on it.
const SLOW: f64 = 5.0;
/// Unique even ASCII `WakeKey` (`b"frk_wat0"`, LSB `0`) for fork slow/timeout waits.
const FORK_WAIT_WAKE_KEY: WakeKey = WakeKey::new(0x6672_6b5f_7761_7430);
fn cancel_wake(host: &dyn ForkHost, tx: &mut Tx) { if host.fork().wake_due.take().is_some() { tx.cancel_wake(FORK_WAIT_WAKE_KEY); } }
fn close_tx(host: &mut dyn ForkHost, restore: bool, tx: &mut Tx) { close(host, restore); if !host.fork().is_pending() { cancel_wake(host, tx); } }
/// Clock time at which a fork timing out at `due` crosses the [`SLOW`] wait threshold.
fn slow_at(due: f64) -> f64 { due - machine::TIMEOUT_SECS + SLOW }

impl ForkState {
    /// The target a fork is on its way from: the picker holds still and shows it pending.
    pub fn pending(&self) -> Option<Target> {
        self.machine.pending()
    }

    /// Whether a fork is currently in flight, without cloning its target.
    pub fn is_pending(&self) -> bool {
        self.machine.is_pending()
    }

    /// Borrowed row key (`FULL_SESSION_KEY` or message ID) for the in-flight fork, without cloning.
    pub fn pending_key(&self) -> Option<&str> {
        let target = self.machine.pending_ref()?;
        Some(match target {
            TargetRef::Full => FULL_SESSION_KEY,
            TargetRef::Before(id) => id,
        })
    }

    /// Exact inherited message count for a fixture-created fork, if any.
    pub fn fixture_cut(&self, session: &str) -> Option<usize> {
        self.fixture_cut.get(session).copied()
    }

    /// Clamps a fixture fork's stored cut after a committed revert truncates its transcript.
    pub fn clamp_fixture_cut(&mut self, session: &str, retained: usize) {
        if let Some(cut) = self.fixture_cut.get_mut(session) {
            *cut = (*cut).min(retained);
        }
    }

    /// Session currently running an in-flight fork request, if any.
    pub fn forking_session(&self) -> Option<&str> {
        match &self.machine.state {
            machine::State::Forking { session, .. } => Some(session.as_str()),
            machine::State::Idle => None,
        }
    }

    pub fn is_open(&self) -> bool {
        matches!(self.modal, ForkModal::Open { .. })
    }

    pub fn is_focused(&self) -> bool {
        self.is_open() && self.search.focused
    }

    pub fn restore_composer(&self) -> bool {
        match self.modal {
            ForkModal::Open { restore_composer, .. } => restore_composer,
            ForkModal::Closed => false,
        }
    }

    pub fn active(&self) -> Option<&str> {
        match &self.modal {
            ForkModal::Open { active, .. } => active.as_deref(),
            ForkModal::Closed => None,
        }
    }

    fn clear_cache(&mut self) { *self.cache.get_mut() = None; }
}

/// Object-safe host boundary for forking a session from a user message and the `"Fork from message"` dialog.
pub trait ForkHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback + opencode_kernel::AppOverlays {
    fn fork(&self) -> &ForkState;
    fn fork_mut(&mut self) -> &mut ForkState;

    /// Whether `session` is currently the active route (`Route::Session { id }` == `session`).
    fn is_session_open(&self, session: &str) -> bool {
        self.active_session_id() == Some(session)
    }

    /// Metadata for `session`, if known.
    fn session(&self, session: &str) -> Option<&SessionInfo>;
    /// Updates an existing session entry by ID or inserts `session` at the front of the list.
    fn upsert_session_front(&mut self, session: SessionInfo);
    /// Loaded transcript for `session`, if any.
    fn transcript(&self, session: &str) -> Option<&Transcript>;
    /// Whether `session` still has older history pages above its loaded transcript.
    fn more_above(&self, _session: &str) -> bool {
        false
    }
    /// Monotonic summary version of `session`'s transcript (invariant across pure assistant
    /// text/reasoning streaming deltas, advancing on every message/user/tool/step/cold/unaccounted
    /// write). `None` skips transcript-backed option caching on standalone hosts.
    fn transcript_summary_version(&self, _session: &str) -> Option<u64> {
        None
    }
    /// Inserts a newly synthesized local transcript (used for fixture/storybook forks).
    fn insert_transcript(&mut self, session: String, transcript: Transcript);

    /// Opens session `session` in the active view.
    fn open_session(&mut self, session: &str, tx: &mut Tx);
    /// Applies `draft` to `session`'s composer (live if active, or parked for when it opens).
    fn apply_draft(&mut self, session: &str, draft: SavedDraft);
    /// Display title for a `@session:<id>` mention pill when restoring a prompt draft.
    fn mention_title(&self, _session_id: &str) -> Option<String> {
        None
    }
    /// Resolves a skill name or id to its canonical skill id when restoring `@skill` pills.
    fn resolve_skill_id(&self, _name_or_id: &str) -> Option<&str> {
        None
    }

    /// Whether the host runs in fixture or storybook mode (forks are synthesized locally).
    fn is_simulated(&self) -> bool {
        false
    }
    /// Dispatches a tracked server write; returns `false` when the write could not be sent.
    fn send_write(&mut self, _write: Write) -> bool {
        false
    }
    /// Current status line text used as the fallback reason when [`Self::send_write`] returns `false`.
    fn status_text(&self) -> &str {
        ""
    }
    /// Formats a server [`WireError`] into a user-facing message.
    fn format_wire_error(&self, err: &WireError) -> String {
        err.to_string()
    }

    /// Prepares the shell before opening the Fork dialog (closes conflicting dialogs/pickers/menus,
    /// blurs the composer) and returns whether composer focus should be restored on dismiss.
    fn before_fork_open(&mut self) -> bool {
        false
    }
    /// Restores composer focus to `focused` when the Fork dialog closes with `restore_focus == true`.
    fn restore_composer_focus(&mut self, _focused: bool) {}
    /// Fallback handler for unhandled keys inside the Fork dialog search field.
    fn handle_shortcut(&mut self, _ev: &KeyEvent, _tx: &mut Tx) -> bool {
        false
    }
}

/// Server-style fork title (`projector.ts` `forkTitle`): `"Title (fork #1)"` → `"Title (fork #2)"`.
pub fn fork_title(title: &str) -> String {
    let base = if title.trim().is_empty() { "Untitled session" } else { title.trim() };
    if let Some((stem, rest)) = base.rsplit_once(" (fork #")
        && let Some(num) = rest.strip_suffix(')').and_then(|n| n.parse::<u32>().ok())
    {
        return format!("{stem} (fork #{})", num + 1);
    }
    format!("{base} (fork #1)")
}

fn is_root_session(host: &dyn ForkHost, session: &str) -> bool {
    host.session(session).is_none_or(|i| i.parent.is_none())
}

fn has_visible_user_message(host: &dyn ForkHost, session: &str) -> bool {
    let revert = host.session(session).and_then(SessionInfo::revert);
    let Some(t) = host.transcript(session) else { return false };
    if older_prompts(host, session, t, revert) {
        return true;
    }
    match revert {
        None => t.has_user_message(),
        Some(b) => !t.visible_user_message_ids(Some(b)).is_empty(),
    }
}

/// Whether `session` has prompts in older pages not read yet that a staged `revert` keeps.
/// Those pages sit before every loaded message, and a session opens with its first prompt, so a
/// loaded window holding no user message (a long assistant-only tail) still has history to fork
/// (`opencode#75047`). Under a revert, only when its boundary is loaded (so they sit before it).
fn older_prompts(host: &dyn ForkHost, session: &str, t: &Transcript, revert: Option<&str>) -> bool {
    host.more_above(session) && revert.is_none_or(|b| t.contains_id(b))
}

/// Whether `/fork` and `⌘K → Fork from message` are enabled on the open session.
pub fn can_fork_session(host: &dyn ForkHost) -> bool {
    let Some(id) = host.active_session_id() else { return false };
    is_root_session(host, id) && has_visible_user_message(host, id)
}

/// Forks `session` before user message `message_id`, opens the new session, and puts the
/// message's prompt back into its composer (`useSessionFork`). One fork at a time: another
/// press waits for it. False when none started.
pub fn fork_from(host: &mut dyn ForkHost, session: &str, message_id: &str, tx: &mut Tx) -> bool {
    fork_target(host, session, Target::Before(message_id.to_owned()), tx)
}

/// Forks `session` whole (`Target::Full`) or before one of its prompts (`Target::Before`),
/// matching `createSessionForkController` (`packages/app/src/session/fork.ts`, `opencode#67731`).
pub fn fork_target(host: &mut dyn ForkHost, session: &str, target: Target, tx: &mut Tx) -> bool {
    if !is_root_session(host, session) {
        return false;
    }
    let boundary = match target {
        Target::Full => Boundary::Full,
        Target::Before(message_id) => {
            let Some(body) = host.transcript(session).and_then(|t| {
                t.messages.iter().find_map(|m| match m {
                    Message::User { id, text } if *id == message_id => Some(text.as_cow().into_owned()),
                    _ => None,
                })
            }) else {
                return false;
            };
            let draft = {
                let h: &dyn ForkHost = host;
                draft_from_message_with(&message_id, &body, |sid| h.mention_title(sid), |val| h.resolve_skill_id(val).map(str::to_owned))
            };
            Boundary::Before { message: message_id, draft }
        }
    };
    let surface = match host.fork().modal {
        ForkModal::Open { .. } => Surface::Dialog,
        ForkModal::Closed => Surface::Inline,
    };
    let now = host.clock();
    let event = Event::Requested { surface, session: session.to_owned(), boundary, now };
    step_fork(host, event, tx)
}

/// Steps the fork machine and carries out what it says. True when it changed anything.
fn step_fork(host: &mut dyn ForkHost, event: Event, tx: &mut Tx) -> bool {
    let effects = host.fork_mut().machine.step(event);
    let changed = !effects.is_empty();
    for effect in effects {
        match effect {
            Effect::Start { attempt, session, before } => {
                if let ForkModal::Open { slow, .. } = &mut host.fork_mut().modal {
                    *slow = false;
                }
                // The fixture and the storybook fork at once, as a server would.
                if host.is_simulated() {
                    let forked = create_fixture_fork(host, &session, before.as_deref());
                    step_fork(host, Event::Succeeded { attempt, forked }, tx);
                    continue;
                }
                let ticket = Ticket { kind: TicketKind::Fork, session: session.clone(), attempt: attempt.0 };
                let write = Write::Fork { session, before };
                if !host.send_write(Write::Tracked { ticket, write: Box::new(write) }) {
                    let why = host.status_text().to_owned();
                    step_fork(host, Event::Failed { attempt, why }, tx);
                }
            }
            Effect::Open { forked, draft } => {
                host.open_session(&forked, tx);
                if let Some(draft) = draft {
                    host.apply_draft(&forked, draft);
                }
            }
            Effect::CloseDialog => close(host, false),
            Effect::Fail { why } => {
                let why = why.split_once(": ").map_or(why.as_str(), |(_, why)| why).to_owned();
                host.toast_fail(opencode_i18n::t!("common.requestFailed").to_owned(), why);
            }
        }
    }
    if !host.fork().is_pending() { cancel_wake(host, tx); }
    changed
}

fn create_fixture_fork(host: &mut dyn ForkHost, session: &str, before_message: Option<&str>) -> String {
    let made = {
        let f = host.fork_mut();
        f.made += 1;
        f.made
    };
    let forked_id = format!("ses_fx_fork_{made:04}");
    let now = host.now_ms();
    let revert = host.session(session).and_then(SessionInfo::revert);
    let copied: Vec<Message> = host
        .transcript(session)
        .map(|t| {
            let end = t.visible_len(before_message.or(revert));
            t.messages[..end]
                .iter()
                .filter(|m| {
                    !matches!(m, Message::Assistant(a) if a.completed.is_none())
                        && !matches!(m, Message::Note { step, .. } if step.completed.is_none())
                        && !matches!(m, Message::Compaction(c) if c.status == CompactionStatus::Running)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    host.fork_mut().fixture_cut.insert(forked_id.clone(), copied.len());
    let cold = SessionCold::pack(None, None, OptTimestamp::NONE, intern_parent(session));
    let info = match host.session(session).cloned() {
        Some(parent) => SessionInfo {
            id: SharedStr::from(forked_id.as_str()),
            parent: OptParentId::NONE,
            project: parent.project,
            title: fork_title(&parent.title).into_boxed_str(),
            directory: parent.directory,
            updated: now,
            model: parent.model,
            cost: 0.0,
            idle: OptTimestamp::some(now),
            viewed: OptTimestamp::some(now),
            agent: parent.agent,
            created: now,
            outcome: SessionOutcome::None,
            cold,
            ..Default::default()
        },
        None => SessionInfo {
            id: SharedStr::from(forked_id.as_str()),
            title: fork_title("").into_boxed_str(),
            updated: now,
            created: now,
            cold,
            ..Default::default()
        },
    };
    host.upsert_session_front(info);
    host.insert_transcript(forked_id.clone(), Transcript::new(forked_id.clone(), copied));
    forked_id
}

/// Opens Desktop's `"Fork from message"` dialog for the open session.
pub fn open(host: &mut dyn ForkHost, tx: &mut Tx) -> bool {
    if !can_fork_session(host) {
        return false;
    }
    tx.instant();
    let (was_open, prev_restore) = match host.fork().modal {
        ForkModal::Open { restore_composer, .. } => (true, restore_composer),
        ForkModal::Closed => (false, false),
    };
    let shell_restore = host.before_fork_open();
    let restore_composer = if was_open { prev_restore } else { shell_restore };
    let return_focus = tx.focused().map(str::to_owned);
    {
        let f = host.fork_mut();
        f.clear_cache();
        f.search = TextEdit::new("");
        f.search.focused = true;
    }
    let first = cached_filtered(host).1.first().map(|m| m.id.clone());
    let now = host.clock();
    let slow = match &host.fork().machine.state {
        machine::State::Forking { session, due, .. } if host.is_session_open(session) => now + 1e-9 >= slow_at(*due),
        machine::State::Forking { .. } | machine::State::Idle => false,
    };
    host.fork_mut().modal = ForkModal::Open { active: first, restore_composer, slow };
    if !was_open {
        host.on_overlay_opened(FORK_OVERLAY_ID, return_focus);
    }
    if !host.fork().is_pending() { cancel_wake(host, tx); }
    true
}

/// Closes the `"Fork from message"` dialog, notifying `OverlayStack` and restoring composer focus when asked.
pub fn close(host: &mut dyn ForkHost, restore_focus: bool) {
    let restore = match host.fork().modal {
        ForkModal::Open { restore_composer, .. } => restore_composer,
        ForkModal::Closed => return,
    };
    {
        let f = host.fork_mut();
        // The picker's fork goes with it (`fork-machine.ts` `disposed`).
        if matches!(f.machine.state, machine::State::Forking { surface: Surface::Dialog, .. }) {
            drop(f.machine.step(Event::Left));
        }
        f.modal = ForkModal::Closed;
        f.clear_cache();
        f.search.focused = false;
        f.search.cancel_composition();
    }
    host.on_overlay_closed(FORK_OVERLAY_ID);
    if restore_focus {
        host.restore_composer_focus(restore);
    }
}

fn messages_from(t: &Transcript, shown: usize, sys_locale: usize) -> Vec<ForkableMessage> {
    let mut out: Vec<ForkableMessage> = t.messages[..shown]
        .iter()
        .filter_map(|m| match m {
            Message::User { id, text } if !text.is_blank() => {
                let preview: String = text.prefix(800).replace('\n', " ").chars().take(200).collect();
                Some(ForkableMessage { id: id.clone(), text: preview, time: short_time(id, sys_locale) })
            }
            _ => None,
        })
        .collect();
    out.reverse();
    out
}

/// All non-empty user messages of the open session, newest first (`fork-dialog.tsx`).
pub fn messages(host: &dyn ForkHost) -> Vec<ForkableMessage> {
    let Some(session) = host.active_session_id() else { return Vec::new() };
    let revert = host.session(session).and_then(SessionInfo::revert);
    let Some(t) = host.transcript(session) else { return Vec::new() };
    messages_from(t, t.visible_len(revert), opencode_i18n::system_locale())
}

/// `older`: prompts sit in pages not read yet (`older_prompts`), so `"Full session"` shows even
/// when none of the loaded prompts can be listed.
fn prepend_full(msgs: Vec<ForkableMessage>, full_label: &str, older: bool) -> Vec<ForkableMessage> {
    if msgs.is_empty() && !older { return msgs; }
    let mut out = Vec::with_capacity(msgs.len() + 1);
    out.push(ForkableMessage { id: FULL_SESSION_KEY.to_owned(), text: full_label.to_owned(), time: String::new() });
    out.extend(msgs);
    out
}

/// `"Full session"` above the prompts, newest first, so a bare Enter forks the whole session
/// (`packages/app/src/session/commands/fork-dialog.tsx:99-110`, `opencode#67731`).
pub fn options(host: &dyn ForkHost) -> Vec<ForkableMessage> {
    let older = host.active_session_id().is_some_and(|session| {
        let revert = host.session(session).and_then(SessionInfo::revert);
        host.transcript(session).is_some_and(|t| older_prompts(host, session, t, revert))
    });
    prepend_full(messages(host), opencode_i18n::t!("dialog.fork.full"), older)
}

fn cached_filtered(host: &dyn ForkHost) -> (bool, Rc<[ForkableMessage]>) {
    let fork = host.fork();
    let query = fork.search.text.trim();
    let Some(session) = host.active_session_id() else { return (false, Rc::from([])) };
    let revert = host.session(session).and_then(SessionInfo::revert);
    let Some(t) = host.transcript(session) else { return (false, Rc::from([])) };
    let (shown, locale_tag, full_label, sys_locale) =
        (t.visible_len(revert), opencode_i18n::locale().tag(), opencode_i18n::t!("dialog.fork.full"), opencode_i18n::system_locale());
    let older = older_prompts(host, session, t, revert);
    let key = host.transcript_summary_version(session).map(|sv| ForkCacheKey {
        transcript: transcript_stamp(t, sv), shown, older, locale_tag, full_label, sys_locale,
    });
    let mut reuse_options: Option<Rc<[ForkableMessage]>> = None;
    if let Some(key) = key
        && let Ok(guard) = fork.cache.try_borrow()
        && let Some(c) = guard.as_ref()
        && c.key == key && c.session.as_ref() == session && c.revert.as_deref() == revert
    {
        if c.query.as_ref() == query {
            return (!c.options.is_empty(), Rc::clone(&c.filtered));
        }
        reuse_options = Some(Rc::clone(&c.options));
    }
    let options = reuse_options.unwrap_or_else(|| Rc::from(prepend_full(messages_from(t, shown, sys_locale), full_label, older)));
    let filtered = if query.is_empty() || options.is_empty() {
        Rc::clone(&options)
    } else {
        let fold = rune_kit::search::Fold::for_language(locale_tag);
        Rc::from(options.iter().filter(|m| fold.contains(&m.text, query)).cloned().collect::<Vec<_>>())
    };
    let any = !options.is_empty();
    if let Some(key) = key
        && let Ok(mut guard) = fork.cache.try_borrow_mut()
    {
        *guard = Some(ForkCache {
            key, session: session.into(), revert: revert.map(Into::into),
            options, query: query.into(), filtered: Rc::clone(&filtered),
        });
    }
    (any, filtered)
}

/// Filtered fork options matching `fork.search`.
pub fn filtered(host: &dyn ForkHost) -> Vec<ForkableMessage> { cached_filtered(host).1.to_vec() }

/// Key handler while the Fork dialog is open: Escape closes, arrows cycle rows, Enter forks.
pub fn key(host: &mut dyn ForkHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !host.fork().is_open() || host.fork().search.is_composing() {
        return false;
    }
    if ev.key == Key::Escape {
        tx.instant();
        close_tx(host, true, tx);
        return true;
    }
    if let Some(step) = opencode_ui::popover::nav_step_tx(ev, false, tx) {
        if host.fork().is_pending() {
            return true;
        }
        tx.instant();
        let list = cached_filtered(host).1;
        if !list.is_empty() {
            let cur = host.fork().active().and_then(|id| list.iter().position(|m| m.id == id));
            let next = cycle(list.len(), cur, step);
            let id = list[next].id.clone();
            if next == 0 {
                tx.scroll_to_y("fork-scroll", 0.0);
            } else {
                tx.scroll_into_view_in("fork-scroll", format!("fork-row-{id}"));
            }
            set_modal_active(host, Some(id));
        }
        return true;
    }
    match ev.key {
        // While a fork runs the list holds still (`fork-dialog.tsx:97-103`).
        Key::Down | Key::Up | Key::Enter if host.fork().is_pending() => true,
        Key::Enter if !ev.mods.shift => {
            tx.instant();
            let Some(session) = host.active_session_id().map(str::to_owned) else { return true };
            let list = cached_filtered(host).1;
            let chosen = host
                .fork()
                .active()
                .and_then(|id| list.iter().find(|m| m.id == id))
                .or_else(|| list.first())
                .map(|m| m.id.clone());
            if let Some(chosen_key) = chosen {
                fork_target(host, &session, target_from_key(&chosen_key), tx);
            }
            true
        }
        _ => false,
    }
}

/// A fork's `Incoming::Settled`: the session it made is remembered, and opens with the forked
/// prompt in its composer when this fork is still the one on its way.
pub fn settled(host: &mut dyn ForkHost, attempt: u32, result: Result<Option<SessionInfo>, WireError>, tx: &mut Tx) {
    let attempt = Attempt(attempt);
    let event = match result {
        Ok(Some(forked)) => {
            let id = forked.id.to_string();
            host.upsert_session_front(forked);
            Event::Succeeded { attempt, forked: id }
        }
        Ok(None) => Event::Failed { attempt, why: String::new() },
        Err(e) => Event::Failed { attempt, why: host.format_wire_error(&e) },
    };
    step_fork(host, event, tx);
}

/// Each frame: a fork past its 30 s bound fails, and one whose session isn't open any more is
/// dropped. True when either happened.
pub fn poll(host: &mut dyn ForkHost, tx: &mut Tx) -> bool {
    let (session, due) = match &host.fork().machine.state {
        machine::State::Forking { session, due, .. } => (session.clone(), *due),
        machine::State::Idle => {
            cancel_wake(host, tx);
            return match host.fork().modal {
                ForkModal::Open { slow: true, .. } => {
                    match &mut host.fork_mut().modal {
                        ForkModal::Open { slow, .. } => *slow = false,
                        ForkModal::Closed => {}
                    }
                    true
                }
                ForkModal::Open { slow: false, .. } | ForkModal::Closed => false,
            };
        }
    };
    if !host.is_session_open(&session) {
        return step_fork(host, Event::Left, tx);
    }
    let now = host.clock();
    if now + 1e-9 >= due {
        return step_fork(host, Event::Due { now }, tx);
    }
    let at = slow_at(due);
    let next_slow = now + 1e-9 >= at;
    let changed = match host.fork().modal {
        ForkModal::Open { slow, .. } if slow != next_slow => {
            match &mut host.fork_mut().modal {
                ForkModal::Open { slow, .. } => *slow = next_slow,
                ForkModal::Closed => {}
            }
            true
        }
        ForkModal::Open { .. } | ForkModal::Closed => false,
    };
    let target = if next_slow { due } else { at };
    if !target.is_finite() { cancel_wake(host, tx); return changed; }
    let (bits, clock, f) = (target.to_bits(), tx.clock(), host.fork());
    if f.wake_due.get() != Some(bits) || !clock.is_finite() || clock >= target {
        f.wake_due.set(Some(bits));
        tx.wake_at_key(FORK_WAIT_WAKE_KEY, target);
    }
    changed
}

/// When a prompt was sent, as `toLocaleTimeString(undefined, { timeStyle: "short" })` reads it:
/// "6:03 AM" in the system's locale rather than the chosen language (`fork-dialog.tsx`).
fn short_time(id: &str, sys_locale: usize) -> String {
    let ms = mention::user_created(id).or_else(|| {
        let hex = id.strip_prefix("msg_")?.get(..12)?;
        u64::from_str_radix(hex, 16).ok().map(|v| (v >> 12) as i64).filter(|&v| v > 1_500_000_000_000)
    });
    let moment = |ms| session_view::turn_errors::moment(LocalTime::at(ms));
    ms.map(|ms| opencode_i18n::date::format_in(sys_locale, opencode_i18n::date::Style::Time, moment(ms)))
        .unwrap_or_default()
}

// --- Thin non-generic callback helpers invoked by `view` ---

fn set_modal_active(host: &mut dyn ForkHost, next: Option<String>) {
    match &mut host.fork_mut().modal {
        ForkModal::Open { active, .. } => *active = next,
        ForkModal::Closed => {}
    }
}

fn on_query_change(host: &mut dyn ForkHost, tx: &mut Tx) {
    tx.instant();
    let first = cached_filtered(host).1.first().map(|m| m.id.clone());
    set_modal_active(host, first);
}

fn key_or_shortcut(host: &mut dyn ForkHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    key(host, ev, tx) || host.handle_shortcut(ev, tx)
}

fn clear_search(host: &mut dyn ForkHost, tx: &mut Tx) {
    tx.instant();
    {
        let f = host.fork_mut();
        f.search = TextEdit::new("");
        f.search.focused = true;
    }
    let first = cached_filtered(host).1.first().map(|m| m.id.clone());
    set_modal_active(host, first);
}

fn on_row_hover(host: &mut dyn ForkHost, id: &str, inside: bool, tx: &mut Tx) {
    let next = inside.then_some(id);
    let fork = host.fork();
    if fork.is_pending() || !fork.is_open() || fork.active() == next {
        tx.live_only();
        return;
    }
    tx.instant();
    set_modal_active(host, next.map(str::to_owned));
}

fn on_row_press(host: &mut dyn ForkHost, sid: &str, key: &str, tx: &mut Tx) {
    tx.instant();
    fork_target(host, sid, target_from_key(key), tx);
}

fn row_shell(p: &Pal, item: &ForkableMessage, is_active: bool, is_pending: bool, slow: bool) -> El {
    let trailing = if is_pending {
        // Past `SLOW` the wait says what it waits for (Desktop's loader says nothing).
        let words = slow.then(|| text(opencode_i18n::t!("rune.fork.slow")).key("slow").font(UI).color(p.muted));
        Some(row().key("pending").gap(6.0).center_y().children(words).child(rune_kit::Loader::new().size(12.0).build(&opencode_ui::palette::kit(p))))
    } else {
        (!item.time.is_empty()).then(|| text(item.time.clone()).key("time").font(dlg::COMPACT_TIME_STYLE).color(p.muted))
    };
    dlg::compact_option_row(p, format!("fork-row-{}", item.id), item.text.clone(), is_active, 12.0)
        .child(text(item.text.clone()).key("text").font(UI).color(p.text).truncate().grow(1.0).shrink().min_w(0.0))
        .children(trailing)
}

/// Desktop's `DialogFork` (`fork-dialog.tsx`, `search-list.css:243-289`) in
/// `<Dialog size="large" fit>`: large on bg-base with `--v2-elevation-overlay` and 12 pt corners,
/// as tall as its rows up to the size's height, growing down from its top edge.
pub fn view<H: ForkHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> [El; 2] {
    let host: &dyn ForkHost = s;
    let win = dialog_window(cx, host.zoom());
    let size = DialogSize::Large;
    let (w, max_h) = (size.width(win[0]), size.height(win[1]));
    let (any, list_items) = cached_filtered(host);
    let (active, slow) = match &host.fork().modal {
        ForkModal::Open { active, slow, .. } => (active.as_deref(), *slow),
        ForkModal::Closed => (None, false),
    };
    let session = host.active_session_id().unwrap_or_default().to_owned();
    let typed = !host.fork().search.text.is_empty();

    let search_input = dlg::combobox_field(dlg::compact_search_field(&host.fork().search, p, "fork-input", opencode_i18n::t!("common.search.placeholder")).label_static(opencode_i18n::t!("command.session.fork")), active.map(|id| format!("fork-row-{id}")))
        .spellcheck(host.spellcheck())
        .on_edit(|s: &mut H| &mut s.fork_mut().search)
        .on_input_change(|s: &mut H, tx: &mut Tx| on_query_change(s, tx))
        .on_input_key(|s: &mut H, ev, tx| key_or_shortcut(s, ev, tx));
    let clear = typed.then(|| dlg::compact_clear_button(p, "fork-clear", &ic::CIRCLE_XMARK).on_press(|s: &mut H, tx: &mut Tx| clear_search(s, tx)));
    let search_metrics = dlg::SearchRowMetrics { pr: if typed { 2.0 } else { 6.0 }, ..dlg::COMPACT_SEARCH_ROW_WIDE };
    let search = dlg::compact_search_row("fork-field", search_metrics, dlg::compact_search_icon(p), search_input, clear);

    let max_scroll_h = (max_h - dlg::COMPACT_HEAD_H - dlg::COMPACT_SECTION_H).max(0.0);
    let (list, scroll_h, windowed) = if list_items.is_empty() {
        let empty = if any { opencode_i18n::t!("dialog.fork.search.empty") } else { opencode_i18n::t!("dialog.fork.empty") };
        (dlg::compact_empty_results(p, "fork-results", "fork-empty", empty), dlg::COMPACT_EMPTY_H.min(max_scroll_h), false)
    } else {
        let content_h = dlg::compact_rows_height(list_items.len());
        let scroll_h = content_h.min(max_scroll_h);
        let window = compact_window("fork-scroll", "fork-results", list_items.len(), content_h, scroll_h);
        // While a fork runs the rows hold still, and its row shows a loader for its time
        // (`fork-dialog.tsx:164-189`, `Loader class="size-3"`).
        let pending_key = host.fork().pending_key();
        let mut children = Vec::with_capacity(if window.is_some() { 40 } else { list_items.len() });
        let mut skipped: Option<(usize, usize)> = None;
        for (idx, item) in list_items.iter().enumerate() {
            let is_active = active == Some(item.id.as_str());
            let is_pending = pending_key == Some(item.id.as_str());
            if !is_active && !is_pending && !window.is_none_or(|w| w.contains(idx as f32 * COMPACT_STRIDE, dlg::COMPACT_ROW_H)) {
                match &mut skipped { Some((_, n)) => *n += 1, None => skipped = Some((idx, 1)) }
                continue;
            }
            flush_compact_gap(&mut children, &mut skipped, "fork-gap");
            let (sid, mid, hover_id) = (session.clone(), item.id.clone(), item.id.clone());
            let r = row_shell(p, item, is_active, is_pending, slow).position_in_set(idx + 1, list_items.len())
                .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| on_row_hover(s, &hover_id, inside, tx))
                .on_press(move |s: &mut H, tx: &mut Tx| on_row_press(s, &sid, &mid, tx));
            children.push(r);
        }
        flush_compact_gap(&mut children, &mut skipped, "fork-gap");
        (dlg::compact_results_col("fork-results").children(children), scroll_h, window.is_some())
    };
    let scroll = compact_listbox_scroll::<H>("fork-scroll", opencode_i18n::t!("command.session.fork"), p, scroll_h, list, windowed);
    let section = dlg::compact_section_bar(p, "fork-desc", opencode_i18n::t!("dialog.fork.description"), None);
    let card = dlg::CompactCard { dialog: "fork-dialog", label: opencode_i18n::t!("command.session.fork"), search: "fork-search", divider: "fork-divider" };
    let dialog = dlg::compact_dialog_card(p, card, [w, dlg::COMPACT_HEAD_H + dlg::COMPACT_SECTION_H + scroll_h], search, Some(section), scroll)
        .modal_tx(true, |s: &mut H, tx: &mut Tx| close_tx(s, true, tx));
    let [scrim, card] = dlg::compact_modal_layer("fork-scrim", p, size, win, dialog);
    [scrim, card.raise()]
}
