//! Quiet, Low verbosity's transcript with the `quiet-transcript` experiment on: all the prose, one live line while the
//! newest reply works, and a closing line once it rests, when it did work.
//!
//! A reply is everything shown for one request, up to the next real input, with the continuations its agents and
//! background jobs wake. Its thoughts, calls, agent receipts and per-message footers are hidden. Past replies read as
//! prose with their breaks (errors, interruptions, compactions); only the newest ends in a [`Spec::Reply`] row, whose
//! line [`Tail`] says in the prose's column, a blank row above it.
//! `session.details` reveals the hidden work in this view only ([`super::grouping::Settings::revealed`]): each run
//! of it between visible rows is one open activity group, with its reads and instructions open inside and its
//! thoughts folded unless thinking shows. Nothing in the transcript spins but the live line, which comes at once, and
//! changes or goes only once what it says next held for a moment, so a gap between steps does not blink it. While the
//! reader scrolls it out of view, the prompt footer's pill counts the background work in its place; as they come back,
//! the pill fades out over [`HANDOFF`] and the line fades in.

use std::borrow::Cow;
use std::collections::HashSet;
use std::time::Instant;

use opencode_api::generated::{
    SessionMessageAssistant, SessionMessageAssistantContentItem, SessionMessageAssistantReasoning,
    SessionMessageAssistantTool, SessionMessageAssistantToolState, SessionMessageCompaction, SessionMessageSynthetic,
};
use opencode_store::{MessageKey, SessionStatus, State};
use opencode_tui_ui::motion::{Spinner, clamp, smootherstep};
use opencode_tui_ui::theme::tint;
use opencode_tui_ui::tool_info::{SubagentInput, ToolInput, ToolKind, tool_metadata};

use super::grouping::{Group, Kind, has_instruction_paths, nest};
use super::messages::list::{Context, Messages, Spec};
use crate::prelude::*;
use crate::subagents::{Busy, cut, width, within};

/// The live line changes or goes once what it says next held this long, and holds what it says at least [`HOLD`]; a
/// change that keeps changing shows [`DEFER`] after it began.
const SETTLE: Duration = Duration::from_millis(400);
const HOLD: Duration = Duration::from_millis(400);
const DEFER: Duration = Duration::from_millis(800);
/// How long the live line and the prompt footer's pill take to fade as the reader scrolls the line out of view and
/// back.
pub(crate) const HANDOFF: Duration = Duration::from_millis(200);

/// How far a fade that started at `start` has come by `now`, eased, from 0 to 1.
pub(crate) fn handed(start: Instant, now: Instant) -> f64 {
    smootherstep(clamp(now.saturating_duration_since(start).as_secs_f64() / HANDOFF.as_secs_f64()))
}

/// The row that ends the newest reply, whose line [`Tail`] says.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    /// The input that started it, else its first loaded message.
    pub start: MessageKey,
    /// Its messages, oldest first.
    pub messages: Vec<MessageKey>,
    /// The session still works on it.
    pub live: bool,
}

enum Role {
    /// Starts a reply: a prompt, the user's own shell command or skill, or a notice that woke the session by itself.
    Input,
    Hidden,
    /// Part of the reply, though nothing to hide or show: a thought without text.
    Skip,
    Shown,
    /// Shown between replies, and part of neither: a model switch, a compaction.
    Aside,
}

fn role(spec: &Spec, index: Messages<'_>, blocked: &HashSet<&str>) -> Role {
    match spec {
        Spec::Message(key) => match index.get(*key) {
            Some(SessionMessageInfo::User(_) | SessionMessageInfo::Shell(_) | SessionMessageInfo::Skill(_)) => {
                Role::Input
            }
            Some(SessionMessageInfo::System(_)) => Role::Hidden,
            Some(message @ SessionMessageInfo::Synthetic(synthetic)) => {
                let hidden = !failed_command(synthetic) && (report(synthetic) || has_instruction_paths(Some(message)));
                if hidden { Role::Hidden } else { Role::Input }
            }
            Some(SessionMessageInfo::Idle(_)) => Role::Shown,
            _ => Role::Aside,
        },
        Spec::Part { message, part } => {
            let Some(item) = index.assistant(*message).and_then(|assistant| part.resolve(assistant)) else {
                return Role::Hidden;
            };
            match item {
                SessionMessageAssistantContentItem::Tool(tool) => {
                    let asks = ToolKind::of_ignore_ascii_case(&tool.name) == ToolKind::Question;
                    if asks || blocked.contains(tool.id.as_str()) { Role::Shown } else { Role::Hidden }
                }
                SessionMessageAssistantContentItem::Text(_) => Role::Shown,
                SessionMessageAssistantContentItem::Reasoning(part) if !thinks(part) => Role::Skip,
                _ => Role::Hidden,
            }
        }
        Spec::Footer(key) => match index.assistant(*key) {
            Some(assistant) if assistant.error.is_some() || assistant.retry.is_some() => Role::Shown,
            _ => Role::Hidden,
        },
        _ => Role::Aside,
    }
}

/// Work that came back to the session that started it: an agent's, a background command's or a script's report.
fn report(synthetic: &SessionMessageSynthetic) -> bool {
    matches!(meta(synthetic, "source"), Some("subagent" | "shell" | "codemode")) || meta(synthetic, "jobID").is_some()
}

/// The user's own shell command that failed to start, which the server reports without a shell or a job: it shows as
/// the input it was, and no reply's failure.
fn failed_command(synthetic: &SessionMessageSynthetic) -> bool {
    meta(synthetic, "source") == Some("shell")
        && meta(synthetic, "state") == Some("error")
        && meta(synthetic, "shellID").is_none()
        && meta(synthetic, "jobID").is_none()
}

fn meta<'a>(synthetic: &'a SessionMessageSynthetic, key: &str) -> Option<&'a str> {
    synthetic.metadata.as_ref()?.get(key)?.as_str()
}

pub fn interrupted(assistant: &SessionMessageAssistant) -> bool {
    assistant.error.as_ref().is_some_and(|error| error.message == "Step interrupted")
}

