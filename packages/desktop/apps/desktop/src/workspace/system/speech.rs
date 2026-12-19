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

use std::{cell::Cell, collections::VecDeque};

use rune::{LiveRegion, Tracked, Tx};
use serde_json::Value;

use crate::App;
use opencode_kit::model::{Message, Part, Pending};

/// The least time between two tools said for one run, in seconds.
const TOOL_GAP: f64 = 4.0;
/// A finished reply's summary is cut here, in characters (trimmed to a word boundary).
const REPLY_MAX: usize = 1000;
/// How long late text deltas must pause after `session.execution.succeeded` before announcing once.
const REPLY_QUIET: f64 = 0.25;
/// Early announcements buffered while `Mode::Silent` waits for lazy assistive-tech activation.
const EARLY_CAP: usize = 4;
const EARLY_TTL: f64 = 3.0;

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
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DockStamp {
    route: (u64, u64),
    pending: (u64, u64),
    sessions_lineage: (u64, u64),
    checkout: (u64, u64),
    settings: (u64, u64),
    question: (u64, u64),
    language: (u64, u64),
}

#[inline]
fn cell_tv<T>(t: &Tracked<T>) -> (u64, u64) {
    (Tracked::id(t), Tracked::version(t))
}

fn current_dock_stamp(app: &App) -> DockStamp {
    let slots = &app.kernel.slots;
    DockStamp {
        route: cell_tv(&app.route),
        pending: cell_tv(&app.pending),
        sessions_lineage: crate::session_cost::sessions_lineage_version(app),
        checkout: cell_tv(app.checkout.tracked()),
        settings: cell_tv(&app.settings),
        question: slots.try_tracked(&crate::question::QUESTION).map_or((0, 0), cell_tv),
        language: cell_tv(&app.appearance_state.language),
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
    dock_stamp: Cell<Option<DockStamp>>,
    /// The focused terminal's output, as speech follows it.
    terminal: Output,
    /// Last `TerminalSession::generation()` observed for the focused terminal.
    terminal_gen: Cell<Option<u64>>,
    /// A finished open run whose reply text had not landed yet; announces once after text settles.
    awaiting_reply: Option<PendingReply>,
}

#[derive(Debug)]
struct PendingReply {
    session: String,
    saw_delta_at: Option<f64>,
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
}

/// One step of the machine: the next state and what to say, if anything.
pub fn step(turn: Turn, heard: Heard) -> (Turn, Option<Say>) {
    let polite = |words: String| Some(Say { words, how: LiveRegion::Polite });
    let assertive = |words: String| Some(Say { words, how: LiveRegion::Assertive });
    match (turn, heard) {
        (_, Heard::Started { session }) => (Turn::Working { session, said: None, tools: Vec::new() }, polite(opencode_i18n::t!("rune.a11y.working").to_owned())),
        (Turn::Working { session, said, mut tools }, Heard::ToolInputStarted { session: s, id, name }) if s == session => {
            tools.push((id, name));
            (Turn::Working { session, said, tools }, None)
        }
        (Turn::Working { session, said, tools }, Heard::Tool { session: s, step, now }) if s == session => {
            let quiet = said.as_ref().is_some_and(|(last, at)| *last == step || now - at < TOOL_GAP);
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
    if !listening_untracked(app) {
        if matches!(ty, "session.execution.failed" | "permission.asked" | "form.created")
            && let Some(heard) = hear(app, ty, data, sid)
            && let (_, Some(s)) = step(Turn::Working { session: sid.to_owned(), said: None, tools: Vec::new() }, heard)
        { let now = *app.clock; app.kernel.slots.get_mut(&SPEECH).say(s.words, s.how, now); }
        return;
    }
    if crate::flag("--log-speech") && (ty.starts_with("session.") || ty.ends_with(".asked") || ty.starts_with("form.")) {
        eprintln!("speech: {ty} session {sid:?} open {:?}", open_session(app));
    }
    if matches!(ty, "session.text.started" | "session.text.delta" | "session.text.ended" | "session.step.streamed")
        && matches!(&app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(l) if l.awaiting_reply.as_ref().is_some_and(|p| p.session == sid))
    {
        if ty == "session.text.ended" {
            let reply = reply_summary(app, sid);
            if let Some(reply) = reply && let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
                let done = opencode_i18n::t!("rune.a11y.done");
                l.queued.retain(|s| s.words != done);
                l.queued.push(Say { words: opencode_i18n::t!("rune.a11y.replied", reply = reply), how: LiveRegion::Polite });
                l.awaiting_reply = None;
            }
        } else {
            let now = *app.clock;
            if !matches!(&app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(l) if l.awaiting_reply.as_ref().is_some_and(|p| p.session == sid && p.saw_delta_at != Some(now))) { return; }
            if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode && let Some(p) = &mut l.awaiting_reply && p.session == sid {
                p.saw_delta_at = Some(now);
            }
        }
        return;
    }
    let Some(heard) = hear(app, ty, data, sid) else { return };
    let clear_pending = matches!(ty, "session.execution.started" | "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted");
    let awaiting = match &heard {
        Heard::Succeeded { session, reply: None } => Some(session.clone()),
        _ => None,
    };
    if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
        if clear_pending && l.awaiting_reply.as_ref().is_some_and(|p| p.session == sid) {
            l.awaiting_reply = None;
        }
        let (turn, say) = step(std::mem::take(&mut l.turn), heard);
        if say.is_some() && let Some(session) = awaiting {
            l.awaiting_reply = Some(PendingReply { session, saw_delta_at: None });
        }
        l.turn = turn;
        l.queued.extend(say);
    }
}

/// Says what waits, and announces and focuses a request the open page's dock started showing
/// (from `poll`). A poll in one frame says everything queued in it as one announcement, so a
/// reader hears it all rather than only the last.
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let was = listening_untracked(app);
    poll_inner(app, tx);
    listening_untracked(app) != was
}

