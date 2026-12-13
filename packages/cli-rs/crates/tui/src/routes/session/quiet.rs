//! Low verbosity's transcript: all the prose, one live line while the newest reply works, and a closing line once it
//! rests, when it did work.
//!
//! A reply is everything shown for one request, up to the next real input, with the continuations its agents and
//! background jobs wake. Its thoughts, calls, agent receipts and per-message footers are hidden. Past replies read as
//! prose with their breaks (errors, interruptions, compactions); only the newest ends in a [`Spec::Reply`] row.
//! `session.details` reveals the hidden work in this view only ([`super::grouping::Settings::revealed`]): each run
//! of it between visible rows is one open activity group, with its reads and instructions open inside and its
//! thoughts folded unless thinking shows. Nothing in the transcript spins but the live line, and that only while the
//! session waits on its background work alone: while it runs, the prompt's scanner says so.

use std::collections::{BTreeSet, HashSet};

use opencode_api::generated::{
    SessionMessageAssistant, SessionMessageAssistantContentItem, SessionMessageAssistantReasoning,
    SessionMessageAssistantTool, SessionMessageAssistantToolState, SessionMessageCompaction, SessionMessageSynthetic,
};
use opencode_store::{MessageKey, SessionStatus};
use opencode_tui_ui::motion::Spinner;
use opencode_tui_ui::tool_info::{SubagentInput, ToolInput, ToolKind, tool_metadata};

use super::grouping::{Group, Kind, instruction_paths, nest};
use super::messages::errors;
use super::messages::list::{Context, Messages, Spec};
use crate::prelude::*;
use crate::subagents::{Busy, cut, subtree, width};

/// The live line's action waits this long before it changes, and holds at least this long; its counts change at once.
const SETTLE: f64 = 250.0;
const HOLD: f64 = 500.0;

/// The row that ends a reply.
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
    /// Where the footer goes: after the reply's last row, before what an aside put after it.
    end: usize,
}

impl Open {
    /// Hidden work, not only footers, is among `hidden`.
    fn worked(&self) -> bool {
        self.hidden.iter().any(|spec| matches!(spec, Spec::Message(_) | Spec::Part { .. }))
    }

    /// Drops the hidden rows before a visible one, or with `reveal` folds their work into one group. The footer goes
    /// after the work they did. A group is `completed` unless the reply still works on it.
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

