//! Quiet, Low verbosity's transcript with the `quiet-transcript` experiment on: all the prose, and one live line while
//! the newest reply works.
//!
//! A reply is everything shown for one request, up to the next real input, with the continuations its agents and
//! background jobs wake. Its thoughts, calls and agent receipts are hidden, and its footers but an error's, a retry's
//! or an interruption's. Replies read as prose with their breaks (errors, interruptions, compactions); only the newest
//! ends in a [`Spec::Reply`] row, whose live line [`Tail`] says in the prose's column, a blank row above it, and which
//! shows nothing once the reply rests. `session.details` reveals the hidden work and the footers in this view only
//! ([`super::grouping::Settings::revealed`]): each run of work between visible rows is one open activity group, with
//! its reads and instructions open inside and its thoughts folded unless thinking shows, and each footer shows in full.
//! Nothing in the transcript spins but the live line, which comes at once, and changes or goes only once what it says
//! next held for a moment, so a gap between steps does not blink it. While the reader scrolls it out of view, the
//! prompt footer's pill counts the background work in its place; as they come back, the pill fades out over [`HANDOFF`]
//! and the line fades in.

use std::borrow::Cow;
use std::collections::HashSet;
use std::time::Instant;

use opencode_api::generated::{
    SessionMessageAssistantContentItem, SessionMessageAssistantReasoning, SessionMessageAssistantToolState,
    SessionMessageCompaction, SessionMessageSynthetic,
};
use opencode_store::{MessageKey, SessionStatus, State};
use opencode_tui_ui::motion::{Spinner, clamp, smootherstep};
use opencode_tui_ui::theme::tint;
use opencode_tui_ui::tool_info::ToolKind;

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

/// The row that ends the newest reply, whose live line [`Tail`] says while the session works on it.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    /// The input that started it, else its first loaded message.
    pub start: MessageKey,
    /// Its messages, oldest first, whose changes, a compaction's ending too, change what the line says.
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

fn role(spec: &Spec, index: Messages<'_>, blocked: &HashSet<&str>, reveal: bool) -> Role {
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
        // Revealed, each footer shows in full.
        Spec::Footer(key) => match index.assistant(*key) {
            _ if reveal => Role::Shown,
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
/// the input it was.
fn failed_command(synthetic: &SessionMessageSynthetic) -> bool {
    meta(synthetic, "source") == Some("shell")
        && meta(synthetic, "state") == Some("error")
        && meta(synthetic, "shellID").is_none()
        && meta(synthetic, "jobID").is_none()
}

fn meta<'a>(synthetic: &'a SessionMessageSynthetic, key: &str) -> Option<&'a str> {
    synthetic.metadata.as_ref()?.get(key)?.as_str()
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
    /// The work hidden since the last row shown, kept only to fold it in with `reveal`.
    hidden: Vec<Spec>,
}

impl Open {
    /// Folds the work hidden before a visible row into one group, `completed` unless the reply still works on it.
    fn flush(&mut self, out: &mut Vec<Spec>, index: Messages<'_>, completed: bool) {
        let hidden = std::mem::take(&mut self.hidden);
        // The group's header counts calls, thoughts and instructions; work of nothing else would leave it blank.
        let counted = |spec: &Spec| match spec {
            Spec::Part { .. } => true,
            Spec::Message(key) => has_instruction_paths(index.get(*key)),
            _ => false,
        };
        if hidden.iter().any(counted) {
            let size = hidden.len();
            let children = nest(hidden, index);
            out.push(Spec::Group(Group { kind: Kind::Activity, children, size, completed, pending: Vec::new() }));
        }
    }

    /// Ends the session's newest reply in a [`Spec::Reply`] row, which says what the session does while it works.
    fn close(mut self, out: &mut Vec<Spec>, index: Messages<'_>, live: bool) {
        self.flush(out, index, !live);
        let Some(start) = self.start.or(self.messages.first().copied()) else { return };
        out.push(Spec::Reply(Reply { start, messages: self.messages, live }));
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
        let role = role(&spec, index, blocked, reveal);
        if matches!(role, Role::Input) {
            open.flush(&mut out, index, true);
            open.start = match spec {
                Spec::Message(key) => Some(key),
                _ => None,
            };
            out.push(spec);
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
            Role::Hidden if reveal => open.hidden.push(spec),
            Role::Hidden | Role::Skip => {}
            Role::Shown | Role::Aside | Role::Input => {
                open.flush(&mut out, index, true);
                out.push(spec);
            }
        }
    }
    if !tail {
        open.flush(&mut out, index, true);
        return out;
    }
    open.close(&mut out, index, live);
    out
}

fn compaction(index: Messages<'_>, key: MessageKey) -> bool {
    matches!(index.get(key), Some(SessionMessageInfo::Compaction(_)))
}

