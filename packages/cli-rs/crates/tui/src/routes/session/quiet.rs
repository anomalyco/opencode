//! Low verbosity's transcript: all the prose, one live line while the newest reply works, and a closing line once it
//! rests, when it did work.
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

use std::collections::{BTreeSet, HashSet};
use std::time::Instant;

use opencode_api::generated::{
    SessionMessageAssistant, SessionMessageAssistantContentItem, SessionMessageAssistantReasoning,
    SessionMessageAssistantTool, SessionMessageAssistantToolState, SessionMessageCompaction, SessionMessageSynthetic,
};
use opencode_store::{MessageKey, SessionStatus};
use opencode_tui_ui::motion::{Spinner, clamp, smootherstep};
use opencode_tui_ui::theme::tint;
use opencode_tui_ui::tool_info::{SubagentInput, ToolInput, ToolKind, tool_metadata};

use super::grouping::{Group, Kind, instruction_paths, nest};
use super::messages::errors;
use super::messages::list::{Context, Messages, Spec};
use crate::prelude::*;
use crate::subagents::{Busy, cut, subtree, width};

/// The live line changes or goes once what it says next held this long, and holds what it says at least [`HOLD`]; a
/// change that keeps changing shows [`DEFER`] after it began.
const SETTLE: f64 = 400.0;
const HOLD: f64 = 400.0;
const DEFER: f64 = 800.0;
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
                let hidden = report(synthetic) || !instruction_paths(Some(message)).is_empty();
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
    messages: Vec<MessageKey>,
    /// The hidden rows since the last one shown.
    hidden: Vec<Spec>,
    /// Where the reply's last row goes: after its own rows, before what an aside put after them.
    end: usize,
}

impl Open {
    /// Hidden work, not only footers, is among `hidden`.
    fn worked(&self) -> bool {
        self.hidden.iter().any(|spec| matches!(spec, Spec::Message(_) | Spec::Part { .. }))
    }