    /// Ends the reply. Only the `last` one, the session's newest, gets a [`Spec::Reply`] row; a past one keeps its
    /// interruption's or error's own row as its only mark.
    fn close(mut self, out: &mut Vec<Spec>, index: Messages<'_>, live: bool, last: bool, reveal: bool) {
        if !last {
            if reveal {
                self.flush(out, index, true, true);
            }
            return;
        }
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
        if reveal {
            self.flush(out, index, true, !live);
        }
        // Work without an answer (instructions read before the first prompt) has no footer to belong to.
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
            std::mem::take(&mut open).close(&mut out, index, false, false, reveal);
            open.start = match spec {
                Spec::Message(key) => Some(key),
                _ => None,
            };
            out.push(spec);
            open.end = out.len();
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
    open.close(&mut out, index, live && tail, tail, reveal);
    out
}

/// The blank rows above `spec`: one, except that a reply's last row sits under an error footer.
pub fn space(previous: Option<&Spec>, spec: &Spec) -> u16 {
    u16::from(!matches!((previous, spec), (Some(Spec::Footer(_)), Spec::Reply(_))))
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

/// What a reply's work amounts to, as its footer says it.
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

/// A reply's last row: the live line while the session works on it, then its footer on the same row.
pub struct Tail(Rc<Inner>);

struct Inner {
    app: App,
    line: View,
    /// The spinner and the text, which a click opens the session popup from while the line counts background work.
    hit: View,
    /// The spinner's place before the text, there only while the spinner is.
    slot: View,
    spinner: RefCell<Option<Spinner>>,
    text: Text,
    live: RefCell<Option<Live>>,
    /// Redraws the action once it settled.
    settle: Cell<Option<TimerId>>,
    painted: RefCell<Rich>,
    /// The popup's tab a click opens, while the line counts background work.
    tab: Cell<Option<&'static str>>,
    this: Weak<Inner>,
}

struct Live {
    /// What the session does while it runs; `None` while it rests and only its background works.
    action: Option<String>,
    /// The action it says next, once it held for [`SETTLE`], and when it was first seen.
    next: Option<(String, f64)>,
    since: f64,
    /// The background work, which the line counts at once.
    busy: Busy,
    color: Color,
    room: usize,
}

impl Tail {
    pub fn new(cx: &Context<'_>) -> Self {
        let app = cx.app;
        let slot = View::new(app).row().width(2).shrink(0.0).visible(false);
        let text = Text::new(app, "").wrap(WrapMode::None).min_width(0);
        let hit = View::new(app).row().min_width(0).child(&slot).child(&text);
        // The text starts where the prose does.
        let line = View::new(app).row().height(1).shrink(0.0).padding_edge(Edge::Left, 3).child(&hit);
        let inner = Rc::new_cyclic(|this| Inner {
            app: app.clone(),
            line,
            hit,
            slot,
            spinner: RefCell::default(),
            text,
            live: RefCell::default(),
            settle: Cell::new(None),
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

    /// Paints the live line or the closing line; false when there is nothing to say.
    pub fn update(&self, cx: &Context<'_>, reply: &Reply) -> bool {
        let inner = &self.0;
        let muted = cx.theme.text.muted;
        let room = cx.content_width().saturating_sub(4);
        if reply.live {
            let shown = status(cx).is_some_and(|(action, busy)| inner.run(action, busy, muted, room));
            if !shown {
                inner.rest();
                inner.line.visible(false);
            }
            return shown;
        }
        inner.rest();
        let clauses = closing(cx, reply);
        let shown = !clauses.is_empty();
        inner.line.visible(shown);
        inner.paint(join(clauses, muted, room));
        shown
    }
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

/// What the live line says: what the session does while it runs, `None` while it rests, and its background work.
/// Nothing while a permission request or question in its subtree waits, which the prompt's dock shows instead.
fn status(cx: &Context<'_>) -> Option<(Option<String>, Busy)> {
    let state = cx.state;
    let asks =
        |id: &SessionID| !state.permissions(id.as_str()).is_empty() || !state.forms(id.as_str(), None).is_empty();
    if subtree(state, cx.session).iter().any(asks) {
        return None;
    }
    let running = state.status(cx.session) == SessionStatus::Running;
    Some((running.then(|| action(cx)), Busy::read(state, cx.session)))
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
    /// Shows the live line: the action once it settles, the background work at once. False with nothing to say.
    fn run(&self, action: Option<String>, busy: Busy, color: Color, room: usize) -> bool {
        if action.is_none() && !busy.any() {
            return false;
        }
        let now = errors::now();
        self.line.visible(true);
        // The prompt's scanner spins while the session runs; the line spins only while the background work alone does.
        self.spin(action.is_none().then_some(color));
        let mut live = self.live.borrow_mut();
        match live.as_mut() {
            Some(live) => {
                (live.busy, live.color, live.room) = (busy, color, room);
                match action {
                    Some(action) if live.action.is_some() => {
                        if live.action.as_deref() == Some(action.as_str()) {
                            live.next = None;
                        } else if live.next.as_ref().is_none_or(|(next, _)| *next != action) {
                            live.next = Some((action, now));
                        }
                    }
                    // Waking from a rest says what it does at once.
                    action => (live.action, live.next, live.since) = (action, None, now),
                }
            }
            None => *live = Some(Live { action, next: None, since: now, busy, color, room }),
        }
        drop(live);
        self.draw();
        true
    }

    /// Takes the next action once it held long enough, else looks again when it will have, and paints the live line:
    /// `Running command · 9 agents` while the session runs, `Waiting for 2 agents` or `1 script running` while only its
    /// background works.
    fn draw(&self) {
        let now = errors::now();
        let mut slot = self.live.borrow_mut();
        let Some(live) = slot.as_mut() else { return };
        if let Some((next, seen)) = live.next.take() {
            let wait = (seen + SETTLE - now).max(live.since + HOLD - now);
            if wait <= 0.0 {
                (live.action, live.since) = (Some(next), now);
            } else {
                live.next = Some((next, seen));
                if self.settle.get().is_none() {
                    let wait = Duration::from_millis(wait as u64 + 1);
                    let timer = self.app.set_timeout(
                        wait,
                        bind!(self.this, |inner, _| {
                            inner.settle.set(None);
                            inner.draw();
                        }),
                    );
                    self.settle.set(Some(timer));
                }
            }
        }
        let busy = live.busy;
        // The most pressing background work, as the footer's pill names it.
        let (count, tab) = match busy {
            Busy { agents: 1.., .. } => (plural(busy.agents, "agent"), Some("subagents")),
            Busy { scripts: 1.., .. } => (plural(busy.scripts, "script"), Some("scripts")),
            Busy { shells: 1.., .. } => (plural(busy.shells, "shell"), Some("shell")),
            _ => (String::new(), None),
        };
        let clauses = match &live.action {
            Some(action) if tab.is_some() => vec![(action.clone(), live.color, true), (count, live.color, false)],
            Some(action) => vec![(action.clone(), live.color, true)],
            None if busy.agents > 0 => vec![(format!("Waiting for {count}"), live.color, true)],
            None => vec![(format!("{count} running"), live.color, true)],
        };
        // The spinner takes two cells before the text.
        let room = live.room.saturating_sub(if live.action.is_none() { 2 } else { 0 }).max(1);
        let line = join(clauses, live.color, room);
        drop(slot);
        self.point(tab);
        self.paint(line);
    }

    /// The popup's tab a click opens, with the clickable pointer over the line while there is one.
    fn point(&self, tab: Option<&'static str>) {
        if self.tab.replace(tab).is_some() != tab.is_some() {
            self.hit.mouse_pointer(if tab.is_some() { MousePointer::POINTER } else { MousePointer::DEFAULT });
        }
    }

    /// Shows the spinner in `color` before the text, or with `None` takes it and its place away.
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
            (None, Some(_)) => {
                if let Some(shown) = spinner.take() {
                    shown.detach();
                }
                self.slot.visible(false);
            }
            (None, None) => {}
        }
    }

    /// Ends the live line, whose row the closing line takes.
    fn rest(&self) {
        self.stop();
        self.live.take();
        self.point(None);
        self.spin(None);
    }

    fn stop(&self) {
        if let Some(timer) = self.settle.take() {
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