/// Whether an assistive client read the window at the last poll (tracked for UI regions).
pub fn listening(app: &App) -> bool {
    matches!(app.kernel.slots.get(&SPEECH).mode, Mode::Listening(_))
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
    let (is_listening, now) = (tx.assistive_technology(), *app.clock);
    if !is_listening {
        if listening_untracked(app) { app.kernel.slots.get_mut(&SPEECH).mode.step(ModeEvent::Assistive(false), now); }
        return;
    }
    let was_listening = listening_untracked(app);
    let route_changed = !was_listening || matches!(&app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(l) if l.viewed.as_deref() != open_session(app));
    if route_changed {
        let viewed = open_session(app).map(str::to_owned);
        let busy = viewed.as_deref().is_some_and(|s| app.busy(s));
        let speech = app.kernel.slots.get_mut(&SPEECH);
        if !was_listening { speech.mode.step(ModeEvent::Assistive(true), now); }
        if let Mode::Listening(l) = &mut speech.mode { sync_viewed(l, viewed, busy); }
    }
    let dock_stamp = current_dock_stamp(app);
    let check_dock = matches!(&app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(l) if l.dock_stamp.get() != Some(dock_stamp));
    if check_dock {
        let shown = dock_request(app);
        let dock_changed = match &app.kernel.slots.untracked(&SPEECH).mode {
            Mode::Listening(l) => { l.dock_stamp.set(Some(dock_stamp)); shown.as_ref().map(|(id, _, _)| id) != l.dock.as_ref() }
            Mode::Silent(_) => false,
        };
        if dock_changed && let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
            if let Some((id, words, focus)) = shown {
                l.queued.push(Say { words, how: LiveRegion::Assertive });
                if l.in_prompt { tx.focus(focus, tx.focus_visible()); }
                l.dock = Some(id);
            } else { l.dock = None; }
        }
    }
    terminal_output(app, tx);
    pending_reply(app, tx);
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
        let words = join_queued(queued);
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
fn terminal_output(app: &mut App, tx: &mut Tx) {
    let focused = tx.focused() == Some(crate::terminal::grid::SCREEN_KEY);
    let target = if focused { app.terminal_focus() } else { None };
    let Some((wk, id)) = target else {
        if matches!(&app.kernel.slots.untracked(&SPEECH).mode, Mode::Listening(l) if !matches!(l.terminal, Output::Detached))
            && let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode
        {
            l.terminal.step(OutputEvent::Blurred);
            l.terminal_gen.set(None);
        }
        return;
    };
    let now = *app.clock;
    let (term_gen, snap) = {
        let Some(term_gen) = crate::terminal::split::speech_generation(app, &wk, &id) else {
            return;
        };
        if let Mode::Listening(l) = &app.kernel.slots.untracked(&SPEECH).mode {
            let same_term = match &l.terminal {
                Output::Attached { terminal, .. }
                | Output::Watching { terminal, .. }
                | Output::Pending { terminal, .. } => terminal.0 == wk && terminal.1 == id,
                Output::Detached => false,
            };
            let quiet_pending = match &l.terminal {
                Output::Pending { at, .. } => now - *at < OUTPUT_QUIET,
                _ => true,
            };
            if same_term && quiet_pending && l.terminal_gen.get() == Some(term_gen) {
                return;
            }
        }
        let Some(snap) = crate::terminal::split::speech_snapshot(app, &wk, &id) else {
            return;
        };
        (term_gen, snap)
    };
    if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
        l.terminal_gen.set(Some(term_gen));
        match l.terminal.step(OutputEvent::Poll { terminal: (wk, id), snap: &snap, now }) {
            Some(OutputEffect::WakeAt(at)) => tx.wake_at(at),
            Some(OutputEffect::Say(words)) => l.queued.push(Say { words, how: LiveRegion::Polite }),
            None => {}
        }
    }
}