    /// Drops the hidden rows before a visible one, or with `reveal` folds their work into one group. The reply's last
    /// row goes after the work they did. A group is `completed` unless the reply still works on it.
    fn flush(&mut self, out: &mut Vec<Spec>, index: Messages<'_>, reveal: bool, completed: bool) {
        let hidden = std::mem::take(&mut self.hidden);
        if !hidden.iter().any(|spec| matches!(spec, Spec::Message(_) | Spec::Part { .. })) {
            return;
        }
        // The group's header counts calls, thoughts and instructions; work of nothing else would leave it blank.
        let counted = |spec: &Spec| match spec {
            Spec::Part { .. } => true,
            Spec::Message(key) => !instruction_paths(index.get(*key)).is_empty(),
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
        // The closing line says an interruption that ended the reply; one its agents went on after keeps its row.
        if !live
            && self.hidden.is_empty()
            && end == out.len()
            && let Some(Spec::Footer(key)) = out.last()
            && index.assistant(*key).is_some_and(interrupted)
        {
            out.pop();
            end = out.len();
        }
        let answered = live || self.messages.iter().any(|key| index.assistant(*key).is_some());
        let worked = self.worked();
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
    let mut out = Vec::with_capacity(rows.len());
    let mut open = Open::default();
    for spec in rows {
        let role = role(&spec, index, blocked);
        if matches!(role, Role::Input) {
            open.flush(&mut out, index, reveal, true);
            let start = match spec {
                Spec::Message(key) => Some(key),
                _ => None,
            };
            out.push(spec);
            open = Open { start, end: out.len(), ..Open::default() };
            continue;
        }
        if let Spec::Message(key) | Spec::Part { message: key, .. } | Spec::Footer(key) = &spec
            && !matches!(role, Role::Aside)
            && open.messages.last() != Some(key)
        {
            open.messages.push(*key);
        }
        match role {
            Role::Hidden => {
                let empty = match &spec {
                    Spec::Part { message, part } => {
                        let item = index.assistant(*message).and_then(|assistant| part.resolve(assistant));
                        matches!(item, Some(SessionMessageAssistantContentItem::Reasoning(part)) if !thinks(part))
                    }
                    _ => false,
                };
                if !empty {
                    open.hidden.push(spec);
                }
            }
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

/// What a reply's work amounts to, as its closing line says it.
#[derive(Default)]
struct Tally {
    files: BTreeSet<String>,
    /// The child sessions its calls started, and those that reported.
    launched: BTreeSet<String>,
    reported: BTreeSet<String>,
    /// Agents a script started without naming their sessions.
    unnamed: usize,
    failed: usize,
    /// The calls it made, questions aside: thoughts and prose alone are no work.
    calls: usize,
}

impl Tally {
    fn of(messages: &[MessageKey], index: Messages<'_>) -> Self {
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
                Some(info @ SessionMessageInfo::Synthetic(synthetic)) if instruction_paths(Some(info)).is_empty() => {
                    tally.failed += usize::from(meta(synthetic, "state") == Some("error"));
                    if let Some(child) = meta(synthetic, "childID") {
                        tally.reported.insert(child.to_owned());
                    }
                }
                _ => {}
            }
        }
        tally
    }

    fn tool(&mut self, tool: &SessionMessageAssistantTool) {
        let kind = ToolKind::of_ignore_ascii_case(&tool.name);
        if kind == ToolKind::Question {
            return;
        }
        self.calls += 1;
        self.failed += usize::from(outcome(tool) == Outcome::Failed);
        let metadata = tool_metadata(&tool.state);
        if kind != ToolKind::Execute {
            let child = metadata.get("sessionID").or(metadata.get("sessionId")).and_then(Value::as_str);
            return self.count(kind, ToolInput::of(&tool.state), metadata.get("files"), child);
        }
        let calls = metadata.get("toolCalls").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        for call in calls {
            let name = call.get("tool").and_then(Value::as_str).unwrap_or_default();
            let kind = if matches!(name, "agent" | "agent.start") { ToolKind::Subagent } else { ToolKind::of(name) };
            let input = call.get("input").map(ToolInput::json).unwrap_or_default();
            let child = call.get("metadata").and_then(|metadata| metadata.get("sessionID")).and_then(Value::as_str);
            self.count(kind, input, None, child);
        }
        self.paths(metadata.get("files"));
    }

    fn count(&mut self, kind: ToolKind, input: ToolInput<'_>, files: Option<&Value>, child: Option<&str>) {
        match kind {
            ToolKind::Edit | ToolKind::Write | ToolKind::Patch => {
                if !self.paths(files)
                    && let Some(path) = input.any_path()
                {
                    self.file(path);
                }
            }
            ToolKind::Subagent => match child.or(SubagentInput(input).session_id().non_empty()) {
                Some(child) => drop(self.launched.insert(child.to_owned())),
                None => self.unnamed += 1,
            },
            _ => {}
        }
    }

    /// Takes in the changed files a call's metadata lists; false when it lists none.
    fn paths(&mut self, files: Option<&Value>) -> bool {
        let files = files.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let path = |file| ["filePath", "file", "relativePath"].iter().find_map(|key| Value::get(file, key)?.as_str());
        files.iter().filter_map(path).map(|path| self.file(path)).count() > 0
    }

    /// Counts a changed file once, whether a call names it in full or from the session's directory.
    fn file(&mut self, path: &str) {
        let tail = |long: &str, short: &str| long.strip_suffix(short).is_some_and(|rest| rest.ends_with('/'));
        if !self.files.iter().any(|known| known == path || tail(known, path) || tail(path, known)) {
            self.files.insert(path.to_owned());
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
    let mut out = Rich::new();
    for (index, (text, color, _)) in clauses.into_iter().enumerate() {
        if index > 0 {
            out.push((" · ".to_owned(), separator));
        }
        out.push((cut(&text, room), color));
    }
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
    /// The spinner's place in the prose's column, shown while it spins.
    slot: View,
    spinner: RefCell<Option<Spinner>>,
    text: Text,
    /// What the row says, and since when.
    said: RefCell<Say>,
    since: Cell<f64>,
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
    this: Weak<Inner>,
}

/// What a reply's last row says.
#[derive(Clone, PartialEq)]
enum Say {
    Nothing,
    /// The resting reply's closing line.
    Closing(Vec<(String, Color, bool)>),
    /// The live line's clauses, and the popup's tab on the background work it counts.
    Live(Vec<(String, bool)>, Option<&'static str>),
}

struct Next {
    say: Say,
    /// When the row first had something else to say, and when it first had this to say.
    first: f64,
    seen: f64,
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
            since: Cell::new(0.0),
            next: RefCell::default(),
            timer: Cell::new(None),
            color: Cell::new(cx.theme.text.muted),
            backdrop: Cell::new(cx.theme.background.base),
            fade: Cell::new(None),
            width: Cell::new(cx.content_width()),
            painted: RefCell::default(),
            tab: Cell::new(None),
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
        inner.color.set(cx.theme.text.muted);
        inner.backdrop.set(cx.theme.background.base);
        inner.width.set(cx.content_width());
        if asks(cx) {
            return inner.show(Say::Nothing);
        }
        if !reply.live {
            let clauses = closing(cx, reply);
            return inner.want(if clauses.is_empty() { Say::Nothing } else { Say::Closing(clauses) });
        }
        let running = cx.state.status(cx.session) == SessionStatus::Running;
        inner.want(live(running.then(|| action(cx)), Busy::read(cx.state, cx.session)));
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
fn live(action: Option<String>, busy: Busy) -> Say {
    let (count, tab) = match busy {
        Busy { agents: 1.., .. } => (plural(busy.agents, "agent"), "subagents"),
        Busy { scripts: 1.., .. } => (plural(busy.scripts, "script"), "scripts"),
        Busy { shells: 1.., .. } => (plural(busy.shells, "shell"), "shell"),
        _ => return action.map_or(Say::Nothing, |action| Say::Live(vec![(action, true)], None)),
    };
    let clauses = match action {
        Some(action) => vec![(action, true), (count, false)],
        None if busy.agents > 0 => vec![(format!("Waiting for {count}"), true)],
        None => vec![(format!("{count} running"), true)],
    };
    Say::Live(clauses, Some(tab))
}

/// A resting reply's closing line, only when it worked, was interrupted or the rate shows: `Worked 14s · 2 files
/// edited · 1 failed`, `Interrupted · 10s`, `10s · 42.1 tok/s`. A reply of prose alone has none.
fn closing(cx: &Context<'_>, reply: &Reply) -> Vec<(String, Color, bool)> {
    let theme = cx.theme;
    let muted = theme.text.muted;
    let tally = Tally::of(&reply.messages, cx.lookup);
    let last = reply.messages.iter().rev().find_map(|key| cx.assistant(*key));
    let (worked, interrupted) = (tally.worked(), last.is_some_and(interrupted));
    let rate = last
        .filter(|_| cx.tps)
        .and_then(|last| cx.lookup.key(last.id.as_str()))
        .and_then(|key| cx.lookup.position(key))
        .and_then(|position| super::messages::footer::tokens_per_second(cx.lookup.visible, Some(position), cx.legacy));
    if !worked && !interrupted && rate.is_none() {
        return Vec::new();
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
    clauses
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

/// A permission request or question in the session's subtree waits, which the prompt's dock shows.
fn asks(cx: &Context<'_>) -> bool {
    let state = cx.state;
    let asks =
        |id: &SessionID| !state.permissions(id.as_str()).is_empty() || !state.forms(id.as_str(), None).is_empty();
    subtree(state, cx.session).iter().any(asks)
}

/// What the running session does: `Thinking`, `Running command`, `Compacting`.
fn action(cx: &Context<'_>) -> String {
    let messages = cx.lookup.visible;
    let compacting = messages
        .iter()
        .rev()
        .take(8)
        .any(|message| matches!(message, SessionMessageInfo::Compaction(SessionMessageCompaction::Running(_))));
    if compacting {
        return "Compacting".to_owned();
    }
    let last = messages.iter().rev().find_map(|message| match message {
        SessionMessageInfo::Assistant(assistant) => Some(assistant),
        _ => None,
    });
    let Some(last) = last.filter(|last| last.time.completed.is_none()) else { return "Thinking".to_owned() };
    if last.retry.is_some() {
        return "Waiting to retry".to_owned();
    }
    let running = last.content.iter().rev().find_map(|item| match item {
        SessionMessageAssistantContentItem::Tool(tool) if outcome(tool) == Outcome::Running => Some(tool),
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
            _ => return format!("Running {}", cut(&tool.name, 24)),
        },
    };
    label.to_owned()
}

impl Inner {
    /// Shows `say` at once unless the line is live, else once it settled.
    fn want(&self, say: Say) {
        let said = self.said.borrow();
        if *said == say || !matches!(*said, Say::Live(..)) {
            drop(said);
            return self.show(say);
        }
        drop(said);
        let now = errors::now();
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
        let wait = due - errors::now();
        if wait <= 0.0 {
            if let Some(next) = self.next.take() {
                self.show(next.say);
            }
            return;
        }
        if self.timer.get().is_none() {
            let timer = self.app.set_timeout(
                Duration::from_millis(wait as u64 + 1),
                bind!(self.this, |inner, _| {
                    inner.timer.set(None);
                    inner.settle();
                }),
            );
            self.timer.set(Some(timer));
        }
    }

    /// Says `say` now, dropping what it would have said next.
    fn show(&self, say: Say) {
        self.stop();
        self.next.take();
        if *self.said.borrow() != say {
            self.since.set(errors::now());
            *self.said.borrow_mut() = say;
        }
        self.draw();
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
                let clauses = clauses.iter().map(|(text, keep)| (text.clone(), color, *keep)).collect();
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
        match (color, spinner.as_ref()) {
            (Some(color), Some(shown)) => shown.set_color(color),
            (Some(color), None) => {
                let shown = Spinner::new(&self.app).color(color);
                self.slot.add(&shown);
                self.slot.visible(true);
                *spinner = Some(shown);
            }
            (None, _) => {
                if let Some(shown) = spinner.take() {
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
