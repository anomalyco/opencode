//! What a screen reader hears of the agent's work without moving focus, through `Tx::announce`.
//!
//! The rule: never a reply's tokens, never silence. NVDA and Narrator queue polite UIA
//! live-region changes and speak each one whole, so every token as it streams would bury the
//! user; nothing at all would leave them guessing whether the agent heard. For the session on
//! screen the reader hears that work started, each tool as it starts (at most one every
//! [`TOOL_GAP`] seconds, never the same twice running), and the end with the reply's summary;
//! the reply itself is read at the user's pace in the timeline. A request that waits on
//! the user (a permission, a question) interrupts and, when focus was in the prompt it replaces,
//! takes focus; a failure interrupts; another tab's session finishing or asking is said too.
//!
//! None of it runs while no assistive technology reads the window (`Tx::assistive_technology`).
//!
//! On split `wasm32` builds (`all(target_arch = "wasm32", rune_wasm_split)`), active-listening
//! event, poll, and terminal-output handling sit behind the shared
//! `#[rune::split("shell_assist")]` boundary in [`split::lazy`] alongside `shell/tabs/snooze`.

// `deny` instead of `forbid`: `split` expands `#[rune::split]` with `#[allow(unsafe_code)]` under
// `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

pub(crate) mod split;
mod wake;

use std::{cell::Cell, collections::VecDeque};

use rune::{LiveRegion, Tracked, Tx};
use serde_json::Value;

use crate::App;
use crate::settings::ScreenReaderMode;

/// The least time between two tools said for one run, in seconds.
const TOOL_GAP: f64 = 4.0;
/// Early announcements buffered while `Mode::Silent` waits for lazy assistive-tech activation.
const EARLY_CAP: usize = 4;
const EARLY_TTL: f64 = 3.0;
/// Live-region events buffered while assistive tech is already active and `shell_assist` loads.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
const LOADING_CAP: usize = 32;

/// The open session's run, as speech follows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Turn {
    #[default]
    Idle,
    /// `said`: the last tool spoken, and when (the app's clock, seconds).
    /// `tools`: the open run's tool calls by id, and their tools' names (`session.tool.called`
    /// brings a call's input and `session.tool.input.started` its name).
    Working { session: String, said: Option<(String, f64)>, tools: Vec<(String, String)> },
}

impl Turn {
    fn tool_name(&self, session: &str, id: &str) -> Option<&str> {
        match self {
            Self::Working { session: s, tools, .. } if s == session => {
                tools.iter().find(|(c, _)| c == id).map(|(_, n)| n.as_str())
            }
            _ => None,
        }
    }
}

/// What the stream said, as speech hears it.
#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
    Started { session: String },
    Thinking { session: String, now: f64 },
    ToolInputStarted { session: String, id: String, name: String },
    Tool { session: String, step: String, now: f64 },
    Succeeded { session: String, reply: Option<String> },
    Failed { session: String, error: Option<String> },
    Interrupted { session: String },
    /// Another tab's session asks for the user, in words.
    AskedElsewhere { words: String },
    /// Another tab's session's run ended: its title and how.
    Elsewhere { title: String, failed: bool },
}

/// One thing to say.
#[derive(Clone, Debug, PartialEq)]
pub struct Say {
    pub words: String,
    pub how: LiveRegion,
}