/// The thought has text to show: OpenRouter's placeholder for a redacted one is none.
fn thinks(part: &SessionMessageAssistantReasoning) -> bool {
    !matches!(part.text.trim(), "" | "[REDACTED]")
}

#[derive(Default)]
struct Open {
    start: Option<MessageKey>,
    /// The reply's messages, kept only where the rows reach the newest reply, whose last row lists them.
    messages: Vec<MessageKey>,
    /// Some row hidden since the last one shown was work, not only a footer.
    worked: bool,
    /// The hidden rows since the last one shown, kept only to fold them in with `reveal`.
    hidden: Vec<Spec>,
    /// Where the reply's last row goes: after its own rows, before what an aside put after them.
    end: usize,
}

impl Open {
    /// Hides `spec`, and with `reveal` keeps it for the group it folds into.
    fn hide(&mut self, spec: Spec, reveal: bool) {
        self.worked |= matches!(spec, Spec::Message(_) | Spec::Part { .. });
        if reveal {
            self.hidden.push(spec);
        }
    }

    /// Drops the hidden rows before a visible one, or with `reveal` folds their work into one group. The reply's last
    /// row goes after the work they did. A group is `completed` unless the reply still works on it.
    fn flush(&mut self, out: &mut Vec<Spec>, index: Messages<'_>, reveal: bool, completed: bool) {
        let hidden = std::mem::take(&mut self.hidden);
        if !std::mem::take(&mut self.worked) {
            return;
        }
        // The group's header counts calls, thoughts and instructions; work of nothing else would leave it blank.
        let counted = |spec: &Spec| match spec {
            Spec::Part { .. } => true,
            Spec::Message(key) => has_instruction_paths(index.get(*key)),
            _ => false,
        };
        if reveal && hidden.iter().any(counted) {
            let work: Vec<Spec> = hidden.into_iter().filter(|spec| !matches!(spec, Spec::Footer(_))).collect();
            let size = work.len();
            let children = nest(work, index);
            out.push(Spec::Group(Group { kind: Kind::Activity, children, size, completed, pending: Vec::new() }));
        }
        self.end = out.len();
    }

    /// Ends the session's newest reply in a [`Spec::Reply`] row, unless it has no answer. A past one keeps its
    /// interruption's or error's own row as its only mark.
    fn close(mut self, out: &mut Vec<Spec>, index: Messages<'_>, live: bool, reveal: bool) {
        let mut end = self.end;
        // The closing line says an interruption that ended the reply, also before an aside such as a compaction; one
        // its agents went on after keeps its row.
        let last = self.messages.iter().rev().find(|key| !compaction(index, **key));
        if !live
            && let Some(Spec::Footer(key)) = end.checked_sub(1).and_then(|at| out.get(at))
            && last == Some(key)
            && index.assistant(*key).is_some_and(interrupted)
        {
            out.remove(end - 1);
            end -= 1;
        }
        let answered = live || self.messages.iter().any(|key| index.assistant(*key).is_some());
        let worked = self.worked;
        self.flush(out, index, reveal, !live);
        // Work without an answer (instructions read before the first prompt) has no closing line to belong to.
        let Some(start) = self.start.or(self.messages.first().copied()).filter(|_| answered) else { return };
        let end = if live || worked { out.len() } else { end };
        out.insert(end.min(out.len()), Spec::Reply(Reply { start, messages: self.messages, live }));
    }
}

/// The quiet rows of `rows`. `blocked` are the calls waiting on a permission request, which show; `live` says the
/// session still works on the newest reply; `tail` says the rows reach the session's newest, whose reply alone ends
/// in a [`Spec::Reply`]; with `reveal` each run of hidden work is a group in its place.
pub fn project(
    rows: Vec<Spec>,
    index: Messages<'_>,
    blocked: &HashSet<&str>,
    live: bool,
    tail: bool,
    reveal: bool,
) -> Vec<Spec> {
    // Without `reveal` most rows are work that hides.
    let mut out = Vec::with_capacity(if reveal { rows.len() } else { rows.len() / 4 });
    let mut open = Open::default();
    for spec in rows {
        let role = role(&spec, index, blocked);
        if matches!(role, Role::Input) {
            open.flush(&mut out, index, reveal, true);
            open.start = match spec {
                Spec::Message(key) => Some(key),
                _ => None,
            };
            out.push(spec);
            open.end = out.len();
            open.messages.clear();
            continue;
        }
        // A compaction counts too: its live line says `Compacting` until it ends in place.
        if let Spec::Message(key) | Spec::Part { message: key, .. } | Spec::Footer(key) = &spec
            && tail
            && (!matches!(role, Role::Aside) || compaction(index, *key))
            && open.messages.last() != Some(key)
        {
            open.messages.push(*key);
        }
        match role {
            Role::Hidden => open.hide(spec, reveal),
            Role::Skip => {}
            Role::Shown => {
                open.flush(&mut out, index, reveal, true);
                out.push(spec);
                open.end = out.len();
            }
            Role::Aside | Role::Input => {
                open.flush(&mut out, index, reveal, true);
                out.push(spec);
            }
        }
    }
    if !tail {
        open.flush(&mut out, index, reveal, true);
        return out;
    }
    open.close(&mut out, index, live, reveal);
    out
}

fn compaction(index: Messages<'_>, key: MessageKey) -> bool {
    matches!(index.get(key), Some(SessionMessageInfo::Compaction(_)))
}

/// How a call ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Running,
    Done,
    Failed,
    /// The user declined or stopped it, which is no failure.
    Stopped,
}

fn outcome(tool: &SessionMessageAssistantTool) -> Outcome {
    let metadata = tool_metadata(&tool.state);
    match &tool.state {
        SessionMessageAssistantToolState::Streaming(_) | SessionMessageAssistantToolState::Running(_) => {
            Outcome::Running
        }
        SessionMessageAssistantToolState::Error(state) => {
            let message = state.error.message.as_str();
            let declined = ["QuestionRejectedError", "rejected permission", "specified a rule", "user dismissed"];
            let stopped = declined.iter().any(|needle| message.contains(needle))
                || metadata.get("interrupted") == Some(&Value::Bool(true))
                || state.error.r#type == "aborted"
                || message.contains("interrupted");
            if stopped { Outcome::Stopped } else { Outcome::Failed }
        }
        _ => match metadata.get("exit").and_then(Value::as_f64) {
            _ if metadata.get("timeout") == Some(&Value::Bool(true)) => Outcome::Failed,
            Some(code) if code != 0.0 => Outcome::Failed,
            _ if metadata.get("error") == Some(&Value::Bool(true)) => Outcome::Failed,
            _ => Outcome::Done,
        },
    }
}