/// A key went to the focused terminal (from `terminal::key_terminal`): the row the cursor is on
/// is the user's command, and output from here on is said.
pub fn terminal_key(app: &mut App, wk: &str, id: &str) {
    if !listening_untracked(app) {
        return;
    }
    let Some(cursor_row) = crate::terminal::split::speech_cursor_row(app, wk, id) else {
        return;
    };
    let cursor_row = Some(cursor_row);
    if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
        l.terminal_gen.set(None);
        l.terminal.step(OutputEvent::Key { wk, id, cursor_row });
    }
}

/// The request the open page's dock shows: its id, what a reader hears, and the key of what
/// takes focus.
fn dock_request(app: &App) -> Option<(String, String, String)> {
    if let Some(Pending::Permission { id, session, action, resources, automation, .. }) = session_view::dock::permission::asked(app) {
        let base = match automation {
            Some(job) => {
                let target = [job.command.as_str(), job.code.as_str(), job.prompt.as_str()]
                    .into_iter()
                    .find(|s| !s.trim().is_empty())
                    .or_else(|| resources.first().map(String::as_str).filter(|s| !s.trim().is_empty()));
                let q = session_view::dock::permission::automation_question(&action);
                match target {
                    Some(t) => format!("{}: {q}. {t}", job.name),
                    None => format!("{}: {q}", job.name),
                }
            }
            None => permission_words(&action, resources.first().map(String::as_str)),
        };
        let words = match session_view::dock::permission::origin(app, &session) {
            Some(who) => format!("{who}: {base}"),
            None => base,
        };
        return Some((id, words, session_view::dock::permission::PERMISSION_FOCUS.to_owned()));
    }
    let form = session_view::dock::question::asking(app)?;
    let field = form.fields.first();
    let ask = field.map(|f| if f.description.is_empty() { f.title.as_str() } else { f.description.as_str() }).unwrap_or("");
    Some((form.id.clone(), format!("{}. {ask}", opencode_i18n::t!("notification.question.title")), session_view::dock::question::initial_focus(app)))
}

fn join_queued(mut queued: Vec<Say>) -> String {
    queued.retain(|s| !s.words.trim().is_empty());
    if queued.len() <= 1 {
        return queued.pop().map_or_else(String::new, |s| s.words);
    }
    let cap: usize = queued.iter().map(|s| s.words.len()).sum::<usize>() + (queued.len() - 1) * 2;
    let mut out = String::with_capacity(cap);
    for (i, s) in queued.into_iter().enumerate() {
        if i > 0 {
            out.push_str(". ");
        }
        out.push_str(&s.words);
    }
    out
}

/// "Permission required. Run shell commands. git push origin main".
fn permission_words(action: &str, target: Option<&str>) -> String {
    let title = opencode_i18n::t!("notification.permission.title");
    let what = session_view::dock::permission::description(action).unwrap_or_else(|| crate::turns::tool_title(action));
    let parts = [title, what, target.unwrap_or("")];
    let mut cap = 0usize;
    let mut count = 0usize;
    for p in parts {
        if !p.is_empty() {
            cap += p.len();
            count += 1;
        }
    }
    let mut out = String::with_capacity(cap + count.saturating_sub(1) * 2);
    for p in parts {
        if !p.is_empty() {
            if !out.is_empty() {
                out.push_str(". ");
            }
            out.push_str(p);
        }
    }
    out
}

