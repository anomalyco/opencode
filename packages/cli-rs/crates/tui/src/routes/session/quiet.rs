//! Low verbosity's transcript: all the prose, one live line while a reply works, and one footer once it rests.
//!
//! A reply is everything shown for one request, up to the next real input, with the continuations its agents and
//! background jobs wake. Its thoughts, calls, agent receipts and per-message footers are hidden: each run of them
//! between two visible rows is one [`Spec::Hidden`], which draws the blank row that was there anyway, and the run
//! after the last paragraph belongs to the reply's [`Spec::Reply`] row. A visit ([`Visit`], run by
//! [`super::details`]) labels, opens and inspects them in place.

use std::collections::{BTreeSet, HashSet};
use std::ops::Range;
use std::sync::LazyLock;

use opencode_api::generated::{
    SessionMessageAssistant, SessionMessageAssistantContentItem, SessionMessageAssistantReasoning,
    SessionMessageAssistantTool, SessionMessageAssistantToolState, SessionMessageCompaction, SessionMessageSynthetic,
    ShellID, ToolContent,
};
use opencode_store::{MessageKey, SessionStatus};
use opencode_tui_ui::locale::titlecase;
use opencode_tui_ui::motion::Spinner;
use opencode_tui_ui::tool_info::{
    SearchInput, ShellInput, SkillInput, SubagentInput, ToolInput, ToolKind, WebFetchInput, WebSearchInput,
    call_summary, execute_call_summary, execute_calls, tool_display_content, tool_metadata, tool_output_text,
};
use opentui::input::strip_ansi_sequences;
use regex::Regex;

use super::grouping::instruction_paths;
use super::messages::list::{Context, Messages, Part, Spec};
use super::messages::{errors, footer, reasoning};
use super::tools::dispatch::format_path;
use super::tools::patch;
use crate::prelude::*;
use crate::subagents::{Family, cut, width};

/// One hidden item: a part of an assistant message, or a whole message (an agent's report, instructions).
pub type At = (MessageKey, Option<Part>);

/// The rows an inspected call may take under its line; longer ones open in the paged view.
pub const IN_PLACE: usize = 12;
/// How long a server keeps the full copy of an output it cut.
const RETENTION: f64 = 7.0 * 86_400_000.0;
/// The live line waits this long before it changes, and holds what it says at least this long.
const SETTLE: f64 = 250.0;
const HOLD: f64 = 500.0;

static CUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[showing (?:0 lines|lines 1-(\d+)) of (\d+).*?(?:full output saved to ([^\]]+))?\]$")
        .expect("valid regex")
});

/// An [`At`] by message ID, which survives a read that keys the messages again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leaf {
    pub message: String,
    pub part: Option<Part>,
}

/// How deep a visit is. With all activity shown there are no groups, so it goes from `Rows` to `Output`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Depth {
    #[default]
    Rows,
    /// The focused group is open, and the focus moves among its calls.
    Calls,
    /// The focused call shows its input and output under its line.
    Output,
}

/// The transcript's side of a visit, read by the rows as they paint.
#[derive(Default)]
pub struct Visit {
    pub on: Cell<bool>,
    /// Every hidden item is a row of its own.
    pub all: Cell<bool>,
    pub depth: Cell<Depth>,
    pub focus: RefCell<Option<Leaf>>,
    /// The reader opened Details in this run, so the footers stop naming its key.
    pub known: Cell<bool>,
    /// `session.thinking` is set to `hide`, not only left at it: thoughts then keep their text to themselves.
    pub secret: Cell<bool>,
}

impl Visit {
    /// The focused item in the messages shown now.
    pub fn at(&self, index: &Messages<'_>) -> Option<At> {
        let focus = self.focus.borrow();
        let leaf = focus.as_ref().filter(|_| self.on.get())?;
        Some((index.key(&leaf.message)?, leaf.part))
    }
}

/// The row that ends a reply.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    /// The input that started it, else its first loaded message.
    pub start: MessageKey,
    /// Its messages, oldest first.
    pub messages: Vec<MessageKey>,
    /// The hidden work after its last paragraph, which has no blank row of its own.
    pub trailing: Vec<At>,
    /// The session still works on it.
    pub live: bool,
    pub newest: bool,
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
    hidden: Vec<Spec>,
    /// Where the footer goes: after the reply's last row, before what an aside put after it.
    end: usize,
}

impl Open {
    fn at(spec: &Spec) -> Option<At> {
        match spec {
            Spec::Message(key) => Some((*key, None)),
            Spec::Part { message, part } => Some((*message, Some(*part))),
            _ => None,
        }
    }

    /// The hidden work before a visible row: one blank row, or every item with all activity shown.
    fn flush(&mut self, out: &mut Vec<Spec>, all: bool) {
        let hidden = std::mem::take(&mut self.hidden);
        if hidden.is_empty() {
            return;
        }
        if all {
            out.extend(hidden.into_iter().map(|spec| Self::at(&spec).map_or(spec, Spec::Receipt)));
            self.end = out.len();
            return;
        }
        let entries: Vec<At> = hidden.iter().filter_map(Self::at).collect();
        if !entries.is_empty() {
            out.push(Spec::Hidden(entries));
            self.end = out.len();
        }
    }

    fn close(mut self, out: &mut Vec<Spec>, index: Messages<'_>, all: bool, live: bool, newest: bool) {
        if all && !live && matches!(self.hidden.last(), Some(Spec::Footer(_))) {
            // The reply's own footer says it.
            self.hidden.pop();
        }
        // The footer says an interruption that ended the reply; one its agents went on after keeps its row.
        if !live
            && self.hidden.is_empty()
            && self.end == out.len()
            && let Some(Spec::Footer(key)) = out.last()
            && index.assistant(*key).is_some_and(interrupted)
        {
            out.pop();
            // What it cut short is again the work after the last paragraph.
            if let Some(Spec::Hidden(entries)) = out.pop_if(|spec| matches!(spec, Spec::Hidden(_))) {
                self.hidden = entries
                    .into_iter()
                    .map(|(message, part)| part.map_or(Spec::Message(message), |part| Spec::Part { message, part }))
                    .collect();
            }
            self.end = out.len();
        }
        let answered = live || self.messages.iter().any(|key| index.assistant(*key).is_some());
        // Work without an answer (instructions read before the first prompt) has no footer to belong to.
        let trailing = match all || !answered {
            true => Vec::new(),
            false => self.hidden.iter().filter_map(Self::at).collect(),
        };
        if all || !answered {
            self.flush(out, all);
        }
        let Some(start) = self.start.or(self.messages.first().copied()).filter(|_| answered) else { return };
        let end = if live || !trailing.is_empty() { out.len() } else { self.end };
        let reply = Reply { start, messages: self.messages, trailing, live, newest };
        out.insert(end.min(out.len()), Spec::Reply(reply));
    }
}