/// A call's metadata entry `key`, borrowed from the call, as [`tool_metadata`] reads it.
fn metadata<'a>(state: &'a SessionMessageAssistantToolState, key: &str) -> Option<&'a Value> {
    match state {
        SessionMessageAssistantToolState::Streaming(_) => None,
        SessionMessageAssistantToolState::Running(state) => state.metadata.get(key),
        SessionMessageAssistantToolState::Completed(state) => state.metadata.as_ref()?.get(key),
        SessionMessageAssistantToolState::Error(state) => state.metadata.as_ref()?.get(key),
        SessionMessageAssistantToolState::Unknown(state) => state.get("status").and(state.get("metadata"))?.get(key),
    }
}

/// What a reply's work amounts to, as its closing line says it.
#[derive(Default)]
struct Tally<'a> {
    files: HashSet<&'a str>,
    /// The child sessions its calls started, and those that reported.
    launched: HashSet<&'a str>,
    reported: HashSet<&'a str>,
    /// Agents a script started without naming their sessions.
    unnamed: usize,
    failed: usize,
    /// The calls it made, questions aside: thoughts and prose alone are no work.
    calls: usize,
}

impl<'a> Tally<'a> {
    fn of(messages: &[MessageKey], index: Messages<'a>) -> Self {
        let mut tally = Self::default();
        for key in messages {
            match index.get(*key) {
                Some(SessionMessageInfo::Assistant(assistant)) => {
                    for item in &assistant.content {
                        if let SessionMessageAssistantContentItem::Tool(tool) = item {
                            tally.tool(tool);
                        }
                    }
                }
                Some(info @ SessionMessageInfo::Synthetic(synthetic)) if !has_instruction_paths(Some(info)) => {
                    tally.failed += usize::from(meta(synthetic, "state") == Some("error"));
                    if let Some(child) = meta(synthetic, "childID") {
                        tally.reported.insert(child);
                    }
                }
                _ => {}
            }
        }
        tally
    }

    fn tool(&mut self, tool: &'a SessionMessageAssistantTool) {
        let kind = ToolKind::of_ignore_ascii_case(&tool.name);
        if kind == ToolKind::Question {
            return;
        }
        self.calls += 1;
        self.failed += usize::from(outcome(tool) == Outcome::Failed);
        let entry = |key| metadata(&tool.state, key);
        if kind != ToolKind::Execute {
            let child = entry("sessionID").or(entry("sessionId")).and_then(Value::as_str);
            return self.count(kind, ToolInput::of(&tool.state), entry("files"), child);
        }
        let calls = entry("toolCalls").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        for call in calls {
            let name = call.get("tool").and_then(Value::as_str).unwrap_or_default();
            let kind = if matches!(name, "agent" | "agent.start") { ToolKind::Subagent } else { ToolKind::of(name) };
            let input = call.get("input").map(ToolInput::json).unwrap_or_default();
            let child = call.get("metadata").and_then(|metadata| metadata.get("sessionID")).and_then(Value::as_str);
            self.count(kind, input, None, child);
        }
        self.paths(entry("files"));
    }

    fn count(&mut self, kind: ToolKind, input: ToolInput<'a>, files: Option<&'a Value>, child: Option<&'a str>) {
        match kind {
            ToolKind::Edit | ToolKind::Write | ToolKind::Patch => {
                if !self.paths(files)
                    && let Some(path) = input.any_path()
                {
                    self.file(path);
                }
            }
            ToolKind::Subagent => match child.or(SubagentInput(input).session_id().non_empty()) {
                Some(child) => drop(self.launched.insert(child)),
                None => self.unnamed += 1,
            },
            _ => {}
        }
    }

    /// Takes in the changed files a call's metadata lists; false when it lists none.
    fn paths(&mut self, files: Option<&'a Value>) -> bool {
        let files = files.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let path = |file| ["filePath", "file", "relativePath"].iter().find_map(|key| Value::get(file, key)?.as_str());
        files.iter().filter_map(path).map(|path| self.file(path)).count() > 0
    }

    /// Counts a changed file once, whether a call names it in full or from the session's directory.
    fn file(&mut self, path: &'a str) {
        if self.files.contains(path) {
            return;
        }
        let tail = |long: &str, short: &str| long.strip_suffix(short).is_some_and(|rest| rest.ends_with('/'));
        if !self.files.iter().any(|known| tail(known, path) || tail(path, known)) {
            self.files.insert(path);
        }
    }

    /// Each agent once, however often it was launched and reported.
    fn agents(&self) -> usize {
        self.launched.union(&self.reported).count().max(self.launched.len() + self.unnamed)
    }

    /// The reply ran tools, changed files, had agents work or failed at something.
    fn worked(&self) -> bool {
        self.calls > 0 || !self.files.is_empty() || self.agents() > 0 || self.failed > 0
    }
}

fn plural(count: usize, noun: &str) -> String {
    match count {
        1 => format!("1 {noun}"),
        _ => format!("{count} {noun}s"),
    }
}