/// The speech machine and what waits to be said on the next poll.
#[derive(Debug, Default)]
pub struct Speech {
    /// A request arrived on the open page: the key that takes focus, when focus is in the prompt
    /// the dock replaces, or nowhere. A keyboard user's, with or without a screen reader.
    focus_dock: Option<String>,
    /// Whether an assistive client reads the window, and the speech state kept while it does.
    mode: Mode,
    /// Whether a screen reader (not just a transient AX/UIA probe) was active at the last poll.
    screen_reader: bool,
    /// Earliest quiet-window deadline currently armed under `SPEECH_POLL_WAKE_KEY`.
    armed_wake: Cell<Option<f64>>,
    /// Pre-activation silent-mode events (`EARLY_CAP` / `EARLY_TTL`) on split `wasm32`.
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] early_events: VecDeque<EarlyEvent>,
    /// Events captured while assistive tech is active and `shell_assist` loads (no TTL).
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] loading_events: VecDeque<EarlyEvent>,
    /// Clock instant when assistive tech first observed `shell_assist` loading.
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] assistive_since: Option<f64>,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[derive(Debug)]
struct EarlyEvent { ty: &'static str, data: Value, sid: String, at: f64, server: split::lazy::ServerStamp }

pub(crate) static SPEECH: opencode_kernel::Slot<Speech> = opencode_kernel::Slot::new();

#[derive(Debug)]
enum Mode { Silent(VecDeque<(Say, f64)>), Listening(Box<Listening>) }
impl Default for Mode { fn default() -> Self { Self::Silent(VecDeque::new()) } }
enum ModeEvent { Assistive(bool) }

impl Mode {
    fn step(&mut self, event: ModeEvent, now: f64) {
        match event {
            ModeEvent::Assistive(true) if matches!(self, Self::Silent(_)) => {
                let Self::Silent(early) = std::mem::take(self) else { return };
                let mut l = Box::<Listening>::default();
                l.queued.extend(early.into_iter().filter(|(_, at)| (0.0..=EARLY_TTL).contains(&(now - *at))).map(|(s, _)| s));
                *self = Self::Listening(l);
            }
            ModeEvent::Assistive(false) if matches!(self, Self::Listening(_)) => *self = Self::default(),
            _ => {}
        }
    }
}

#[derive(Debug, Default)]
struct Listening {
    turn: Turn,
    viewed: Option<String>,
    queued: Vec<Say>,
    /// Focus was in the prompt, or nowhere, at the last poll: a request that replaces the prompt
    /// may take it.
    in_prompt: bool,
    /// The request the open page's dock showed at the last poll.
    dock: Option<String>,
    /// Last untracked stamp for which `dock_request` was evaluated.
    dock_stamp: Cell<Option<split::DockStamp>>,
    /// The focused terminal's output, as speech follows it.
    terminal: Output,
    /// Last `TerminalSession::generation()` observed for the focused terminal.
    terminal_gen: Cell<Option<u64>>,
    /// A finished open run whose reply text had not landed yet; announces once after text settles.
    awaiting_reply: Option<wake::PendingReply>,
}

/// A focused terminal's new output: detached while unfocused; attached once focused (output before
/// the user types is read by moving through it, not said); watching after the first key (tracking
/// command rows so they are never said back); pending while new lines wait for [`OUTPUT_QUIET`]
/// seconds of silence before being spoken.
#[derive(Debug, Default)]
enum Output {
    #[default]
    Detached,
    Attached {
        terminal: (String, String),
        seen: Vec<(u128, u64)>,
    },
    Watching {
        terminal: (String, String),
        /// The rows the user typed on (their commands), which are never said back.
        input: Vec<u128>,
        seen: Vec<(u128, u64)>,
    },
    Pending {
        terminal: (String, String),
        input: Vec<u128>,
        seen: Vec<(u128, u64)>,
        lines: Vec<String>,
        at: f64,
    },
}

enum OutputEvent<'a> {
    Blurred,
    Poll {
        terminal: (String, String),
        snap: &'a crate::terminal::split::SpeechSnap,
        now: f64,
    },
    Key {
        wk: &'a str,
        id: &'a str,
        cursor_row: Option<u128>,
    },
}

enum OutputEffect {
    WakeAt(f64),
    Say(String),
}

impl Output {
    fn step(&mut self, event: OutputEvent<'_>) -> Option<OutputEffect> {
        match event {
            OutputEvent::Blurred => {
                *self = Self::Detached;
                None
            }
            OutputEvent::Key { wk, id, cursor_row } => {
                match std::mem::take(self) {
                    Self::Attached { terminal, seen } if terminal.0 == wk && terminal.1 == id => {
                        let mut input = Vec::new();
                        record_input(&mut input, cursor_row);
                        *self = Self::Watching { terminal, input, seen };
                    }
                    Self::Watching { terminal, mut input, seen } if terminal.0 == wk && terminal.1 == id => {
                        record_input(&mut input, cursor_row);
                        *self = Self::Watching { terminal, input, seen };
                    }
                    Self::Pending { terminal, mut input, seen, lines, at } if terminal.0 == wk && terminal.1 == id => {
                        record_input(&mut input, cursor_row);
                        *self = Self::Pending { terminal, input, seen, lines, at };
                    }
                    other => *self = other,
                }
                None
            }
            OutputEvent::Poll { terminal: here, snap, now } => {
                let all_seen = || snap.rows.iter().map(|r| (r.id, r.content_hash)).collect();
                let (terminal, input, seen, mut lines, prev_at) = match std::mem::take(self) {
                    Self::Attached { terminal, .. } if terminal == here => {
                        *self = Self::Attached { terminal, seen: all_seen() };
                        return None;
                    }
                    Self::Watching { terminal, input, seen } if terminal == here => (terminal, input, seen, Vec::new(), None),
                    Self::Pending { terminal, input, seen, lines, at } if terminal == here => (terminal, input, seen, lines, Some(at)),
                    _ => {
                        // A terminal newly focused: what it shows now is read by moving through it, not said.
                        *self = Self::Attached { terminal: here, seen: all_seen() };
                        return None;
                    }
                };
                if snap.alt_screen || !snap.at_bottom {
                    *self = Self::Watching { terminal, input, seen: all_seen() };
                    return None;
                }
                let cursor = snap.cursor_row;
                let mut any_new = false;
                for (k, row) in snap.rows.iter().enumerate() {
                    // A row that holds something new (a blank row filled, a new row scrolled in), once the
                    // cursor has left it (a program may still be writing it), and not a command the user typed.
                    if k == cursor || input.contains(&row.id) || seen.contains(&(row.id, row.content_hash)) {
                        continue;
                    }
                    if !row.trimmed_text.is_empty() {
                        lines.push(row.trimmed_text.clone());
                    }
                    any_new = true;
                }
                let seen = snap.rows.iter().enumerate().filter(|&(k, _)| k != cursor).map(|(_, r)| (r.id, r.content_hash)).collect();
                if lines.is_empty() {
                    *self = Self::Watching { terminal, input, seen };
                    return None;
                }
                let at = if any_new { now } else { prev_at.unwrap_or(now) };
                if now - at < OUTPUT_QUIET {
                    *self = Self::Pending { terminal, input, seen, lines, at };
                    return Some(OutputEffect::WakeAt(at + OUTPUT_QUIET));
                }
                let words = if lines.len() <= OUTPUT_LINES {
                    lines.join(". ")
                } else {
                    opencode_i18n::t!("rune.a11y.terminal.output", count = lines.len(), last = lines.last().map_or("", String::as_str))
                };
                *self = Self::Watching { terminal, input, seen };
                Some(OutputEffect::Say(words))
            }
        }
    }
}