fn plural(count: usize, noun: &str) -> String {
    match count {
        1 => format!("1 {noun}"),
        _ => format!("{count} {noun}s"),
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

/// A reply's last row: the live line while the session works on it, and nothing once it rests.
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
    this: Weak<Inner>,
}

/// What a reply's last row says.
#[derive(Clone, PartialEq)]
enum Say {
    Nothing,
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
        // The prose's column: the live line's spinner in it and its text two cells on.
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

    /// Says the live line while the session or its background works, and hides the row, blank row above included,
    /// while there is nothing to say. The line comes at once, and changes and goes once that settled, so a gap between
    /// steps or before an agent's report does not blink it; it goes at once while the prompt's dock asks something.
    pub fn update(&self, cx: &Context<'_>) {
        let inner = &self.0;
        // The row paints again only when what it says, its look or its room changed.
        let look = (cx.theme.text.muted, cx.theme.background.base, cx.content_width());
        let restyled =
            (inner.color.replace(look.0), inner.backdrop.replace(look.1), inner.width.replace(look.2)) != look;
        let around = Around::get(cx.around, cx.state, cx.session);
        if around.asks {
            return inner.show(Say::Nothing, restyled);
        }
        let running = cx.state.status(cx.session) == SessionStatus::Running;
        inner.want(live(running.then(|| action(cx)), around.busy), restyled);
    }

    /// Fades the live line in from the page over [`HANDOFF`], as the reader scrolls back down to it and the footer's
    /// pill fades out. With animations off it shows at once.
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

    /// Paints what the row says, the live line after its spinner, in the room the line's left padding and the spinner
    /// leave, and shows the row, blank row above included, only while it says something. While the line fades in, its
    /// colors are mixed into the page by how far it has come.
    fn draw(&self) {
        let level = self.fade.get().map_or(1.0, |start| handed(start, self.app.now()));
        let fade = |color: Color| if level < 1.0 { tint(self.backdrop.get(), color, level) } else { color };
        let color = fade(self.color.get());
        let said = self.said.borrow();
        let room = self.width.get().saturating_sub(5).max(1);
        let (line, tab) = match &*said {
            Say::Nothing => (Rich::new(), None),
            Say::Live(clauses, tab) => {
                let clauses = clauses.iter().map(|(text, keep)| (text.to_string(), color, *keep)).collect();
                (join(clauses, color, room), *tab)
            }
        };
        let shown = matches!(*said, Say::Live(..));
        drop(said);
        self.row.visible(shown);
        self.spin(shown.then_some(color));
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
        // Revealed, each run of work is one group in its place, and each footer shows.
        let revealed = project(rows.clone(), index, &none, true, true, true);
        let expected = ["message", "group:2", "text", "footer", "message", "group:1", "text", "footer", "reply:2:true"];
        assert_eq!(kinds(&revealed), expected);
        // A call that waits on a permission request shows.
        let blocked = HashSet::from(["c2"]);
        let waiting = project(rows, index, &blocked, true, true, false);
        assert_eq!(kinds(&waiting), ["message", "text", "message", "tool", "text", "reply:2:true"]);
    }

    #[test]
    fn an_interruption_keeps_its_row_and_the_reply_ends_in_its_live_line() {
        let interrupted = json!({ "error": { "type": "aborted", "message": "Step interrupted" } });
        let (list, rows) = two_replies(interrupted);
        let index = Messages::of(&list);
        let none = HashSet::new();
        let quiet = project(rows.clone(), index, &none, false, true, false);
        assert_eq!(kinds(&quiet), ["message", "text", "message", "text", "footer", "reply:2:false"]);
        assert_eq!(kinds(&project(rows.clone(), index, &none, false, false, false)), &kinds(&quiet)[..5]);
        // A compaction after it goes before the reply's last row, whose live line follows the compaction.
        let mut list = list.clone();
        let compaction = json!({
            "id": "c1", "type": "compaction", "status": "running", "reason": "auto", "summary": "",
            "time": { "created": 3 },
        });
        list.push(serde_json::from_value(compaction).unwrap());
        let rows = [rows, vec![Spec::Message(MessageKey(4))]].concat();
        let live = project(rows, Messages::of(&list), &none, true, true, false);
        assert_eq!(kinds(&live), ["message", "text", "message", "text", "footer", "message", "reply:2:true"]);
        assert!(matches!(live.last(), Some(Spec::Reply(reply)) if reply.messages.contains(&MessageKey(4))));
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
        // It ends the reply before it, and starts its own.
        let quiet = project(rows, Messages::of(&list), &HashSet::new(), false, true, false);
        assert_eq!(kinds(&quiet), ["message", "text", "message", "reply:2:false"]);
    }

    #[test]
    fn a_line_drops_its_clauses_from_the_end_and_never_passes_its_room() {
        let shade = Color::rgb(1, 2, 3);
        let clauses = || {
            vec![
                ("Running command".to_owned(), shade, true),
                ("編集 🧑‍🔬 agents".to_owned(), shade, false),
                ("3 agents".to_owned(), shade, false),
            ]
        };
        // An emoji that a variation selector makes wide takes two cells.
        let wide = || vec![("☺\u{fe0f}".repeat(6), shade, true)];
        for room in 1..60 {
            let text: String = join(clauses(), shade, room).into_iter().map(|(text, _)| text).collect();
            assert!(width(&text) <= room, "{room}: {text}");
            if room >= width("Running command") {
                assert!(text.starts_with("Running command"), "{room}: {text}");
            }
            if room >= width("Running command · 編集 🧑‍🔬 agents · 3 agents") {
                assert!(text.ends_with("3 agents"), "{room}: {text}");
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