fn open_session(app: &App) -> Option<&str> {
    match &*app.route { crate::Route::Session { id, .. } => Some(id.as_str()), _ => None }
}
fn open_root(app: &App) -> Option<String> { open_session(app).map(|id| app.root_of(id).to_owned()) }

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
        "session.tool.input.started" => {
            let (id, name) = (data["id"].as_str()?, data["name"].as_str()?);
            Heard::ToolInputStarted { session, id: id.to_owned(), name: name.to_owned() }
        }
        "session.tool.called" if open => {
            let id = data["id"].as_str().unwrap_or("");
            let name = data["name"].as_str().or_else(|| app.kernel.slots.untracked(&SPEECH).tool_name(sid, id))?;
            Heard::Tool { session, step: crate::agent_rows::step_of(name, &data["input"]), now: *app.clock }
        }
        "session.execution.succeeded" if open => Heard::Succeeded { session, reply: reply_summary(app, sid) },
        "session.execution.failed" if open => Heard::Failed { session, error: data["error"]["message"].as_str().or(data["error"].as_str()).map(str::to_owned) },
        "session.execution.interrupted" if open => Heard::Interrupted { session },
        "session.execution.succeeded" | "session.execution.failed" if eligible() => {
            let title = app.session(sid).filter(|s| s.parent.is_none()).map(|s| s.title.to_string())?;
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
            let title = app.session(sid).map(|s| s.title.clone()).unwrap_or_default();
            Heard::AskedElsewhere { words: format!("{title}: {}", permission_words(data["action"].as_str().unwrap_or(""), target)) }
        }
        "form.created" if !open_family && family_eligible() => {
            let title = app.session(sid).map(|s| s.title.clone()).unwrap_or_default();
            Heard::AskedElsewhere { words: opencode_i18n::t!("sidebar.inbox.announce.input", title = title) }
        }
        _ => return None,
    })
}

fn pending_reply(app: &mut App, tx: &mut Tx) {
    let state = match &app.kernel.slots.untracked(&SPEECH).mode {
        Mode::Listening(l) => l.awaiting_reply.as_ref().map(|p| (p.session.clone(), p.saw_delta_at)),
        Mode::Silent(_) => None,
    };
    let Some((session, saw_delta_at)) = state else { return };
    if open_session(app) != Some(session.as_str()) {
        if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode { l.awaiting_reply = None; }
        return;
    }
    let Some(at) = saw_delta_at else { return };
    if *app.clock - at < REPLY_QUIET {
        tx.wake_at(at + REPLY_QUIET);
        return;
    }
    let reply = reply_summary(app, &session);
    if let Mode::Listening(l) = &mut app.kernel.slots.get_mut(&SPEECH).mode {
        if let Some(reply) = reply {
            let done = opencode_i18n::t!("rune.a11y.done");
            l.queued.retain(|s| s.words != done);
            l.queued.push(Say { words: opencode_i18n::t!("rune.a11y.replied", reply = reply), how: LiveRegion::Polite });
            l.awaiting_reply = None;
        } else if let Some(p) = &mut l.awaiting_reply && p.session == session {
            p.saw_delta_at = None;
        }
    }
}

/// Summary of the current turn's last assistant reply: joins its non-blank text parts without
/// Markdown emphasis marks and trims to a word boundary at [`REPLY_MAX`] characters.
fn reply_summary(app: &App, sid: &str) -> Option<String> {
    let assistant = app.transcripts.get(sid)?.messages.iter().rev().take_while(|m| !matches!(m, Message::User { .. })).find_map(|m| match m {
        Message::Assistant(a) if a.parts.iter().any(|p| matches!(p, Part::Text { text } if !text.is_blank())) => Some(a),
        _ => None,
    })?;
    let (mut out, mut chars, mut truncated) = (String::new(), 0usize, false);
    'parts: for part in assistant.parts.iter() {
        let Part::Text { text } = part else { continue };
        if text.is_blank() { continue; }
        let (raw, mut in_fence) = (text.as_cow(), false);
        for line in raw.lines().map(str::trim) {
            if line.starts_with("```") || line.starts_with("~~~") { in_fence = !in_fence; continue; }
            let cleaned = if in_fence { line } else { line.trim_start_matches(['#', '*', '-', '>', ' ']) };
            let mut wrote = false;
            for c in cleaned.chars() {
                if !in_fence && matches!(c, '*' | '`' | '_') { continue; }
                let need = usize::from(!wrote && !out.is_empty()) + 1;
                if chars + need > REPLY_MAX { truncated = true; break 'parts; }
                if !wrote && !out.is_empty() { out.push(' '); }
                out.push(c);
                chars += need;
                wrote = true;
            }
        }
    }
    if truncated {
        if let Some(cut) = out.rfind(char::is_whitespace) && out[..cut].chars().count() >= REPLY_MAX / 2 {
            out.truncate(cut);
        }
        let end = out.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':')).len();
        out.truncate(end);
        out.push('\u{2026}');
    }
    (!out.is_empty()).then_some(out)
}