fn record_input(input: &mut Vec<u128>, cursor_row: Option<u128>) {
    if let Some(row_id) = cursor_row
        && !input.contains(&row_id)
    {
        input.push(row_id);
        let extra = input.len().saturating_sub(16);
        input.drain(..extra);
    }
}

/// How long a terminal's output must pause before its new lines are said, in seconds.
const OUTPUT_QUIET: f64 = 0.4;
/// More new lines than this are said as how many, and the last.
const OUTPUT_LINES: usize = 5;

impl Speech {
    /// Queues `words` for the next poll (a toast's message), buffering up to `EARLY_CAP` while silent.
    pub fn say(&mut self, words: String, how: LiveRegion, now: f64) {
        if words.trim().is_empty() { return; }
        match &mut self.mode {
            Mode::Listening(l) => l.queued.push(Say { words, how }),
            Mode::Silent(early) => {
                if early.len() >= EARLY_CAP { early.pop_front(); }
                early.push_back((Say { words, how }, now));
            }
        }
    }

    /// The last thing queued interrupts rather than waits (a failure's toast).
    pub fn urgent(&mut self) {
        let last = match &mut self.mode {
            Mode::Listening(l) => l.queued.last_mut(),
            Mode::Silent(early) => early.back_mut().map(|(s, _)| s),
        };
        if let Some(say) = last { say.how = LiveRegion::Assertive; }
    }