/// The quiet rows of `rows`, or with `all` every hidden item in its place. `blocked` are the calls waiting on a
/// permission request, which show; `live` says the session still works on the newest reply.
pub fn project(rows: Vec<Spec>, index: Messages<'_>, blocked: &HashSet<&str>, all: bool, live: bool) -> Vec<Spec> {
    let mut out = Vec::with_capacity(rows.len());
    let mut open = Open::default();
    for spec in rows {
        let role = role(&spec, index, blocked);
        if matches!(role, Role::Input) {
            std::mem::take(&mut open).close(&mut out, index, all, false, false);
            open.start = Open::at(&spec).map(|(key, _)| key);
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
                open.flush(&mut out, all);
                out.push(spec);
                open.end = out.len();
            }
            Role::Aside | Role::Input => {
                open.flush(&mut out, all);
                out.push(spec);
            }
        }
    }
    open.close(&mut out, index, all, live, true);
    out
}

/// The blank rows above `spec`. Hidden work draws the blank row before what follows it, a reply's last row sits under
/// its last paragraph, and the rows all activity adds stand together.
pub fn space(previous: Option<&Spec>, spec: &Spec) -> u16 {
    match (previous, spec) {
        (_, Spec::Hidden(_)) | (Some(Spec::Hidden(_)), _) => 0,
        (Some(Spec::Part { part: Part::Text(_), .. } | Spec::Footer(_) | Spec::Receipt(_)), Spec::Reply(_)) => 0,
        (Some(Spec::Receipt(_)), Spec::Receipt(_) | Spec::Footer(_)) => 0,
        _ => 1,
    }
}

/// How a call ended, as its row marks it.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Running,
    Done,
    /// What went wrong, and the same for a narrow row.
    Failed(String, String),
    /// The user declined or stopped it, which is no failure.
    Stopped(&'static str),
}

pub fn outcome(tool: &SessionMessageAssistantTool) -> Outcome {
    let failed = |long: &str, short: &str| Outcome::Failed(long.to_owned(), short.to_owned());
    let metadata = tool_metadata(&tool.state);
    match &tool.state {
        SessionMessageAssistantToolState::Streaming(_) | SessionMessageAssistantToolState::Running(_) => {
            Outcome::Running
        }
        SessionMessageAssistantToolState::Error(state) => {
            let message = state.error.message.as_str();
            let declined = ["QuestionRejectedError", "rejected permission", "specified a rule", "user dismissed"];
            if declined.iter().any(|needle| message.contains(needle)) {
                return Outcome::Stopped("declined");
            }
            let stopped = metadata.get("interrupted") == Some(&Value::Bool(true))
                || state.error.r#type == "aborted"
                || message.contains("interrupted");
            if stopped { Outcome::Stopped("stopped") } else { failed("failed", "") }
        }
        _ => match metadata.get("exit").and_then(Value::as_f64) {
            _ if metadata.get("timeout") == Some(&Value::Bool(true)) => failed("timed out", "time"),
            Some(code) if code != 0.0 => Outcome::Failed(format!("exit {code}"), format!("{code}")),
            _ if metadata.get("error") == Some(&Value::Bool(true)) => failed("failed", ""),
            _ => Outcome::Done,
        },
    }
}

/// What a run of work amounts to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tally {
    files: BTreeSet<String>,
    commands: usize,
    reads: usize,
    searches: usize,
    fetches: usize,
    scripts: usize,
    tools: usize,
    thoughts: usize,
    instructions: usize,
    /// The child sessions its calls started, and those that reported.
    launched: BTreeSet<String>,
    reported: BTreeSet<String>,
    /// Agents a script started without naming their sessions.
    unnamed: usize,
    jobs: usize,
    pub failed: usize,
    pub calls: usize,
}

impl Tally {
    pub fn of(entries: &[At], index: Messages<'_>) -> Self {
        let mut tally = Self::default();
        entries.iter().for_each(|at| tally.add(*at, index));
        tally
    }

    /// A whole reply's.
    fn whole(messages: &[MessageKey], index: Messages<'_>) -> Self {
        let mut tally = Self::default();
        for key in messages {
            match index.get(*key) {
                Some(SessionMessageInfo::Assistant(assistant)) => {
                    assistant.content.iter().for_each(|item| tally.item(item));
                }
                _ => tally.add((*key, None), index),
            }
        }
        tally
    }

    fn add(&mut self, (message, part): At, index: Messages<'_>) {
        match (index.get(message), part) {
            (Some(SessionMessageInfo::Assistant(assistant)), Some(part)) => {
                if let Some(item) = part.resolve(assistant) {
                    self.item(item);
                }
            }
            (Some(SessionMessageInfo::System(_)), None) => self.instructions += 1,
            (Some(info @ SessionMessageInfo::Synthetic(synthetic)), None) => {
                let files = instruction_paths(Some(info)).len();
                self.instructions += files;
                if files > 0 {
                    return;
                }
                self.failed += usize::from(meta(synthetic, "state") == Some("error"));
                match meta(synthetic, "childID") {
                    Some(child) => drop(self.reported.insert(child.to_owned())),
                    None => self.jobs += 1,
                }
            }
            _ => {}
        }
    }

    fn item(&mut self, item: &SessionMessageAssistantContentItem) {
        match item {
            SessionMessageAssistantContentItem::Reasoning(part) => self.thoughts += usize::from(thinks(part)),
            SessionMessageAssistantContentItem::Tool(tool) => self.tool(tool),
            _ => {}
        }
    }

    fn tool(&mut self, tool: &SessionMessageAssistantTool) {
        let kind = ToolKind::of_ignore_ascii_case(&tool.name);
        if kind == ToolKind::Question {
            return;
        }
        self.calls += 1;
        self.failed += usize::from(matches!(outcome(tool), Outcome::Failed(..)));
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
        self.scripts += usize::from(calls.is_empty());
        self.paths(metadata.get("files"));
    }