/// `14s`, `3m 05s`, `2h 10m`: whole units that keep their width as they tick.
fn clock(milliseconds: f64) -> String {
    let seconds = (milliseconds / 1000.0).max(0.0) as u64;
    match seconds {
        0..60 => format!("{}s", seconds.max(1)),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// Styled runs of one row.
type Rich = Vec<(String, Color)>;

fn spans(rich: &Rich) -> Vec<Span<'static>> {
    rich.iter().map(|(text, color)| Span::styled(text.clone(), Style::new().fg(*color))).collect()
}

/// `clauses` joined by ` · ` in `room` cells. Those that do not fit go, the last first, except the ones to `keep`.
fn join(clauses: Vec<(String, Color, bool)>, separator: Color, room: usize) -> Rich {
    let mut clauses = clauses;
    let total = |clauses: &[(String, Color, bool)]| {
        clauses.iter().map(|(text, _, _)| width(text) + 3).sum::<usize>().saturating_sub(3)
    };
    while total(&clauses) > room && clauses.len() > 1 {
        let last = clauses.iter().rposition(|(_, _, keep)| !keep).unwrap_or(clauses.len() - 1);
        drop(clauses.remove(last));
    }
    let mut out = Rich::with_capacity(clauses.len() * 2);
    for (index, (text, color, _)) in clauses.into_iter().enumerate() {
        if index > 0 {
            out.push((" · ".to_owned(), separator));
        }
        out.push((if width(&text) <= room { text } else { fit(&text, room) }, color));
    }
    out
}

/// `text` cut to `room` cells with an ellipsis, as wide as the terminal draws it: unlike [`cut`], an emoji that a
/// variation selector makes wide takes its two cells.
fn fit(text: &str, room: usize) -> String {
    let mut out = String::new();
    for character in text.chars() {
        out.push(character);
        if width(&out) + 1 > room {
            out.pop();
            break;
        }
    }
    out.push('…');
    out
}

/// A reply's last row: the live line while the session works on it, then its closing line on the same row.
pub struct Tail(Rc<Inner>);

struct Inner {
    app: App,
    /// The reply's row, whose blank row above comes and goes with the line.
    row: View,
    line: View,
    /// The spinner and the text, which a click opens the session popup from while the line counts background work.
    hit: View,
    /// The spinner's place in the prose's column, shown while it spins, and the spinner in its color.
    slot: View,
    spinner: RefCell<Option<(Spinner, Color)>>,
    text: Text,
    /// What the row says, and since when, on the app's clock.
    said: RefCell<Say>,
    since: Cell<Instant>,
    /// What it says once that settled.
    next: RefCell<Option<Next>>,
    /// Shows the next once it settled.
    timer: Cell<Option<TimerId>>,
    color: Cell<Color>,
    /// The page the line fades in from.
    backdrop: Cell<Color>,
    /// When the line began to fade in, until it shows in full.
    fade: Cell<Option<Instant>>,
    /// The transcript's content width.
    width: Cell<usize>,
    painted: RefCell<Rich>,
    /// The popup's tab a click opens, while the line counts background work.
    tab: Cell<Option<&'static str>>,
    /// The resting reply's closing line, and what it came from.
    rested: RefCell<Option<(Rested, Closing)>>,
    this: Weak<Inner>,
}

/// A closing line's clauses: their text, color, and whether they stay when the line is short of room.
type Closing = Rc<[(String, Color, bool)]>;

/// What a resting reply's closing line comes from, which a render, a resize or a new theme that changes none of it
/// does not work out again: a reply that rests changes only as messages come or its last step ends.
struct Rested {
    messages: Vec<MessageKey>,
    completed: Option<f64>,
    tps: bool,
    legacy: bool,
    colors: (Color, Color),
}

/// What a reply's last row says.
#[derive(Clone, PartialEq)]
enum Say {
    Nothing,
    /// The resting reply's closing line.
    Closing(Closing),
    /// The live line's clauses, and the popup's tab on the background work it counts.
    Live(Vec<(Cow<'static, str>, bool)>, Option<&'static str>),
}

struct Next {
    say: Say,
    /// When the row first had something else to say, and when it first had this to say.
    first: Instant,
    seen: Instant,
}

impl Tail {
    /// The last row of a reply, whose `row` it shows and hides.
    pub fn new(cx: &Context<'_>, row: &View) -> Self {
        let app = cx.app;
        row.visible(false);
        let slot = View::new(app).row().width(2).shrink(0.0).visible(false);
        let text = Text::new(app, "").wrap(WrapMode::None).min_width(0);
        let hit = View::new(app).row().min_width(0).child(&slot).child(&text);
        // The prose's column: the live line's spinner in it and its text two cells on, the closing line's text in it.
        let line = View::new(app).row().height(1).shrink(0.0).padding_edge(Edge::Left, 3).child(&hit);
        let inner = Rc::new_cyclic(|this| Inner {
            app: app.clone(),
            row: row.clone(),
            line,
            hit,
            slot,
            spinner: RefCell::default(),
            text,
            said: RefCell::new(Say::Nothing),
            since: Cell::new(app.now()),
            next: RefCell::default(),
            timer: Cell::new(None),
            color: Cell::new(cx.theme.text.muted),
            backdrop: Cell::new(cx.theme.background.base),
            fade: Cell::new(None),
            width: Cell::new(cx.content_width()),
            painted: RefCell::default(),
            tab: Cell::new(None),
            rested: RefCell::default(),
            this: this.clone(),
        });
        let (weak, tui) = (Rc::downgrade(&inner), cx.tui.weak());
        inner.hit.on_click(move |cx, _| {
            let Some(tab) = weak.upgrade().and_then(|inner| inner.tab.get()) else { return };
            if cx.app().selected_text().is_some_and(|text| !text.is_empty()) {
                return;
            }
            // The popup on the tab of what the line counts, as the footer's pill opens it.
            cx.defer(bind!(tui, |tui, _| {
                tui.keymap.dispatch("session.child.first", Some(tab));
            }));
        });
        Self(inner)
    }

    pub fn root(&self) -> &View {
        &self.0.line
    }

    /// Says the live line while the session or its background works on `reply`, else its closing line, and hides the
    /// row, blank row above included, while there is nothing to say. The line comes at once, and the live line changes
    /// and goes once that settled; it goes at once while the prompt's dock asks something.
    pub fn update(&self, cx: &Context<'_>, reply: &Reply) {
        let inner = &self.0;
        // The row paints again only when what it says, its look or its room changed.
        let look = (cx.theme.text.muted, cx.theme.background.base, cx.content_width());
        let restyled =
            (inner.color.replace(look.0), inner.backdrop.replace(look.1), inner.width.replace(look.2)) != look;
        let around = Around::get(cx.around, cx.state, cx.session);
        if around.asks {
            return inner.show(Say::Nothing, restyled);
        }
        if !reply.live {
            let clauses = inner.closing(cx, reply);
            return inner.want(if clauses.is_empty() { Say::Nothing } else { Say::Closing(clauses) }, restyled);
        }
        let running = cx.state.status(cx.session) == SessionStatus::Running;
        inner.want(live(running.then(|| action(cx)), around.busy), restyled);
    }

    /// Fades the live line in from the page over [`HANDOFF`], as the reader scrolls back down to it and the footer's
    /// pill fades out. Any other line, or with animations off the live one too, shows at once.
    pub fn fade_in(&self) {
        let inner = &self.0;
        if !matches!(*inner.said.borrow(), Say::Live(..)) || !opencode_tui_ui::motion::running() {
            return;
        }
        let fading = inner.fade.replace(Some(inner.app.now())).is_some();
        inner.draw();
        if fading {
            return;
        }
        // Each frame until it shows in full; then no frame more.
        inner.app.animate(bind!(inner.this, |inner, cx, _| {
            let done = inner.fade.get().is_none_or(|start| handed(start, cx.app().now()) >= 1.0);
            if done {
                inner.fade.set(None);
            }
            inner.draw();
            !done
        }));
    }
}

/// The live line: what the session does while it runs and its most pressing background work, as the footer's pill
/// names it, `Running command · 9 agents`; while it rests and only its background works, `Waiting for 2 agents` or
/// `1 script running`.
fn live(action: Option<Cow<'static, str>>, busy: Busy) -> Say {
    let (count, tab) = match busy {
        Busy { agents: 1.., .. } => (plural(busy.agents, "agent"), "subagents"),
        Busy { scripts: 1.., .. } => (plural(busy.scripts, "script"), "scripts"),
        Busy { shells: 1.., .. } => (plural(busy.shells, "shell"), "shell"),
        _ => return action.map_or(Say::Nothing, |action| Say::Live(vec![(action, true)], None)),
    };
    let clauses = match action {
        Some(action) => vec![(action, true), (count.into(), false)],
        None if busy.agents > 0 => vec![(format!("Waiting for {count}").into(), true)],
        None => vec![(format!("{count} running").into(), true)],
    };
    Say::Live(clauses, Some(tab))
}

/// A resting reply's closing line, only when it worked, was interrupted or the rate shows: `Worked 14s · 2 files
/// edited · 1 failed`, `Interrupted · 10s`, `10s · 42.1 tok/s`. A reply of prose alone has none.
fn closing(cx: &Context<'_>, reply: &Reply, last: Option<(MessageKey, &SessionMessageAssistant)>) -> Closing {
    let theme = cx.theme;
    let muted = theme.text.muted;
    let tally = Tally::of(&reply.messages, cx.lookup);
    let (worked, interrupted) = (tally.worked(), last.is_some_and(|(_, last)| interrupted(last)));
    let rate = last
        .filter(|_| cx.tps)
        .and_then(|(key, _)| cx.lookup.position(key))
        .and_then(|position| super::messages::footer::tokens_per_second(cx.lookup.visible, Some(position), cx.legacy));
    if !worked && !interrupted && rate.is_none() {
        return Rc::new([]);
    }
    let time = spent(&reply.messages, cx.lookup).map(clock);
    let mut clauses = Vec::new();
    let mut add = |text: String, keep: bool| clauses.push((text, muted, keep));
    if worked {
        add(time.map_or_else(|| "Worked".to_owned(), |time| format!("Worked {time}")), true);
        if interrupted {
            add("interrupted".to_owned(), false);
        }
    } else {
        if interrupted {
            add("Interrupted".to_owned(), true);
        }
        if let Some(time) = time {
            add(time, false);
        }
    }
    if !tally.files.is_empty() {
        add(format!("{} edited", plural(tally.files.len(), "file")), false);
    }
    if tally.agents() > 0 {
        add(plural(tally.agents(), "agent"), false);
    }
    if tally.failed > 0 {
        clauses.push((format!("{} failed", tally.failed), theme.text.feedback.error.base, true));
    }
    if let Some(rate) = rate {
        clauses.push((format!("{rate:.1} tok/s"), muted, false));
    }
    clauses.into()
}

/// How long the reply's steps worked: the union of its finished assistant messages' spans, so a wait between them,
/// for an agent that reports minutes later, does not count.
fn spent(messages: &[MessageKey], index: Messages<'_>) -> Option<f64> {
    let mut spans: Vec<(f64, f64)> = messages
        .iter()
        .filter_map(|key| index.assistant(*key))
        .filter_map(|assistant| Some((assistant.time.created, assistant.time.completed?)))
        .collect();
    if spans.is_empty() {
        return None;
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut total, mut end) = (0.0, f64::MIN);
    for (start, stop) in spans {
        total += (stop - start.max(end)).max(0.0);
        end = end.max(stop);
    }
    Some(total)
}

/// What the live line reads beside its reply: a permission request or question waits in the session's subtree, which
/// the prompt's dock shows, and the background work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Around {
    pub asks: bool,
    pub busy: Busy,
}

impl Around {
    /// What `kept` holds, else what the store says, kept until the transcript empties it as the session's family,
    /// asks or background work change.
    pub fn get(kept: &Cell<Option<Self>>, state: &State, session: &SessionID) -> Self {
        if let Some(around) = kept.get() {
            return around;
        }
        // Few sessions ask at once: each that does is looked up from, not the subtree down.
        let mut asking = state.permission_sessions().chain(state.form_sessions());
        let around = Self { asks: asking.any(|id| within(state, session, id)), busy: Busy::read(state, session) };
        kept.set(Some(around));
        around
    }
}

/// The session or its background still works on its newest reply.
pub fn working(state: &State, session: &SessionID, around: &Cell<Option<Around>>) -> bool {
    state.status(session) == SessionStatus::Running || Around::get(around, state, session).busy.any()
}

/// What the running session does: `Thinking`, `Running command`, `Compacting`.
fn action(cx: &Context<'_>) -> Cow<'static, str> {
    let messages = cx.lookup.visible;
    let compacting = messages
        .iter()
        .rev()
        .take(8)
        .any(|message| matches!(message, SessionMessageInfo::Compaction(SessionMessageCompaction::Running(_))));
    if compacting {
        return "Compacting".into();
    }
    let last = messages.iter().rev().find_map(|message| match message {
        SessionMessageInfo::Assistant(assistant) => Some(assistant),
        _ => None,
    });
    let Some(last) = last.filter(|last| last.time.completed.is_none()) else { return "Thinking".into() };
    if last.retry.is_some() {
        return "Waiting to retry".into();
    }
    let running = last.content.iter().rev().find_map(|item| match item {
        SessionMessageAssistantContentItem::Tool(tool)
            if matches!(
                tool.state,
                SessionMessageAssistantToolState::Streaming(_) | SessionMessageAssistantToolState::Running(_)
            ) =>
        {
            Some(tool)
        }
        _ => None,
    });
    let label = match running {
        None => match last.content.last() {
            Some(SessionMessageAssistantContentItem::Text(text)) if !text.text.trim().is_empty() => "Writing",
            _ => "Thinking",
        },
        Some(tool) => match ToolKind::of_ignore_ascii_case(&tool.name) {
            ToolKind::Shell => "Running command",
            ToolKind::Execute => "Running code",
            ToolKind::Read | ToolKind::List => "Reading",
            ToolKind::Glob | ToolKind::Grep => "Searching",
            ToolKind::WebSearch => "Searching the web",
            ToolKind::WebFetch => "Fetching",
            ToolKind::Edit | ToolKind::Write | ToolKind::Patch => "Editing",
            ToolKind::Subagent => "Starting agent",
            ToolKind::Question => "Waiting for your answer",
            ToolKind::Skill => "Loading skill",
            _ => return format!("Running {}", cut(&tool.name, 24)).into(),
        },
    };
    label.into()
}

impl Inner {
    /// Shows `say` at once unless the line is live, else once it settled; `restyled` paints what it says now again.
    fn want(&self, say: Say, restyled: bool) {
        let said = self.said.borrow();
        if *said == say || !matches!(*said, Say::Live(..)) {
            drop(said);
            return self.show(say, restyled);
        }
        drop(said);
        if restyled {
            self.draw();
        }
        let now = self.app.now();
        let mut next = self.next.borrow_mut();
        match next.as_mut() {
            Some(next) if next.say == say => {}
            Some(next) => (next.say, next.seen) = (say, now),
            None => *next = Some(Next { say, first: now, seen: now }),
        }
        drop(next);
        self.settle();
    }

    /// Shows the next once it settled, else looks again when it will have: a change to the live line or its end once
    /// the change held for [`SETTLE`], or kept changing for [`DEFER`], and the line held what it says for [`HOLD`].
    fn settle(&self) {
        let due = {
            let next = self.next.borrow();
            let Some(next) = next.as_ref() else { return };
            (next.seen + SETTLE).min(next.first + DEFER).max(self.since.get() + HOLD)
        };
        let wait = due.saturating_duration_since(self.app.now());
        if wait.is_zero() {
            if let Some(next) = self.next.take() {
                self.show(next.say, false);
            }
            return;
        }
        if self.timer.get().is_none() {
            let timer = self.app.set_timeout(
                wait + Duration::from_millis(1),
                bind!(self.this, |inner, _| {
                    inner.timer.set(None);
                    inner.settle();
                }),
            );
            self.timer.set(Some(timer));
        }
    }

    /// Says `say` now, dropping what it would have said next. The row paints again only when that changes what it
    /// says, `restyled` asks, or the line fades in.
    fn show(&self, say: Say, restyled: bool) {
        self.stop();
        self.next.take();
        let changed = *self.said.borrow() != say;
        if changed {
            self.since.set(self.app.now());
            *self.said.borrow_mut() = say;
        }
        if changed || restyled || self.fade.get().is_some() {
            self.draw();
        }
    }

    /// [`closing`] of the resting `reply`, worked out again only when what it comes from changed.
    fn closing(&self, cx: &Context<'_>, reply: &Reply) -> Closing {
        let last = reply.messages.iter().rev().find_map(|key| Some((*key, cx.assistant(*key)?)));
        let colors = (cx.theme.text.muted, cx.theme.text.feedback.error.base);
        let completed = last.and_then(|(_, last)| last.time.completed);
        let same = |rested: &Rested| {
            rested.messages == reply.messages
                && (rested.completed, rested.tps, rested.legacy, rested.colors)
                    == (completed, cx.tps, cx.legacy, colors)
        };
        if let Some((_, clauses)) = self.rested.borrow().as_ref().filter(|(rested, _)| same(rested)) {
            return clauses.clone();
        }
        let clauses = closing(cx, reply, last);
        let rested = Rested { messages: reply.messages.clone(), completed, tps: cx.tps, legacy: cx.legacy, colors };
        *self.rested.borrow_mut() = Some((rested, clauses.clone()));
        clauses
    }

    /// Paints what the row says, the live line after its spinner, in the room the line's left padding and the spinner
    /// leave, and shows the row, blank row above included, only while it says something. While the line fades in, its
    /// colors are mixed into the page by how far it has come.
    fn draw(&self) {
        let level = self.fade.get().map_or(1.0, |start| handed(start, self.app.now()));
        let fade = |color: Color| if level < 1.0 { tint(self.backdrop.get(), color, level) } else { color };
        let color = fade(self.color.get());
        let said = self.said.borrow();
        let spins = matches!(*said, Say::Live(..));
        let room = self.width.get().saturating_sub(if spins { 5 } else { 3 }).max(1);
        let (line, tab) = match &*said {
            Say::Nothing => (Rich::new(), None),
            Say::Closing(clauses) => {
                let clauses = clauses.iter().map(|(text, shade, keep)| (text.clone(), fade(*shade), *keep)).collect();
                (join(clauses, color, room), None)
            }
            Say::Live(clauses, tab) => {
                let clauses = clauses.iter().map(|(text, keep)| (text.to_string(), color, *keep)).collect();
                (join(clauses, color, room), *tab)
            }
        };
        let shown = !matches!(*said, Say::Nothing);
        drop(said);
        self.row.visible(shown);
        self.spin(spins.then_some(color));
        self.point(tab);
        self.paint(line);
    }

    /// The popup's tab a click opens, with the clickable pointer over the line while there is one.
    fn point(&self, tab: Option<&'static str>) {
        if self.tab.replace(tab).is_some() != tab.is_some() {
            self.hit.mouse_pointer(if tab.is_some() { MousePointer::POINTER } else { MousePointer::DEFAULT });
        }
    }

    /// Shows the spinner in `color` in its place before the text, or with `None` takes it and its place away.
    fn spin(&self, color: Option<Color>) {
        let mut spinner = self.spinner.borrow_mut();
        match (color, spinner.as_mut()) {
            // A new color lays the spinner out again, so the same one is left alone.
            (Some(color), Some((shown, was))) => {
                if *was != color {
                    shown.set_color(color);
                    *was = color;
                }
            }
            (Some(color), None) => {
                let shown = Spinner::new(&self.app).color(color);
                self.slot.add(&shown);
                self.slot.visible(true);
                *spinner = Some((shown, color));
            }
            (None, _) => {
                if let Some((shown, _)) = spinner.take() {
                    shown.detach();
                    self.slot.visible(false);
                }
            }
        }
    }

    fn stop(&self) {
        if let Some(timer) = self.timer.take() {
            self.app.cancel_timer(timer);
        }
    }

    fn paint(&self, line: Rich) {
        if *self.painted.borrow() == line {
            return;
        }
        self.text.set_text(spans(&line));
        *self.painted.borrow_mut() = line;
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::messages::list::Part;
    use super::*;

    fn messages(value: Value) -> Vec<SessionMessageInfo> {
        serde_json::from_value(value).unwrap()
    }

    fn user(id: &str) -> Value {
        json!({ "id": id, "type": "user", "text": id, "time": { "created": 1 } })
    }

    fn assistant(id: &str, content: Value, extra: Value) -> Value {
        let mut message = json!({
            "id": id, "type": "assistant", "agent": "build", "model": { "providerID": "p", "id": "m" },
            "time": { "created": 1 }, "content": content,
        });
        message.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        message
    }

    fn tool(id: &str, name: &str) -> Value {
        json!({
            "type": "tool", "id": id, "name": name,
            "state": { "status": "completed", "input": {}, "content": [] }, "time": { "created": 1, "completed": 2 },
        })
    }

    fn part(message: u32, part: Part) -> Spec {
        Spec::Part { message: MessageKey(message), part }
    }

    /// The rows as `message`, `text`, `tool`, `footer`, `group:<entries>` and `reply:<start>:<live>`.
    fn kinds(specs: &[Spec]) -> Vec<String> {
        specs
            .iter()
            .map(|spec| match spec {
                Spec::Message(_) => "message".to_owned(),
                Spec::Part { part: Part::Text(_), .. } => "text".to_owned(),
                Spec::Part { .. } => "tool".to_owned(),
                Spec::Footer(_) => "footer".to_owned(),
                Spec::Group(group) => format!("group:{}", group.size),
                Spec::Reply(reply) => format!("reply:{}:{}", reply.start.0, reply.live),
                _ => "other".to_owned(),
            })
            .collect()
    }

    /// Two replies: thoughts, a read and a command between the prose, and a footer under each.
    fn two_replies(last: Value) -> (Vec<SessionMessageInfo>, Vec<Spec>) {
        let list = messages(json!([
            user("u1"),
            assistant(
                "a1",
                json!([
                    { "type": "reasoning", "text": "plan", "time": { "created": 1, "completed": 2 } },
                    tool("c1", "read"),
                    { "type": "text", "text": "One." },
                ]),
                json!({}),
            ),
            user("u2"),
            assistant("a2", json!([tool("c2", "shell"), { "type": "text", "text": "Two." }]), last),
        ]));
        let rows = vec![
            Spec::Message(MessageKey(0)),
            part(1, Part::Reasoning(0)),
            part(1, Part::Tool(1)),
            part(1, Part::Text(0)),
            Spec::Footer(MessageKey(1)),
            Spec::Message(MessageKey(2)),
            part(3, Part::Tool(0)),
            part(3, Part::Text(0)),
            Spec::Footer(MessageKey(3)),
        ];
        (list, rows)
    }

    #[test]
    fn quiet_shows_the_prose_and_ends_only_the_newest_reply_in_its_line() {
        let (list, rows) = two_replies(json!({}));
        let index = Messages::of(&list);
        let none = HashSet::new();
        let quiet = project(rows.clone(), index, &none, false, true, false);
        assert_eq!(kinds(&quiet), ["message", "text", "message", "text", "reply:2:false"]);
        // Short of the tail no reply ends.
        assert_eq!(
            kinds(&project(rows.clone(), index, &none, false, false, false)),
            ["message", "text", "message", "text"]
        );
        // Revealed, each run of work is one group in its place, without the footers.
        let revealed = project(rows.clone(), index, &none, true, true, true);
        assert_eq!(kinds(&revealed), ["message", "group:2", "text", "message", "group:1", "text", "reply:2:true"]);
        // A call that waits on a permission request shows.
        let blocked = HashSet::from(["c2"]);
        let waiting = project(rows, index, &blocked, true, true, false);
        assert_eq!(kinds(&waiting), ["message", "text", "message", "tool", "text", "reply:2:true"]);
    }

    #[test]
    fn an_interruption_that_ends_the_newest_reply_goes_into_its_closing_line() {
        let interrupted = json!({ "error": { "type": "aborted", "message": "Step interrupted" } });
        let (list, rows) = two_replies(interrupted);
        let index = Messages::of(&list);
        let none = HashSet::new();
        assert_eq!(
            kinds(&project(rows.clone(), index, &none, false, true, false)),
            ["message", "text", "message", "text", "reply:2:false"]
        );
        // While the reply still works, and in a past reply, the interruption keeps its row.
        assert_eq!(
            kinds(&project(rows.clone(), index, &none, true, true, false)),
            ["message", "text", "message", "text", "footer", "reply:2:true"]
        );
        assert_eq!(
            kinds(&project(rows.clone(), index, &none, false, false, false)),
            ["message", "text", "message", "text", "footer"]
        );
        // A compaction after it changes neither, and the live line follows the compaction.
        let mut list = list.clone();
        let compaction = json!({
            "id": "c1", "type": "compaction", "status": "running", "reason": "auto", "summary": "",
            "time": { "created": 3 },
        });
        list.push(serde_json::from_value(compaction).unwrap());
        let mut rows = [rows, vec![Spec::Message(MessageKey(4))]].concat();
        let index = Messages::of(&list);
        let quiet = project(rows.clone(), index, &none, false, true, false);
        assert_eq!(kinds(&quiet), ["message", "text", "message", "text", "reply:2:false", "message"]);
        let live = project(rows.clone(), index, &none, true, true, false);
        assert!(matches!(live.last(), Some(Spec::Reply(reply)) if reply.messages.contains(&MessageKey(4))));
        // An agent's report after the interruption, before the compaction: the reply went on, and the row stays.
        let report = json!({ "id": "s1", "type": "synthetic", "text": "done", "time": { "created": 3 },
                             "metadata": { "source": "subagent", "childID": "ses_c" } });
        list.insert(4, serde_json::from_value(report).unwrap());
        rows.pop();
        rows.extend([Spec::Message(MessageKey(4)), Spec::Message(MessageKey(5))]);
        let went_on = project(rows, Messages::of(&list), &none, false, true, false);
        assert_eq!(kinds(&went_on), ["message", "text", "message", "text", "footer", "reply:2:false", "message"]);
    }

    #[test]
    fn a_users_command_that_failed_to_start_shows_as_its_input() {
        let list = messages(json!([
            user("u1"),
            assistant("a1", json!([tool("c1", "shell"), { "type": "text", "text": "One." }]), json!({})),
            { "id": "s1", "type": "synthetic", "text": "User shell command failed to start", "description": "make",
              "time": { "created": 2 }, "metadata": { "source": "shell", "state": "error" } },
        ]));
        let rows = vec![
            Spec::Message(MessageKey(0)),
            part(1, Part::Tool(0)),
            part(1, Part::Text(0)),
            Spec::Footer(MessageKey(1)),
            Spec::Message(MessageKey(2)),
        ];
        // It ends the reply before it, with no failure to charge it, and waits for no answer of its own.
        let quiet = project(rows, Messages::of(&list), &HashSet::new(), false, true, false);
        assert_eq!(kinds(&quiet), ["message", "text", "message"]);
    }

    #[test]
    fn a_reply_works_for_the_union_of_its_finished_steps() {
        let step = |id: &str, created: u64, completed: Option<u64>| {
            let time = match completed {
                Some(completed) => json!({ "created": created, "completed": completed }),
                None => json!({ "created": created }),
            };
            assistant(id, json!([]), json!({ "time": time }))
        };
        let list = messages(json!([
            step("a", 0, Some(10_000)),
            // Overlaps the first, and a minute's wait for an agent follows it.
            step("b", 5_000, Some(15_000)),
            step("c", 75_000, Some(80_000)),
            // Unfinished, and ending before it began: neither counts.
            step("d", 90_000, None),
            step("e", 99_000, Some(95_000)),
        ]));
        let keys: Vec<MessageKey> = (0..5).map(MessageKey).collect();
        assert_eq!(spent(&keys, Messages::of(&list)), Some(20_000.0));
        assert_eq!(spent(&keys[3..4], Messages::of(&list)), None);
        assert_eq!(clock(20_000.0), "20s");
        assert_eq!([clock(0.0), clock(60_000.0), clock(3_725_000.0)], ["1s", "1m 00s", "1h 02m"]);
    }

    #[test]
    fn a_line_drops_its_clauses_from_the_end_and_never_passes_its_room() {
        let shade = Color::rgb(1, 2, 3);
        let clauses = || {
            vec![
                ("Worked 3m 05s".to_owned(), shade, true),
                ("2 files edited".to_owned(), shade, false),
                ("編集 🧑‍🔬 agents".to_owned(), shade, false),
                ("1 failed".to_owned(), shade, true),
            ]
        };
        // An emoji that a variation selector makes wide takes two cells.
        let wide = || vec![("☺\u{fe0f}".repeat(6), shade, true)];
        for room in 1..60 {
            let text: String = join(clauses(), shade, room).into_iter().map(|(text, _)| text).collect();
            assert!(width(&text) <= room, "{room}: {text}");
            if room >= width("Worked 3m 05s · 1 failed") {
                assert!(text.starts_with("Worked 3m 05s") && text.ends_with("1 failed"), "{room}: {text}");
            }
            let text: String = join(wide(), shade, room).into_iter().map(|(text, _)| text).collect();
            assert!(width(&text) <= room, "{room}: {text}");
        }
    }

    #[test]
    fn the_live_line_names_the_most_pressing_background_work() {
        let said = |action: Option<&'static str>, busy: Busy| match live(action.map(Cow::Borrowed), busy) {
            Say::Live(clauses, tab) => (clauses.into_iter().map(|(text, _)| text.into_owned()).collect(), tab),
            _ => (Vec::new(), None),
        };
        let busy = |agents, scripts, shells| Busy { agents, scripts, shells };
        assert_eq!(said(Some("Thinking"), busy(0, 0, 0)), (vec!["Thinking".to_owned()], None));
        assert_eq!(
            said(Some("Reading"), busy(3, 1, 1)),
            (vec!["Reading".to_owned(), "3 agents".to_owned()], Some("subagents"))
        );
        assert_eq!(said(None, busy(1, 2, 0)), (vec!["Waiting for 1 agent".to_owned()], Some("subagents")));
        assert_eq!(said(None, busy(0, 2, 1)), (vec!["2 scripts running".to_owned()], Some("scripts")));
        assert_eq!(said(None, busy(0, 0, 1)), (vec!["1 shell running".to_owned()], Some("shell")));
        assert!(matches!(live(None, busy(0, 0, 0)), Say::Nothing));
    }
}