    fn tool_name(&self, session: &str, id: &str) -> Option<&str> {
        match &self.mode { Mode::Listening(l) => l.turn.tool_name(session, id), Mode::Silent(_) => None }
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn push_deferred_event(&mut self, ev: EarlyEvent, loading: bool) {
        if !matches!(self.mode, Mode::Silent(_)) { return; }
        if loading {
            if self.loading_events.len() >= LOADING_CAP { self.loading_events.pop_front(); }
            self.loading_events.push_back(ev);
            return;
        }
        while self.early_events.front().is_some_and(|old| !(0.0..=EARLY_TTL).contains(&(ev.at - old.at))) {
            self.early_events.pop_front();
        }
        if self.early_events.len() >= EARLY_CAP { self.early_events.pop_front(); }
        self.early_events.push_back(ev);
    }
}

/// One step of the machine: the next state and what to say, if anything.
pub fn step(turn: Turn, heard: Heard) -> (Turn, Option<Say>) {
    let polite = |words: String| Some(Say { words, how: LiveRegion::Polite });
    let assertive = |words: String| Some(Say { words, how: LiveRegion::Assertive });
    match (turn, heard) {
        (_, Heard::Started { session }) => (Turn::Working { session, said: None, tools: Vec::new() }, polite(opencode_i18n::t!("rune.a11y.working").to_owned())),
        (Turn::Working { session, said, tools }, Heard::Thinking { session: s, now }) if s == session => {
            let label = opencode_i18n::t!("ui.sessionTurn.status.thinking");
            if said.as_ref().is_some_and(|(last, at)| last == label || now - at < TOOL_GAP) { return (Turn::Working { session, said, tools }, None); }
            (Turn::Working { session, said: Some((label.to_owned(), now)), tools }, polite(label.to_owned()))
        }
        (Turn::Working { session, said, mut tools }, Heard::ToolInputStarted { session: s, id, name }) if s == session => {
            tools.push((id, name));
            (Turn::Working { session, said, tools }, None)
        }
        (Turn::Working { session, said, tools }, Heard::Tool { session: s, step, now }) if s == session => {
            let quiet = said.as_ref().is_some_and(|(last, at)| *last == step || (last.as_str() != opencode_i18n::t!("ui.sessionTurn.status.thinking") && now - at < TOOL_GAP));
            if quiet {
                return (Turn::Working { session, said, tools }, None);
            }
            (Turn::Working { session, said: Some((step.clone(), now)), tools }, polite(step))
        }
        (Turn::Working { session, .. }, Heard::Succeeded { session: s, reply }) if s == session => {
            let words = match reply {
                Some(r) => opencode_i18n::t!("rune.a11y.replied", reply = r),
                None => opencode_i18n::t!("rune.a11y.done").to_owned(),
            };
            (Turn::Idle, polite(words))
        }
        (Turn::Working { session, .. }, Heard::Failed { session: s, error }) if s == session => {
            let error = error.unwrap_or_else(|| opencode_i18n::t!("notification.session.error.fallbackDescription").to_owned());
            (Turn::Idle, assertive(opencode_i18n::t!("rune.a11y.failed", error = error)))
        }
        (Turn::Working { session, .. }, Heard::Interrupted { session: s }) if s == session => {
            (Turn::Idle, polite(opencode_i18n::t!("rune.a11y.stopped").to_owned()))
        }
        (turn, Heard::AskedElsewhere { words }) => (turn, assertive(words)),
        (turn, Heard::Elsewhere { title, failed }) => {
            let words = if failed { opencode_i18n::t!("sidebar.inbox.announce.failed", title = title) } else { opencode_i18n::t!("sidebar.inbox.announce.done", title = title) };
            (turn, if failed { assertive(words) } else { polite(words) })
        }
        (turn, _) => (turn, None),
    }
}

/// Feeds one stream event to the machine (from `App::react`).
pub fn event(app: &mut App, ty: &str, data: &Value, sid: &str) {
    if matches!(ty, "permission.asked" | "form.created") && open_root(app).is_some_and(|r| r == app.root_of(sid)) {
        // Only focus the dock when the arriving request is actually the one shown — queued
        // requests arriving behind an open prompt must not steal focus or reset reading state.
        let key = if ty == "permission.asked" {
            let rid = data["id"].as_str().unwrap_or("");
            (!rid.is_empty() && session_view::dock::permission::asked(app).is_some_and(|p| p.id() == rid))
                .then(|| session_view::dock::permission::PERMISSION_FOCUS.to_owned())
        } else {
            let rid = if data["form"].is_object() { &data["form"]["id"] } else { &data["id"] };
            let rid = rid.as_str().unwrap_or("");
            (!rid.is_empty() && session_view::dock::question::id(app).as_deref() == Some(rid))
                .then(|| session_view::dock::question::initial_focus(app))
        };
        if let Some(key) = key {
            app.kernel.slots.get_mut(&SPEECH).focus_dock = Some(key);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { event_body(app, ty, data, sid); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::lazy::ready_module(app) { (m.speech_event)(app, ty, data, sid); return; }
        let loading = split::lazy::is_speech_loading(app);
        let static_ty = match ty {
            "session.execution.failed" => "session.execution.failed",
            "permission.asked" => "permission.asked",
            "form.created" => "form.created",
            "session.execution.started" if loading => "session.execution.started",
            "session.reasoning.started" if loading => "session.reasoning.started",
            "session.tool.input.started" if loading => "session.tool.input.started",
            "session.tool.called" if loading => "session.tool.called",
            "session.execution.succeeded" if loading => "session.execution.succeeded",
            "session.execution.interrupted" if loading => "session.execution.interrupted",
            "session.text.ended" if loading => "session.text.ended",
            _ => return,
        };
        if matches!(static_ty, "permission.asked" | "form.created") && open_root(app).as_deref() == Some(app.root_of(sid)) {
            return;
        }
        let ev = EarlyEvent {
            ty: static_ty, data: data.clone(), sid: sid.to_owned(), at: *app.clock,
            server: split::lazy::ServerStamp::capture_active(app),
        };
        app.kernel.slots.get_mut(&SPEECH).push_deferred_event(ev, loading);
    }
}

fn event_body(app: &mut App, ty: &str, data: &Value, sid: &str) {
    if !listening_untracked(app) {
        if matches!(ty, "session.execution.failed" | "permission.asked" | "form.created")
            && let Some(heard) = hear(app, ty, data, sid)
            && let (_, Some(s)) = step(Turn::Working { session: sid.to_owned(), said: None, tools: Vec::new() }, heard)
        { let now = *app.clock; app.kernel.slots.get_mut(&SPEECH).say(s.words, s.how, now); }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if crate::flag("--log-speech") && (ty.starts_with("session.") || ty.ends_with(".asked") || ty.starts_with("form.")) {
        eprintln!("speech: {ty} session {sid:?} open {:?}", open_session(app));
    }
    if matches!(ty, "session.text.started" | "session.text.delta" | "session.text.ended" | "session.step.streamed")
        && matches!(&app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(l) if l.awaiting_reply.as_ref().is_some_and(|p| p.session == sid))
    {
        wake::on_text_event(app, ty, sid);
        return;
    }
    let Some(heard) = hear(app, ty, data, sid) else { return };
    let clear_pending = matches!(ty, "session.execution.started" | "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted");
    let clears_stopping = matches!(heard, Heard::Started { .. } | Heard::Succeeded { .. } | Heard::Failed { .. } | Heard::Interrupted { .. });
    let awaiting = match &heard {
        Heard::Succeeded { session, reply: None } => Some(session.clone()),
        _ => None,
    };
    if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
        if clear_pending && l.awaiting_reply.as_ref().is_some_and(|p| p.session == sid) {
            l.awaiting_reply = None;
        }
        let (turn, say) = step(std::mem::take(&mut l.turn), heard);
        if say.is_some() && clears_stopping { l.queued.retain(|s| s.words != opencode_i18n::t!("session.activity.shell.stopping")); }
        if say.is_some() && let Some(session) = awaiting {
            l.awaiting_reply = Some(wake::PendingReply { session, saw_delta_at: None });
        }
        l.turn = turn;
        l.queued.extend(say);
    }
}

/// Says what waits, and announces and focuses a request the open page's dock started showing
/// (from `poll`). A poll in one frame says everything queued in it as one announcement, so a
/// reader hears it all rather than only the last.
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let (was, sr) = (listening_untracked(app), system_screen_reader_active(app, tx));
    let sr_changed = app.kernel.slots.untracked(&SPEECH).screen_reader != sr;
    if sr_changed { app.kernel.slots.get_mut(&SPEECH).screen_reader = sr; }
    poll_inner(app, tx);
    sr_changed || listening_untracked(app) != was
}

/// Whether an assistive client read the window at the last poll (tracked for UI regions).
pub fn listening(app: &App) -> bool {
    matches!(app.kernel.slots.get(&SPEECH).mode, Mode::Listening(_))
}

/// Whether a screen reader was active at the last poll (tracked for UI regions).
pub fn screen_reader(app: &App) -> bool { app.kernel.slots.get(&SPEECH).screen_reader }

/// Resolves whether assistive speech is active for `mode` and a runtime probe result.
#[inline]
pub const fn resolve_listening(mode: ScreenReaderMode, detected: bool) -> bool { mode.resolve(detected) }

/// Whether assistive speech and timelines should be active for `app`.
#[inline]
pub(crate) fn assistive_active(app: &App, tx: &Tx) -> bool {
    Tracked::untracked(&app.settings).effective_screen_reader_mode().resolve_with(|| tx.assistive_technology())
}

/// Whether screen-reader-specific behavior (reading guard, timeline handoff) is active.
/// Keeps `Tx::system_screen_reader()` on `Auto` so non-screen-reader AX tools stay unaffected.
#[inline]
pub(crate) fn system_screen_reader_active(app: &App, tx: &Tx) -> bool {
    Tracked::untracked(&app.settings).effective_screen_reader_mode().resolve_with(|| tx.system_screen_reader())
}

/// Announces once that the open session's active run is stopping while listening.
pub fn note_stopping(app: &mut App, sid: &str) {
    if !listening_untracked(app) || open_session(app) != Some(sid) { return; }
    let (now, label) = (*app.clock, opencode_i18n::t!("session.activity.shell.stopping"));
    if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode
        && let Turn::Working { session, said, .. } = &mut l.turn
        && session.as_str() == sid && said.as_ref().is_none_or(|(last, _)| last.as_str() != label)
    {
        *said = Some((label.to_owned(), now));
        l.queued.push(Say { words: label.to_owned(), how: LiveRegion::Polite });
    }
}

/// Seeds or resets `turn` silently when listening starts or the routed session changes.
fn sync_viewed(l: &mut Listening, viewed: Option<String>, busy: bool) {
    let keep = busy && matches!(&l.turn, Turn::Working { session, .. } if Some(session.as_str()) == viewed.as_deref());
    if !keep { l.turn = match (&viewed, busy) { (Some(s), true) => Turn::Working { session: s.clone(), said: None, tools: Vec::new() }, _ => Turn::Idle }; }
    if l.awaiting_reply.as_ref().is_some_and(|p| Some(p.session.as_str()) != viewed.as_deref()) { l.awaiting_reply = None; }
    l.viewed = viewed;
}

#[inline]
fn listening_untracked(app: &App) -> bool {
    matches!(app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(_))
}

fn poll_inner(app: &mut App, tx: &mut Tx) {
    // The dock is built with the next commit, or once a covered window builds again; focus
    // waits for its card however long that or its motion takes, and goes to it only from the
    // prompt it replaces or from nowhere.
    if app.kernel.slots.untracked(&SPEECH).focus_dock.is_some()
        && let Some(key) = app.kernel.slots.get_mut(&SPEECH).focus_dock.take()
        && matches!(tx.focused(), None | Some("prompt"))
    {
        tx.focus_when_shown(key, tx.focus_visible());
    }
    let (is_listening, now) = (assistive_active(app, tx), *app.clock);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        if !is_listening {
            if listening_untracked(app) { let speech = app.kernel.slots.get_mut(&SPEECH); speech.mode.step(ModeEvent::Assistive(false), now); wake::disarm(&speech.armed_wake, tx); }
            return;
        }
        poll_active(app, tx, now);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if !is_listening {
            if listening_untracked(app) {
                let speech = app.kernel.slots.get_mut(&SPEECH);
                speech.mode = Mode::default();
                speech.early_events.clear();
                wake::disarm(&speech.armed_wake, tx);
            }
            clear_loading_events(app);
            split::lazy::on_speech_inactive(app, tx);
            return;
        }
        if let Some(m) = split::lazy::ready_module(app) { (m.speech_poll_active)(app, tx, now); return; }
        split::lazy::drive_speech(app, tx);
        if split::lazy::is_speech_loading(app) && app.kernel.slots.untracked(&SPEECH).assistive_since.is_none() {
            app.kernel.slots.get_mut(&SPEECH).assistive_since = Some(now);
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn clear_loading_events(app: &mut App) {
    let dirty = app.kernel.slots.try_untracked(&SPEECH).is_some_and(|st| st.assistive_since.is_some() || !st.loading_events.is_empty());
    if !dirty { return; }
    let st = app.kernel.slots.get_mut(&SPEECH);
    st.assistive_since = None;
    st.loading_events.clear();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn prepare_early_replay(app: &mut App, now: f64) {
    let since = app.kernel.slots.untracked(&SPEECH).assistive_since.and_then(|_| app.kernel.slots.get_mut(&SPEECH).assistive_since.take());
    let cutoff = since.unwrap_or(now);
    if !app.kernel.slots.untracked(&SPEECH).early_events.is_empty() {
        for EarlyEvent { ty, data, sid, at, server } in std::mem::take(&mut app.kernel.slots.get_mut(&SPEECH).early_events) {
            if !(0.0..=EARLY_TTL).contains(&(cutoff - at)) { continue; }
            let say = server.with_live(app, |scoped| {
                step(Turn::Working { session: sid.clone(), said: None, tools: Vec::new() }, hear(scoped, ty, &data, &sid)?).1
            }).flatten();
            if let Some(say) = say { app.kernel.slots.get_mut(&SPEECH).say(say.words, say.how, at); }
        }
    }
    if let Some(t0) = since && let Mode::Silent(early) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
        for (_, at) in early.iter_mut() { if *at >= t0 - EARLY_TTL && *at <= now { *at = now; } }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn replay_loading_events(app: &mut App) {
    if app.kernel.slots.untracked(&SPEECH).loading_events.is_empty() { return; }
    let loading = std::mem::take(&mut app.kernel.slots.get_mut(&SPEECH).loading_events);
    if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode
        && matches!(l.turn, Turn::Idle)
        && let Some(viewed) = l.viewed.as_deref()
        && loading.iter().find(|e| e.sid == viewed && e.ty != "session.text.ended").is_some_and(|e| e.ty != "session.execution.started")
    {
        l.turn = Turn::Working { session: viewed.to_owned(), said: None, tools: Vec::new() };
    }
    for EarlyEvent { ty, data, sid, server, .. } in loading {
        let _done = server.with_live(app, |scoped| event_body(scoped, ty, &data, &sid));
    }
}

fn poll_active(app: &mut App, tx: &mut Tx, now: f64) {
    let was_listening = listening_untracked(app);
    let route_changed = !was_listening || matches!(&app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(l) if l.viewed.as_deref() != open_session(app));
    if route_changed {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if !was_listening { prepare_early_replay(app, now); } }
        let viewed = open_session(app).map(str::to_owned);
        let busy = viewed.as_deref().is_some_and(|s| app.busy(s) || app.stopping(s));
        let speech = app.kernel.slots.get_mut(&SPEECH);
        if !was_listening { speech.mode.step(ModeEvent::Assistive(true), now); }
        if let Mode::Listening(l) = &mut speech.mode { sync_viewed(l, viewed, busy); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if !was_listening { replay_loading_events(app); } }
    }
    let dock_stamp = split::current_dock_stamp(app);
    let check_dock = matches!(&app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(l) if l.dock_stamp.get() != Some(dock_stamp));
    if check_dock {
        let shown = split::dock_request(app);
        let dock_changed = match &app.kernel.slots.untracked(&SPEECH).mode {
            Mode::Listening(l) => { l.dock_stamp.set(Some(dock_stamp)); shown.as_ref().map(|(id, _, _)| id) != l.dock.as_ref() }
            Mode::Silent(_) => false,
        };
        if dock_changed && let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
            if let Some((id, words, focus)) = shown {
                l.queued.push(Say { words, how: LiveRegion::Assertive });
                if l.in_prompt && tx.focused().is_none_or(|k| k == "prompt") { tx.focus(focus, tx.focus_visible()); }
                l.dock = Some(id);
            } else { l.dock = None; }
        }
    }
    let term_due = terminal_output(app, tx, now);
    let reply_due = wake::pending_reply(app, now);
    wake::sync(&app.kernel.slots.untracked(&SPEECH).armed_wake, now, wake::earliest(term_due, reply_due), tx);
    let has_queued = matches!(
        &app.kernel.slots.untracked(&SPEECH).mode,
        Mode::Listening(l) if !l.queued.is_empty()
    );
    let queued = if has_queued {
        match &mut app.kernel.slots.get_mut(&SPEECH).mode {
            Mode::Listening(l) => std::mem::take(&mut l.queued),
            Mode::Silent(_) => Vec::new(),
        }
    } else {
        Vec::new()
    };
    if !queued.is_empty() {
        let how = if queued.iter().any(|s| s.how == LiveRegion::Assertive) { LiveRegion::Assertive } else { LiveRegion::Polite };
        let words = split::join_queued(queued);
        #[cfg(not(target_arch = "wasm32"))]
        if crate::flag("--log-speech") {
            eprintln!("speech: say {how:?} {words:?}");
        }
        tx.announce(words, how);
    }
    let in_prompt = tx.focused().is_none_or(|k| k == "prompt");
    if matches!(&app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(l) if l.in_prompt != in_prompt)
        && let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode
    {
        l.in_prompt = in_prompt;
    }
}

/// New output in the terminal that has focus, by the rule replies follow: not every byte, not
/// nothing. The rows a program prints (rows whose text is new, other than the cursor's, which
/// the user types on) are said once output pauses for [`OUTPUT_QUIET`]: up to
/// [`OUTPUT_LINES`] lines, else how many and the last. Nothing while a full-screen program draws
/// (the alternate screen), or while the user reads back up the scrollback.
fn terminal_output(app: &mut App, tx: &Tx, now: f64) -> Option<f64> {
    let focused = tx.focused() == Some(crate::terminal::grid::SCREEN_KEY);
    let target = if focused { app.terminal_focus() } else { None };
    let Some((wk, id)) = target else {
        if matches!(&app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(l) if !matches!(l.terminal, Output::Detached))
            && let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode
        {
            l.terminal.step(OutputEvent::Blurred);
            l.terminal_gen.set(None);
        }
        return None;
    };
    let (term_gen, snap) = {
        let term_gen = crate::terminal::split::speech_generation(app, &wk, &id)?;
        if let Mode::Listening(l) = &app.kernel.slots.untracked(&SPEECH).mode {
            let same_term = match &l.terminal {
                Output::Attached { terminal, .. } | Output::Watching { terminal, .. } | Output::Pending { terminal, .. } => terminal.0 == wk && terminal.1 == id,
                Output::Detached => false,
            };
            let (quiet_pending, pending_due) = match &l.terminal {
                Output::Pending { at, .. } => (now - *at < OUTPUT_QUIET, Some(*at + OUTPUT_QUIET)),
                _ => (true, None),
            };
            if same_term && quiet_pending && l.terminal_gen.get() == Some(term_gen) {
                return pending_due;
            }
        }
        (term_gen, crate::terminal::split::speech_snapshot(app, &wk, &id)?)
    };
    if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
        l.terminal_gen.set(Some(term_gen));
        match l.terminal.step(OutputEvent::Poll { terminal: (wk, id), snap: &snap, now }) {
            Some(OutputEffect::WakeAt(at)) => return Some(at),
            Some(OutputEffect::Say(words)) => l.queued.push(Say { words, how: LiveRegion::Polite }),
            None => {}
        }
    }
    None
}

/// A key went to the focused terminal (from `terminal::key_terminal`): the row the cursor is on
/// is the user's command, and output from here on is said.
pub fn terminal_key(app: &mut App, wk: &str, id: &str) {
    if !listening_untracked(app) { return; }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { terminal_key_impl(app, wk, id); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if let Some(m) = split::lazy::ready_module(app) { (m.speech_terminal_key)(app, wk, id); } }
}

fn terminal_key_impl(app: &mut App, wk: &str, id: &str) {
    let Some(cursor_row) = crate::terminal::split::speech_cursor_row(app, wk, id) else {
        return;
    };
    let cursor_row = Some(cursor_row);
    if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
        l.terminal_gen.set(None);
        l.terminal.step(OutputEvent::Key { wk, id, cursor_row });
    }
}

fn open_session(app: &App) -> Option<&str> {
    match &*app.route { crate::Route::Session { id, .. } => Some(id.as_str()), _ => None }
}
fn open_root(app: &App) -> Option<String> { open_session(app).map(|id| app.root_of(id).to_owned()) }
fn fallback_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() { opencode_i18n::t!("rune.session.untitled").to_owned() } else { trimmed.to_owned() }
}
fn session_or_root_title(app: &App, sid: &str) -> String {
    let own = app.session(sid).map(|s| &*s.title).filter(|t| !t.trim().is_empty());
    fallback_title(own.or_else(|| app.session(app.root_of(sid)).map(|s| &*s.title)).unwrap_or(""))
}

fn hear(app: &App, ty: &str, data: &Value, sid: &str) -> Option<Heard> {
    if crate::servers::registry::is_hidden(app, crate::servers::runtime::active(app)) {
        return None;
    }
    let open = open_session(app) == Some(sid);
    let open_family = open || open_root(app).as_deref() == Some(app.root_of(sid));
    let session = sid.to_owned();
    let eligible = || app.session_alert_title(sid).is_some();
    let family_eligible = || app.session_alert_title(sid).is_some() || app.session_alert_title(app.root_of(sid)).is_some();
    Some(match ty {
        "session.execution.started" if open => Heard::Started { session },
        "session.reasoning.started" if open => Heard::Thinking { session, now: *app.clock },
        "session.tool.input.started" => {
            let (id, name) = (data["id"].as_str()?, data["name"].as_str()?);
            Heard::ToolInputStarted { session, id: id.to_owned(), name: name.to_owned() }
        }
        "session.tool.called" if open => {
            let id = data["id"].as_str().unwrap_or("");
            let name = data["name"].as_str().or_else(|| app.kernel.slots.untracked(&SPEECH).tool_name(sid, id))?;
            Heard::Tool { session, step: crate::agent_rows::step_of(name, &data["input"]), now: *app.clock }
        }
        "session.execution.succeeded" if open => Heard::Succeeded { session, reply: split::reply_summary(app, sid) },
        "session.execution.failed" if open => Heard::Failed { session, error: data["error"]["message"].as_str().or(data["error"].as_str()).map(str::to_owned) },
        "session.execution.interrupted" if open => Heard::Interrupted { session },
        "session.execution.succeeded" | "session.execution.failed" if eligible() => {
            let title = app.session(sid).filter(|s| s.parent.is_none()).map(|s| fallback_title(&s.title))?;
            Heard::Elsewhere { title, failed: ty == "session.execution.failed" }
        }
        // The open page's own requests are said as its dock shows them (`poll`).
        "permission.asked" if !open_family && family_eligible() => {
            let unattended = data["metadata"]["unattended"].as_bool() == Some(true);
            let target = unattended
                .then(|| {
                    ["command", "code", "prompt"]
                        .into_iter()
                        .find_map(|k| data["metadata"][k].as_str().filter(|s| !s.trim().is_empty()))
                })
                .flatten()
                .or_else(|| data["resources"].as_array().and_then(|r| r.first()).and_then(Value::as_str));
            let title = session_or_root_title(app, sid);
            Heard::AskedElsewhere { words: format!("{title}: {}", split::permission_words(data["action"].as_str().unwrap_or(""), target)) }
        }
        "form.created" if !open_family && family_eligible() => {
            let title = session_or_root_title(app, sid);
            Heard::AskedElsewhere { words: opencode_i18n::t!("sidebar.inbox.announce.input", title = title) }
        }
        _ => return None,
    })
}