    fn count(&mut self, kind: ToolKind, input: ToolInput<'_>, files: Option<&Value>, child: Option<&str>) {
        match kind {
            ToolKind::Shell => self.commands += 1,
            ToolKind::Read | ToolKind::List => self.reads += 1,
            ToolKind::Glob | ToolKind::Grep | ToolKind::WebSearch => self.searches += 1,
            ToolKind::WebFetch => self.fetches += 1,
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
            ToolKind::Execute => self.scripts += 1,
            _ => self.tools += 1,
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

    fn hides(&self) -> bool {
        self.calls + self.thoughts + self.agents() + self.jobs + self.instructions > 0
    }

    /// What it did, the most telling first: `Edited 2 files`, `9 commands, 27 reads`. The failures are apart.
    fn label(&self) -> Vec<String> {
        let mut clauses = Vec::new();
        if !self.files.is_empty() {
            clauses.push(format!("Edited {}", plural(self.files.len(), "file")));
        }
        let counts = [
            (self.commands, "command"),
            (self.reads, "read"),
            (self.searches, "search"),
            (self.fetches, "fetch"),
            (self.scripts, "script"),
            (self.tools, "tool"),
            (self.thoughts, "thought"),
            (self.instructions, "instruction"),
        ];
        let counts: Vec<String> =
            counts.iter().filter(|(count, _)| *count > 0).map(|(count, noun)| plural(*count, noun)).collect();
        if !counts.is_empty() {
            clauses.push(counts.join(", "));
        }
        let launched = self.launched.len() + self.unnamed;
        if launched > 0 {
            clauses.push(format!("Launched {}", plural(launched, "agent")));
        }
        if !self.reported.is_empty() {
            clauses.push(format!("{} reported", plural(self.reported.len(), "agent")));
        }
        if self.jobs > 0 {
            clauses.push(format!("{} finished", plural(self.jobs, "job")));
        }
        clauses
    }
}

fn plural(count: usize, noun: &str) -> String {
    match (count, noun) {
        (1, _) => format!("1 {noun}"),
        (_, "search" | "fetch") => format!("{count} {noun}es"),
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

/// One hidden item as a row shows it.
pub struct Item {
    pub kind: String,
    pub text: String,
    changes: Option<(f64, f64)>,
    pub outcome: Outcome,
}

/// One line of `text`, its white space collapsed. Only the start of a long one is read.
fn line(text: &str) -> String {
    let head: String = text.chars().take(600).collect();
    head.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn item(cx: &Context<'_>, (message, part): At) -> Option<Item> {
    let plain = |kind: &str, text: String| Item { kind: kind.to_owned(), text, changes: None, outcome: Outcome::Done };
    match (cx.message(message)?, part) {
        (SessionMessageInfo::Assistant(assistant), Some(part)) => match part.resolve(assistant)? {
            SessionMessageAssistantContentItem::Reasoning(part) => {
                let time = part.time.as_ref();
                let end = time.and_then(|time| time.completed).or(assistant.time.completed);
                let took = time.zip(end).map(|(time, end)| clock(end - time.created));
                let text = if cx.groups.visit.secret.get() {
                    "hidden by your thinking setting".to_owned()
                } else {
                    let content = reasoning::content(part);
                    reasoning::summary(&content).unwrap_or_else(|| line(&content))
                };
                let outcome = if end.is_some() { Outcome::Done } else { Outcome::Running };
                Some(Item { outcome, ..plain("thought", took.map_or(text.clone(), |took| format!("{took}  {text}"))) })
            }
            SessionMessageAssistantContentItem::Tool(tool) if cx.claims.find(&tool.name).is_some() => {
                // What the call did is its plugin's to show.
                Some(Item { outcome: outcome(tool), ..plain("plugin", tool.name.clone()) })
            }
            SessionMessageAssistantContentItem::Tool(tool) => {
                let metadata = tool_metadata(&tool.state);
                let (kind, text) = describe(cx, &tool.name, ToolInput::of(&tool.state), &metadata);
                let changes = match ToolKind::of_ignore_ascii_case(&tool.name) {
                    ToolKind::Edit | ToolKind::Write | ToolKind::Patch | ToolKind::Execute => {
                        let files = patch::parse_script_changes(metadata.get("files"));
                        let sum = files.iter().fold((0.0, 0.0), |sum, file| {
                            (sum.0 + file.additions.unwrap_or(0.0), sum.1 + file.deletions.unwrap_or(0.0))
                        });
                        (sum != (0.0, 0.0)).then_some(sum)
                    }
                    _ => None,
                };
                Some(Item { kind, text, changes, outcome: outcome(tool) })
            }
            _ => None,
        },
        (SessionMessageInfo::System(system), None) => {
            let text = system.description.clone().unwrap_or_else(|| "Instructions updated".to_owned());
            Some(plain("context", text))
        }
        (info @ SessionMessageInfo::Synthetic(synthetic), None) => {
            let paths = instruction_paths(Some(info));
            if !paths.is_empty() {
                let paths: Vec<String> = paths.iter().map(|path| format_path(cx, Some(path))).collect();
                return Some(plain("context", paths.join(", ")));
            }
            let text = line(synthetic.description.as_deref().unwrap_or_default());
            let text = match meta(synthetic, "agent") {
                Some(agent) => format!("{}: {text}", titlecase(agent)),
                None => text,
            };
            let outcome = match meta(synthetic, "state") {
                Some("error") => Outcome::Failed("failed".to_owned(), String::new()),
                Some("cancelled" | "interrupted") => Outcome::Stopped("stopped"),
                _ => Outcome::Done,
            };
            Some(Item { outcome, ..plain("report", text) })
        }
        _ => None,
    }
}

/// A call's kind and its one telling argument.
fn describe(
    cx: &Context<'_>,
    name: &str,
    input: ToolInput<'_>,
    metadata: &indexmap::IndexMap<String, Value>,
) -> (String, String) {
    let path = || input.any_path().map(|path| format_path(cx, Some(path))).unwrap_or_default();
    let kind = ToolKind::of_ignore_ascii_case(name);
    let (label, text) = match kind {
        ToolKind::Shell => ("command", line(ShellInput(input).command().text())),
        ToolKind::Read => {
            let from = input.get("offset").value().and_then(Value::as_f64).filter(|from| *from > 1.0);
            ("read", from.map_or_else(path, |from| format!("{}:{from}", path())))
        }
        ToolKind::List => ("list", path()),
        ToolKind::Glob | ToolKind::Grep => {
            let pattern = line(SearchInput(input).pattern().text());
            let within = path();
            ("search", if within.is_empty() { pattern } else { format!("{pattern} in {within}") })
        }
        ToolKind::WebFetch => ("fetch", line(WebFetchInput(input).url().text())),
        ToolKind::WebSearch => ("search", line(WebSearchInput(input).query().text())),
        ToolKind::Edit | ToolKind::Write | ToolKind::Patch => {
            let files = patch::parse_files(metadata.get("files"));
            let text = match files.as_slice() {
                [] => path(),
                [file] => format_path(cx, Some(file.relative_path)),
                [file, rest @ ..] => format!("{} and {} more", format_path(cx, Some(file.relative_path)), rest.len()),
            };
            (if kind == ToolKind::Write { "write" } else { "edit" }, text)
        }
        ToolKind::Subagent => {
            let input = SubagentInput(input);
            let agent = input.agent().str().or(input.subagent_type().str()).unwrap_or("general");
            ("agent", format!("{}: {}", titlecase(agent), line(input.description().text())))
        }
        ToolKind::Execute => {
            let calls = execute_calls(metadata.get("toolCalls").unwrap_or(&Value::Null));
            let text = match calls.as_slice() {
                [] => input.get("code").text().lines().map(line).find(|line| !line.is_empty()).unwrap_or_default(),
                [call] => line(&execute_call_summary(call)),
                calls => {
                    let mut names: Vec<(&str, usize)> = Vec::new();
                    for call in calls {
                        match names.iter_mut().find(|(name, _)| *name == call.tool) {
                            Some((_, count)) => *count += 1,
                            None => names.push((&call.tool, 1)),
                        }
                    }
                    let names: Vec<String> = names
                        .iter()
                        .map(|(name, count)| if *count == 1 { (*name).to_owned() } else { format!("{name} ×{count}") })
                        .collect();
                    names.join(", ")
                }
            };
            ("code", text)
        }
        ToolKind::Skill => ("skill", SkillInput(input).id().text().to_owned()),
        ToolKind::Todo => ("todos", plural(input.get("todos").array().len(), "item")),
        _ => ("tool", line(&call_summary(name, input.iter()))),
    };
    (label.to_owned(), text)
}

/// What a line of an inspected call is, for its color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Base,
    Muted,
    Error,
    Added,
    Removed,
}

impl Tone {
    pub fn color(self, theme: &Theme) -> Color {
        match self {
            Self::Base => theme.text.base,
            Self::Muted => theme.text.muted,
            Self::Error => theme.text.feedback.error.base,
            Self::Added => theme.diff.text.added,
            Self::Removed => theme.diff.text.removed,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub tone: Tone,
    pub text: String,
}

/// A call's full input and output, as far as this client has them.
#[derive(Default)]
pub struct Doc {
    pub input: Vec<Line>,
    /// The row already says the whole input.
    pub plain: bool,
    /// The files it changed as diff lines, and as patches by path.
    pub changes: Vec<Line>,
    pub patches: Vec<(String, String)>,
    pub output: Vec<Line>,
    /// What of the output is not here, and why.
    pub note: Option<String>,
    /// The output is the server's to read, page by page.
    pub shell: Option<ShellRead>,
    /// A plugin draws the call, and only what it provides shows.
    pub claimed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellRead {
    pub id: ShellID,
    pub directory: Option<String>,
    /// The server still lists it.
    pub running: bool,
}

/// `text` as lines, without escape sequences, tabs as spaces.
pub fn lines(text: &str, tone: Tone) -> Vec<Line> {
    let text = strip_ansi_sequences(text).replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ");
    text.trim_end().trim_start_matches('\n').split('\n').map(|text| Line { tone, text: text.to_owned() }).collect()
}

/// `lines` cut to rows of `width` cells, so a row index is a place on screen.
pub fn wrap(lines: &[Line], width: usize) -> Vec<Line> {
    let width = width.max(1);
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let (mut row, mut used) = (String::new(), 0);
        for character in line.text.chars() {
            let next = unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
            if used + next > width {
                out.push(Line { tone: line.tone, text: std::mem::take(&mut row) });
                used = 0;
            }
            used += next;
            row.push(character);
        }
        out.push(Line { tone: line.tone, text: row });
    }
    out
}

pub fn doc(cx: &Context<'_>, (message, part): At) -> Option<Doc> {
    match (cx.message(message)?, part) {
        (SessionMessageInfo::Assistant(assistant), Some(part)) => match part.resolve(assistant)? {
            SessionMessageAssistantContentItem::Reasoning(part) => {
                let hidden = cx.groups.visit.secret.get();
                let output = match hidden {
                    true => Vec::new(),
                    false => lines(&reasoning::content(part), Tone::Base),
                };
                let note = hidden.then(|| "Reasoning stays hidden while session.thinking is hide.".to_owned());
                Some(Doc { output, note, ..Doc::default() })
            }
            SessionMessageAssistantContentItem::Tool(tool) => Some(call(cx, tool)),
            _ => None,
        },
        (SessionMessageInfo::System(system), None) => {
            Some(Doc { output: lines(&system.text, Tone::Base), ..Doc::default() })
        }
        (SessionMessageInfo::Synthetic(synthetic), None) => {
            // The report without the tag the server wraps it in for the model.
            let text = synthetic.text.trim();
            let inner = text
                .strip_prefix("<background-result")
                .and_then(|rest| rest.split_once(">\n"))
                .and_then(|(_, rest)| rest.rsplit_once("</background-result>"))
                .map_or(text, |(body, _)| body);
            Some(Doc { output: lines(inner, Tone::Base), ..Doc::default() })
        }
        _ => None,
    }
}

fn call(cx: &Context<'_>, tool: &SessionMessageAssistantTool) -> Doc {
    if cx.claims.find(&tool.name).is_some() {
        return Doc { claimed: true, ..Doc::default() };
    }
    let mut doc = Doc::default();
    let input = ToolInput::of(&tool.state);
    let metadata = tool_metadata(&tool.state);
    let kind = ToolKind::of_ignore_ascii_case(&tool.name);
    let muted = |text: String| Line { tone: Tone::Muted, text };
    let files = patch::parse_script_changes(metadata.get("files"));
    for file in files.iter().filter(|file| file.patch.contains("@@")) {
        doc.patches.push((file.relative_path.to_owned(), file.patch.to_owned()));
        if files.len() > 1 {
            doc.changes.push(muted(format_path(cx, Some(file.relative_path))));
        }
        let body = file.patch.split('\n').skip_while(|line| !line.starts_with("@@"));
        for line in body.filter(|line| !line.starts_with("@@") && !line.starts_with('\\') && !line.is_empty()) {
            let tone = match line.as_bytes()[0] {
                b'+' => Tone::Added,
                b'-' => Tone::Removed,
                _ => Tone::Muted,
            };
            doc.changes.extend(lines(line, tone));
        }
    }
    match kind {
        ToolKind::Shell => {
            let command = ShellInput(input).command().text();
            doc.input = lines(&format!("$ {command}"), Tone::Muted);
            if let Some(directory) = ShellInput(input).workdir().non_empty() {
                doc.input.push(muted(format!("in {}", format_path(cx, Some(directory)))));
            }
            doc.plain = doc.input.len() == 1;
        }
        ToolKind::Execute => {
            doc.input = lines(input.get("code").text(), Tone::Muted);
            for call in execute_calls(metadata.get("toolCalls").unwrap_or(&Value::Null)) {
                let failed = call.status == opencode_tui_ui::tool_info::ExecuteStatus::Error;
                let tone = if failed { Tone::Error } else { Tone::Muted };
                let mark = if failed { "✗" } else { "›" };
                doc.input.push(Line { tone, text: format!("{mark} {}", line(&execute_call_summary(&call))) });
            }
        }
        ToolKind::Edit | ToolKind::Write | ToolKind::Patch if !doc.changes.is_empty() => doc.plain = true,
        _ => {
            let mut keys = 0;
            for (key, value) in input.iter() {
                keys += 1;
                let text = match value {
                    Value::String(text) => text.clone(),
                    value => serde_json::to_string_pretty(value).unwrap_or_default(),
                };
                let (tone, separator) = match key.as_str() {
                    "content" | "newString" => (Tone::Added, "\n"),
                    "oldString" => (Tone::Removed, "\n"),
                    _ if text.contains('\n') => (Tone::Muted, "\n"),
                    _ => (Tone::Muted, " "),
                };
                if separator == " " {
                    doc.input.push(muted(format!("{key}: {text}")));
                    continue;
                }
                doc.input.push(muted(format!("{key}:")));
                doc.input.extend(lines(&text, tone));
            }
            doc.plain = keys <= 1 && doc.input.len() <= 1;
        }
    }
    if let SessionMessageAssistantToolState::Streaming(state) = &tool.state {
        doc.input = lines(&state.input, Tone::Muted);
        doc.plain = false;
    }
    if outcome(tool) == Outcome::Running {
        doc.note = Some("Still running".to_owned());
    }
    // A stopped command's error holds its output; one still running, or left running, has it on the server.
    let stopped = matches!(tool.state, SessionMessageAssistantToolState::Error(_));
    let shell = metadata.get("shellID").and_then(Value::as_str).filter(|_| kind == ToolKind::Shell && !stopped);
    if let Some(id) = shell {
        let id = ShellID(id.to_owned());
        let listed = cx.state.shell(&id);
        doc.shell = Some(ShellRead {
            directory: listed.map(|shell| shell.location.directory.clone()).or_else(|| cx.directory.map(str::to_owned)),
            running: listed.is_some(),
            id,
        });
        return doc;
    }
    let content = tool_display_content(&tool.state);
    output(&mut doc, tool, kind, &content);
    if let SessionMessageAssistantToolState::Error(state) = &tool.state {
        doc.output.extend(lines(&state.error.message, Tone::Error));
    }
    // The server cut the output and kept the whole for a while; a tool that cuts its own says so without a copy.
    let saved = metadata.get("outputPath").is_some();
    let expired = tool.time.completed.is_some_and(|at| errors::now() - at > RETENTION);
    doc.note = match doc.note.take() {
        _ if saved && expired => Some("The rest of the output is gone: its saved copy expired.".to_owned()),
        None if saved => Some("More output in the saved copy, which this client can't read yet.".to_owned()),
        None if metadata.get("truncated") == Some(&Value::Bool(true)) => {
            Some("The call returned only part of it.".to_owned())
        }
        note => note,
    };
    doc
}

fn output(doc: &mut Doc, tool: &SessionMessageAssistantTool, kind: ToolKind, content: &[ToolContent]) {
    if kind == ToolKind::Read {
        let text = tool_output_text(&tool.name, content);
        if !text.trim().is_empty() {
            doc.output = lines(&text, Tone::Base);
        }
        return;
    }
    for (index, item) in content.iter().enumerate() {
        match item {
            ToolContent::Text(text) if text.text.trim().is_empty() => {}
            ToolContent::Text(text) => {
                if let Some(found) = CUT.captures(text.text.trim()) {
                    let number = |group: usize| found.get(group).and_then(|part| part.as_str().parse::<u64>().ok());
                    let rest = number(2).unwrap_or(0).saturating_sub(number(1).unwrap_or(0));
                    doc.note = Some(match (rest, found.get(3)) {
                        (0, _) => "The last line continues in the saved copy.".to_owned(),
                        (rest, Some(_)) => format!("{} more lines in the saved copy", footer::locale(rest as f64)),
                        (rest, None) => format!("{} more lines, which were not saved", footer::locale(rest as f64)),
                    });
                    continue;
                }
                // A command's output comes first, then what the server says about it.
                let tone = if kind == ToolKind::Shell && index > 0 { Tone::Muted } else { Tone::Base };
                doc.output.extend(lines(&text.text, tone));
            }
            ToolContent::File(file) => {
                let name = file.name.as_ref().and_then(Option::as_deref).unwrap_or("attachment");
                doc.output.push(Line { tone: Tone::Muted, text: format!("[{name}]") });
            }
            ToolContent::Unknown(_) => {}
        }
    }
}

impl Doc {
    /// The rows to show under the call's line, `width` cells wide; `None` when it belongs in the paged view.
    pub fn in_place(&self, width: usize, fits: bool) -> Option<Vec<Line>> {
        if self.claimed || self.shell.is_some() {
            return None;
        }
        let mut all = Vec::new();
        if !(self.plain && fits) {
            all.extend(self.input.iter().cloned());
        }
        all.extend(self.changes.iter().cloned());
        all.extend(self.output.iter().cloned());
        // Wrapping more than a few rows past the limit tells nothing more.
        if all.len() > IN_PLACE {
            return None;
        }
        all.extend(self.note.iter().map(|note| Line { tone: Tone::Muted, text: note.clone() }));
        if all.is_empty() {
            all.push(Line { tone: Tone::Muted, text: "(no output)".to_owned() });
        }
        let rows = wrap(&all, width);
        (rows.len() <= IN_PLACE).then_some(rows)
    }

    /// The whole text, for the clipboard.
    pub fn text(&self) -> String {
        let all = self.input.iter().chain(&self.changes).chain(&self.output);
        all.map(|line| line.text.as_str()).collect::<Vec<_>>().join("\n")
    }
}

/// Styled runs of one row.
pub type Rich = Vec<(String, Color)>;

fn cells(rich: &Rich) -> usize {
    rich.iter().map(|(text, _)| width(text)).sum()
}

pub fn spans(rich: &Rich) -> Vec<Span<'static>> {
    rich.iter().map(|(text, color)| Span::styled(text.clone(), Style::new().fg(*color))).collect()
}

/// `clauses` joined by ` · ` in `room` cells. Those that do not fit go, the last first, except the ones to `keep`.
pub fn join(clauses: Vec<(String, Color, bool)>, separator: Color, room: usize) -> Rich {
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

/// What a group did, in `room` cells. The failures stay when the rest has to go.
fn label(tally: &Tally, theme: &Theme, color: Color, room: usize) -> Rich {
    let mut clauses: Vec<_> = tally.label().into_iter().map(|clause| (clause, color, false)).collect();
    if let Some(first) = clauses.first_mut() {
        first.2 = true;
    }
    if tally.failed > 0 {
        clauses.push((format!("{} failed", tally.failed), theme.text.feedback.error.base, true));
    }
    join(clauses, theme.text.muted, room)
}

/// The calls an open group shows around `current`, and how many are before and after them. Their number and the two
/// markers add up to the same height wherever the focus is.
fn window(count: usize, current: usize, cap: usize) -> Range<usize> {
    if count <= cap + 2 {
        return 0..count;
    }
    let start = current.saturating_sub(cap / 2);
    if start <= 1 {
        return 0..cap + 1;
    }
    if start + cap + 1 >= count {
        return count - cap - 1..count;
    }
    start..start + cap
}

struct CallLine<'a> {
    item: &'a Item,
    number: Option<(usize, usize)>,
    focused: bool,
    width: usize,
}

impl CallLine<'_> {
    /// The cells before the call's argument.
    fn indent(number: Option<(usize, usize)>) -> usize {
        3 + number.map_or(0, |(_, digits)| digits + 1)
    }

    /// The row, and whether its argument is whole.
    fn paint(&self, theme: &Theme) -> (Rich, bool) {
        let (base, muted) = (theme.text.base, theme.text.muted);
        let ink = if self.focused { base } else { muted };
        let mut out = vec![if self.focused {
            ("▌  ".to_owned(), theme.text.formfield.selected)
        } else {
            ("   ".to_owned(), muted)
        }];
        if let Some((number, digits)) = self.number {
            out.push((format!("{number:>digits$} "), ink));
        }
        let kind = cut(&self.item.kind, 8);
        out.push((format!("{kind:<9}"), muted));
        let narrow = self.width < 48;
        let mut after = Rich::new();
        if let Some((additions, deletions)) = self.item.changes.filter(|_| !narrow) {
            after.push((format!("  +{additions}"), theme.diff.text.added));
            after.push((format!(" −{deletions}"), theme.diff.text.removed));
        }
        match &self.item.outcome {
            Outcome::Failed(long, short) => {
                let mark = format!(" ✗ {}", if narrow { short } else { long });
                after.push((format!(" {}", mark.trim_end()), theme.text.feedback.error.base));
            }
            Outcome::Stopped(how) => after.push((format!("  ■ {how}"), theme.text.feedback.warning.base)),
            Outcome::Running => after.push(("  running".to_owned(), muted)),
            Outcome::Done => {}
        }
        let room = self.width.saturating_sub(cells(&out) + cells(&after) + 1);
        let whole = width(&self.item.text) <= room;
        out.push((cut(&self.item.text, room), ink));
        out.extend(after);
        (out, whole)
    }
}

/// What a [`Fold`] shows: one row of label, then the rows of an open group or an inspected call.
#[derive(Clone, Default, PartialEq)]
struct Shown {
    label: Rich,
    /// Beside the first line of the paragraph below.
    mark: Option<(String, Color)>,
    rows: Vec<Rich>,
    /// The focused call and what it shows, among `rows`.
    current: Range<usize>,
    /// One item's row, which stands alone; a group's label goes with the paragraph after it.
    item: bool,
}

/// Hidden work in its place. At rest it is the blank row above a paragraph; a visit writes the group's label there,
/// and opens it below. With all activity shown it is one item's row.
pub struct Fold {
    root: View,
    label: Text,
    mark: Text,
    rows: Text,
    shown: RefCell<Option<Shown>>,
}

impl Fold {
    pub fn new(cx: &Context<'_>) -> Self {
        let label = Text::new(cx.app, " ").wrap(WrapMode::None).height(1).shrink(0.0);
        let rows = Text::new(cx.app, "").wrap(WrapMode::None).shrink(0.0).visible(false);
        let mark = Text::new(cx.app, "")
            .wrap(WrapMode::None)
            .absolute()
            .position(Edge::Top, 1)
            .position(Edge::Left, 1)
            .z_index(1)
            .visible(false);
        let root = View::new(cx.app).column().shrink(0.0).child(&label).child(&rows).child(&mark);
        Self { root, label, mark, rows, shown: RefCell::default() }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    /// The rows of its label and what is open below it, and the focused call's, from its top.
    pub fn region(&self) -> (Range<f64>, Range<f64>) {
        let shown = self.shown.borrow();
        let Some(shown) = shown.as_ref().filter(|shown| !shown.rows.is_empty()) else {
            let alone = shown.as_ref().is_some_and(|shown| shown.item);
            return (0.0..if alone { 1.0 } else { 3.0 }, 0.0..1.0);
        };
        let end = 1.0 + shown.rows.len() as f64;
        (0.0..end, 1.0 + shown.current.start as f64..1.0 + shown.current.end as f64)
    }

    /// The hidden run `entries`.
    pub fn update(&self, cx: &Context<'_>, entries: &[At]) {
        self.paint(group(cx, entries).unwrap_or_default());
    }

    /// One item, with all activity shown.
    pub fn update_item(&self, cx: &Context<'_>, at: At) {
        let visit = &cx.groups.visit;
        let focused = visit.at(&cx.lookup) == Some(at);
        let Some(item) = item(cx, at) else { return self.paint(Shown::default()) };
        let cells = cx.content_width();
        let (label, whole) = CallLine { item: &item, number: None, focused, width: cells }.paint(cx.theme);
        let mut rows = Vec::new();
        if focused && visit.depth.get() == Depth::Output {
            rows = inspected(cx, at, CallLine::indent(None), whole);
        }
        self.paint(Shown { label, mark: None, current: 0..rows.len(), rows, item: true });
    }

    fn paint(&self, shown: Shown) {
        if self.shown.borrow().as_ref() == Some(&shown) {
            return;
        }
        match shown.label.is_empty() {
            true => self.label.set_text(" "),
            false => self.label.set_text(spans(&shown.label)),
        };
        self.mark.visible(shown.mark.is_some());
        if let Some((mark, color)) = &shown.mark {
            self.mark.fg(*color).set_text(mark.as_str());
        }
        self.rows.visible(!shown.rows.is_empty());
        let mut all = Vec::new();
        for (index, row) in shown.rows.iter().enumerate() {
            if index > 0 {
                all.push(Span::raw("\n"));
            }
            all.extend(spans(row));
        }
        self.rows.set_text(all);
        *self.shown.borrow_mut() = Some(shown);
    }
}

/// The rows of the inspected call `at`, `indent` cells in. Nothing when it no longer fits: the paged view has it.
fn inspected(cx: &Context<'_>, at: At, indent: usize, whole: bool) -> Vec<Rich> {
    let room = cx.content_width().saturating_sub(indent + 1);
    let rows = doc(cx, at).and_then(|doc| doc.in_place(room, whole));
    let rows = rows.unwrap_or_else(|| vec![Line { tone: Tone::Muted, text: "enter opens the full output".to_owned() }]);
    let pad = " ".repeat(indent);
    rows.into_iter()
        .map(|line| vec![(pad.clone(), cx.theme.text.muted), (line.text, line.tone.color(cx.theme))])
        .collect()
}

/// Whether the call's input and output fit under its line.
pub fn fits_in_place(cx: &Context<'_>, at: At, entries: usize) -> bool {
    let all = cx.groups.visit.all.get();
    let number = (!all).then(|| (1, digits(entries)));
    let Some(item) = item(cx, at) else { return false };
    let cells = cx.content_width();
    let whole = CallLine { item: &item, number, focused: true, width: cells }.paint(cx.theme).1;
    let room = cells.saturating_sub(CallLine::indent(number) + 1);
    doc(cx, at).is_some_and(|doc| doc.in_place(room, whole).is_some())
}

/// The item's row as the head of its paged view, numbered in its group of `count`.
pub fn headline(cx: &Context<'_>, at: At, number: Option<(usize, usize)>) -> Rich {
    let number = number.map(|(number, count)| (number, digits(count)));
    let Some(item) = item(cx, at) else { return Rich::new() };
    CallLine { item: &item, number, focused: true, width: cx.content_width() }.paint(cx.theme).0
}

fn digits(count: usize) -> usize {
    count.to_string().len().max(2)
}

/// The hidden run `entries` during a visit; `None` at rest, when it is a blank row.
fn group(cx: &Context<'_>, entries: &[At]) -> Option<Shown> {
    let visit = &cx.groups.visit;
    if !visit.on.get() {
        return None;
    }
    let (theme, cells) = (cx.theme, cx.content_width());
    let tally = Tally::of(entries, cx.lookup);
    let current = visit.at(&cx.lookup).and_then(|at| entries.iter().position(|entry| *entry == at));
    let Some(current) = current else {
        let mark = match tally.failed {
            0 => ("·".to_owned(), theme.text.muted),
            _ => ("!".to_owned(), theme.text.feedback.error.base),
        };
        return Some(Shown { mark: Some(mark), ..Shown::default() });
    };
    let depth = visit.depth.get();
    if depth == Depth::Rows {
        let mut line = vec![("▌".to_owned(), theme.text.formfield.selected), ("▸ ".to_owned(), theme.text.base)];
        line.extend(label(&tally, theme, theme.text.base, cells.saturating_sub(4)));
        return Some(Shown { label: line, ..Shown::default() });
    }
    let count = entries.len();
    let place = format!("{} of {count}", current + 1);
    let gap = if cells < 60 { 2 } else { 3 };
    let mut line = vec![(" ▾ ".to_owned(), theme.text.base)];
    line.extend(label(&tally, theme, theme.text.base, cells.saturating_sub(4 + gap + width(&place))));
    line.push((format!("{}{place}", " ".repeat(gap)), theme.text.muted));
    // A few at a time, fewer beside an inspected call and on a short terminal.
    let height = usize::from(cx.app.size().1);
    let cap = if depth == Depth::Output { 3 } else { (height.saturating_sub(14) / 3).clamp(3, 9) };
    let shown = window(count, current, cap);
    let digits = digits(count);
    let indent = CallLine::indent(Some((1, digits)));
    let pad = " ".repeat(indent);
    let mut rows = Vec::new();
    let mut focus = 0..0;
    if shown.start > 0 {
        rows.push(vec![(format!("{pad}⋮ {} earlier", shown.start), theme.text.muted)]);
    }
    for index in shown.clone() {
        let Some(item) = item(cx, entries[index]) else { continue };
        let focused = index == current;
        let call = CallLine { item: &item, number: Some((index + 1, digits)), focused, width: cells };
        let (line, whole) = call.paint(theme);
        let start = rows.len();
        rows.push(line);
        if focused && depth == Depth::Output {
            rows.extend(inspected(cx, entries[index], indent, whole));
        }
        if focused {
            focus = start..rows.len();
        }
    }
    if shown.end < count {
        rows.push(vec![(format!("{pad}⋮ {} later", count - shown.end), theme.text.muted)]);
    }
    let keys = ["enter open", "esc back", "0-9 jump", "↑↓ move", "d all"];
    let keys = keys.iter().map(|key| ((*key).to_owned(), theme.text.muted, false)).collect();
    let mut legend = vec![(pad, theme.text.muted)];
    legend.extend(join(keys, theme.text.muted, cells.saturating_sub(indent + 1)));
    rows.push(legend);
    Some(Shown { label: line, rows, current: focus, ..Shown::default() })
}

/// A reply's last row: the live line while the session works on it, then its footer on the same row.
pub struct Tail(Rc<Inner>);

struct Inner {
    app: App,
    root: View,
    /// The work after the last paragraph, once it is open.
    fold: Fold,
    line: View,
    bar: Text,
    icon: Text,
    slot: View,
    spinner: RefCell<Option<Spinner>>,
    text: Text,
    live: RefCell<Option<Live>>,
    /// Redraws the elapsed time, and the status once it settled.
    tick: Cell<Option<TimerId>>,
    settle: Cell<Option<TimerId>>,
    painted: RefCell<Rich>,
    this: Weak<Inner>,
}

struct Live {
    status: String,
    /// What the line says next, once it held for [`SETTLE`].
    next: Option<(String, f64)>,
    since: f64,
    started: f64,
    /// The focused group's label, before the status.
    before: Rich,
    color: Color,
    room: usize,
}

impl Tail {
    pub fn new(cx: &Context<'_>) -> Self {
        let app = cx.app;
        let fold = Fold::new(cx);
        fold.root().visible(false);
        let bar = Text::new(app, " ").width(1).shrink(0.0);
        let icon = Text::new(app, " ").width(1).shrink(0.0);
        let slot = View::new(app).row().width(2).shrink(0.0).child(&icon);
        let text = Text::new(app, "").wrap(WrapMode::None).grow(1.0).basis(Length::Auto).min_width(0);
        let line = View::new(app).row().height(1).shrink(0.0).child(&bar).child(&slot).child(&text);
        let root = View::new(app).column().shrink(0.0).child(fold.root()).child(&line);
        let tui = cx.tui.weak();
        line.mouse_pointer(MousePointer::POINTER).on_click(move |cx, _| {
            if cx.app().selected_text().is_some_and(|text| !text.is_empty()) {
                return;
            }
            cx.defer(bind!(tui, |tui, _| {
                tui.keymap.dispatch(super::details::COMMAND, None);
            }));
        });
        Self(Rc::new_cyclic(|this| Inner {
            app: app.clone(),
            root,
            fold,
            line,
            bar,
            icon,
            slot,
            spinner: RefCell::default(),
            text,
            live: RefCell::default(),
            tick: Cell::new(None),
            settle: Cell::new(None),
            painted: RefCell::default(),
            this: this.clone(),
        }))
    }

    pub fn root(&self) -> &View {
        &self.0.root
    }

    pub fn region(&self) -> (Range<f64>, Range<f64>) {
        if self.0.fold.root().is_visible() {
            let (all, current) = self.0.fold.region();
            return (all.start..all.end + 1.0, current);
        }
        (0.0..1.0, 0.0..1.0)
    }

    pub fn update(&self, cx: &Context<'_>, reply: &Reply) {
        let inner = &self.0;
        let (visit, theme) = (&cx.groups.visit, cx.theme);
        let focus = visit.at(&cx.lookup).filter(|at| reply.trailing.contains(at));
        let open = focus.is_some() && visit.depth.get() != Depth::Rows;
        inner.fold.root().visible(open);
        if open {
            inner.fold.update(cx, &reply.trailing);
        }
        let focused = focus.is_some() && !open;
        let (base, muted) = (theme.text.base, theme.text.muted);
        inner.bar.fg(theme.text.formfield.selected).set_text(if focused { "▌" } else { " " });
        let room = cx.content_width().saturating_sub(4);
        let work = (visit.on.get() && !reply.trailing.is_empty()).then(|| Tally::of(&reply.trailing, cx.lookup));
        let mut before = Rich::new();
        if let Some(work) = work.as_ref().filter(|_| focused) {
            // The live line keeps room to say what it does.
            let room = if reply.live { room.saturating_sub(28).max(room / 2) } else { room };
            before = label(work, theme, base, room);
        }
        if reply.live {
            let (status, since) = status(cx);
            let started = since.or_else(|| cx.message(reply.start).map(created)).unwrap_or_else(errors::now);
            return inner.run(status, started, before, muted, room);
        }
        inner.rest();
        let tally = Tally::whole(&reply.messages, cx.lookup);
        let icon = match &work {
            _ if focused => ("▸", base),
            Some(work) if !open && work.failed > 0 => ("!", theme.text.feedback.error.base),
            Some(_) if !open => ("·", muted),
            _ => (" ", muted),
        };
        inner.icon.fg(icon.1).set_text(icon.0);
        let clauses = footer(cx, reply, &tally);
        inner.line.visible(!(clauses.is_empty() && before.is_empty()));
        let mut line = before;
        let rest = match line.is_empty() {
            true => room,
            false => room.saturating_sub(cells(&line) + 3),
        };
        if !clauses.is_empty() && rest >= 8 {
            if !line.is_empty() {
                line.push((" · ".to_owned(), muted));
            }
            line.extend(join(clauses, muted, rest));
        }
        inner.paint(line);
    }
}

/// A resting reply's footer: the time, what changed and what failed. A visit adds who answered and how many calls it
/// took; otherwise the newest one names the key that opens the rest, while the reader may not know it.
fn footer(cx: &Context<'_>, reply: &Reply, tally: &Tally) -> Vec<(String, Color, bool)> {
    let theme = cx.theme;
    let muted = theme.text.muted;
    let mut clauses = Vec::new();
    let mut add = |text: String| clauses.push((text, muted, false));
    let last = reply.messages.iter().rev().find_map(|key| cx.assistant(*key));
    let end = last.and_then(|last| last.time.completed);
    if let Some((start, end)) = cx.message(reply.start).map(created).zip(end) {
        add(clock(end - start));
    }
    if last.is_some_and(interrupted) {
        add("interrupted".to_owned());
    }
    if !tally.files.is_empty() {
        add(format!("{} edited", plural(tally.files.len(), "file")));
    }
    if tally.agents() > 0 {
        add(plural(tally.agents(), "agent"));
    }
    if tally.failed > 0 {
        clauses.push((format!("{} failed", tally.failed), theme.text.feedback.error.base, true));
    }
    if cx.tps
        && let Some(last) = last
        && let Some(position) = cx.lookup.key(last.id.as_str()).and_then(|key| cx.lookup.position(key))
        && let Some(rate) = super::messages::footer::tokens_per_second(cx.lookup.visible, Some(position), cx.legacy)
    {
        clauses.push((format!("{rate:.1} tok/s"), muted, false));
    }
    let visit = &cx.groups.visit;
    if visit.on.get()
        && let Some(last) = last
    {
        clauses.push((titlecase(last.agent.as_str()), muted, false));
        clauses.push((cx.model_name(&last.model), muted, false));
        if tally.calls > 0 {
            clauses.push((plural(tally.calls, "call"), muted, false));
        }
    }
    if !visit.on.get()
        && reply.newest
        && tally.hides()
        && (tally.failed > 0 || !visit.known.get())
        && let Some(key) = &cx.keys.details
    {
        clauses.push((format!("{key} details"), theme.text.faint, false));
    }
    clauses
}

fn created(message: &SessionMessageInfo) -> f64 {
    opencode_store::MessageExt::created(message)
}

/// What the session does now, and when that began where the reply's start does not say it.
fn status(cx: &Context<'_>) -> (String, Option<f64>) {
    if !cx.state.permissions(cx.session.as_str()).is_empty() {
        return ("Waiting for permission".to_owned(), None);
    }
    if !cx.state.forms(cx.session.as_str(), None).is_empty() {
        return ("Waiting for your answer".to_owned(), None);
    }
    if cx.state.status(cx.session) != SessionStatus::Running {
        let agents = Family::read(cx.state, cx.session).active_children(cx.state, cx.session.as_str());
        return (format!("Waiting for {}", plural(agents.max(1), "agent")), None);
    }
    let messages = cx.lookup.visible;
    let compaction = messages.iter().rev().take(8).find_map(|message| match message {
        SessionMessageInfo::Compaction(SessionMessageCompaction::Running(_)) => Some(created(message)),
        _ => None,
    });
    if compaction.is_some() {
        return ("Compacting".to_owned(), compaction);
    }
    let last = messages.iter().rev().find_map(|message| match message {
        SessionMessageInfo::Assistant(assistant) => Some(assistant),
        _ => None,
    });
    let Some(last) = last.filter(|last| last.time.completed.is_none()) else { return ("Thinking".to_owned(), None) };
    if last.retry.is_some() {
        return ("Waiting to retry".to_owned(), None);
    }
    let running: Vec<&SessionMessageAssistantTool> = last
        .content
        .iter()
        .filter_map(|item| match item {
            SessionMessageAssistantContentItem::Tool(tool) if outcome(tool) == Outcome::Running => Some(tool),
            _ => None,
        })
        .collect();
    let label = match running.as_slice() {
        [] => match last.content.last() {
            Some(SessionMessageAssistantContentItem::Text(text)) if !text.text.trim().is_empty() => "Writing",
            _ => "Thinking",
        },
        [.., tool] => match ToolKind::of_ignore_ascii_case(&tool.name) {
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
            _ => return (format!("Running {}", cut(&tool.name, 24)), None),
        },
    };
    (label.to_owned(), None)
}

impl Inner {
    /// Shows the live line, with `status` once it settles.
    fn run(&self, status: String, started: f64, before: Rich, color: Color, room: usize) {
        let now = errors::now();
        self.line.visible(true);
        self.icon.visible(false);
        if let Some(spinner) = &*self.spinner.borrow() {
            spinner.set_color(color);
        }
        if self.spinner.borrow().is_none() {
            let spinner = Spinner::new(&self.app).color(color);
            self.slot.add(&spinner);
            *self.spinner.borrow_mut() = Some(spinner);
        }
        let mut live = self.live.borrow_mut();
        match live.as_mut() {
            Some(live) => {
                (live.started, live.before, live.color, live.room) = (started, before, color, room);
                match (&live.next, live.status == status) {
                    (_, true) => live.next = None,
                    (Some((next, _)), _) if *next == status => {}
                    _ => live.next = Some((status, now)),
                }
            }
            None => *live = Some(Live { status, next: None, since: now, started, before, color, room }),
        }
        drop(live);
        if self.tick.get().is_none() {
            self.tick
                .set(Some(self.app.set_interval(Duration::from_secs(1), bind!(self.this, |inner, _| inner.draw()))));
        }
        self.draw();
    }

    /// Takes the next status once it held long enough, else looks again when it will have, and paints the live line.
    fn draw(&self) {
        let now = errors::now();
        let mut slot = self.live.borrow_mut();
        let Some(live) = slot.as_mut() else { return };
        if let Some((next, seen)) = live.next.take() {
            let wait = (seen + SETTLE - now).max(live.since + HOLD - now);
            if wait <= 0.0 {
                (live.status, live.since) = (next, now);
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
        let mut line = live.before.clone();
        if !line.is_empty() {
            line.push((" · ".to_owned(), live.color));
        }
        let clauses = vec![(live.status.clone(), live.color, true), (clock(now - live.started), live.color, false)];
        line.extend(join(clauses, live.color, live.room.saturating_sub(cells(&line)).max(1)));
        drop(slot);
        self.paint(line);
    }

    /// Ends the live line, whose row the footer takes.
    fn rest(&self) {
        self.stop();
        self.live.take();
        if let Some(spinner) = self.spinner.take() {
            spinner.detach();
        }
        self.icon.visible(true);
    }

    fn stop(&self) {
        for timer in [self.tick.take(), self.settle.take()].into_iter().flatten() {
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
