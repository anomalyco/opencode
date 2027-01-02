//! Quiet, Low verbosity's transcript: all the prose, and one live line while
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
use opencode_tui_ui::locale::{string_width, truncate_width};
use opencode_tui_ui::motion::{ActivityColors, ActivityLine, ActivitySprites, ActivityState};
use opencode_tui_ui::theme::{ThemeMode, tint};
use opencode_tui_ui::tool_info::ToolKind;

use super::grouping::{Group, Kind, has_instruction_paths, nest};
use super::messages::list::{Context, Messages, Spec};
use crate::media::model::has_media;
use crate::prelude::*;
use crate::subagents::{Busy, cut, within};

/// The live line changes or goes once what it says next held this long, and holds what it says at least [`HOLD`]; a
/// change that keeps changing shows [`DEFER`] after it began.
const SETTLE: Duration = Duration::from_millis(400);
const HOLD: Duration = Duration::from_millis(400);
const DEFER: Duration = Duration::from_millis(800);
/// How long the live line and the prompt footer's pill take to fade as the reader scrolls the line out of view and
/// back.
pub(crate) const HANDOFF: Duration = Duration::from_millis(200);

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
    /// The work hidden since the last row shown, kept to fold it in with `reveal`, else only the calls with media.
    hidden: Vec<Spec>,
    reveal: bool,
}

impl Open {
    /// Folds the work hidden before a visible row into one group, `completed` unless the reply still works on it.
    /// Without `reveal` the group shows its calls' media alone.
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
            let kind = if self.reveal { Kind::Activity } else { Kind::Media };
            out.push(Spec::Group(Group { kind, children, size, completed, pending: Vec::new() }));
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
/// in a [`Spec::Reply`]; with `reveal` each run of hidden work is a group in its place; with `media` the images and
/// videos of hidden work still show.
pub fn project(
    rows: Vec<Spec>,
    index: Messages<'_>,
    blocked: &HashSet<&str>,
    live: bool,
    tail: bool,
    reveal: bool,
    media: bool,
) -> Vec<Spec> {
    // Without `reveal` most rows are work that hides.
    let mut out = Vec::with_capacity(if reveal { rows.len() } else { rows.len() / 4 });
    let mut open = Open { reveal, ..Open::default() };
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
            Role::Hidden if reveal || media && pictured(&spec, index) => open.hidden.push(spec),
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

/// A call that returned images or videos.
fn pictured(spec: &Spec, index: Messages<'_>) -> bool {
    let Spec::Part { message, part } = spec else { return false };
    let item = index.assistant(*message).and_then(|assistant| part.resolve(assistant));
    matches!(item, Some(SessionMessageAssistantContentItem::Tool(tool)) if has_media(tool))
}

fn compaction(index: Messages<'_>, key: MessageKey) -> bool {
    matches!(index.get(key), Some(SessionMessageInfo::Compaction(_)))
}

/// `clauses` joined by ` · ` in `room` cells. Those that do not fit go, the last first, except the ones to `keep`.
fn join(mut clauses: Vec<(Cow<'static, str>, bool)>, room: usize) -> String {
    let total = |clauses: &[(Cow<'static, str>, bool)]| {
        clauses.iter().map(|(text, _)| string_width(text) + 3).sum::<usize>().saturating_sub(3)
    };
    while total(&clauses) > room && clauses.len() > 1 {
        let last = clauses.iter().rposition(|(_, keep)| !keep).unwrap_or(clauses.len() - 1);
        drop(clauses.remove(last));
    }
    let mut out = String::new();
    for (index, (text, _)) in clauses.into_iter().enumerate() {
        if index > 0 {
            out.push_str(" · ");
        }
        if string_width(&text) <= room {
            out.push_str(&text);
        } else {
            out.push_str(&truncate_width(&text, room));
        }
    }
    out
}

/// Resolves `bg` to an opaque color, compositing semi-transparent theme surfaces over the terminal palette.
pub(crate) fn resolve_background(tui: &Tui, bg: Color) -> Color {
    if bg.a == u8::MAX {
        return bg;
    }
    let terminal = tui
        .app
        .palette()
        .and_then(|palette| palette.background.or_else(|| palette.colors.first().copied().flatten()))
        .unwrap_or_else(|| match tui.app.theme_mode().unwrap_or_else(|| tui.theme.borrow().mode()) {
            ThemeMode::Light => Color::rgb(255, 255, 255),
            ThemeMode::Dark => Color::rgb(0, 0, 0),
        });
    if bg.a == 0 { terminal } else { tint(terminal, bg, f64::from(bg.a) / 255.0) }
}

/// Opaque background behind the live line, compositing semi-transparent themes over the terminal palette.
pub(crate) fn page_background(tui: &Tui, theme: &opencode_tui_ui::theme::Theme) -> Color {
    resolve_background(tui, theme.background.base)
}

/// A reply's last row: the live line while the session works on it, and nothing once it rests.
pub struct Tail(Rc<Inner>);

struct Inner {
    app: App,
    tui: Weak<Tui>,
    session: SessionID,
    /// The reply's row, whose blank row above comes and goes with the line.
    row: View,
    line: View,
    /// The indicator and its label, which a click opens the session popup from while the line counts background work.
    hit: View,
    /// Living 3×3 micro-grid paired with phase-locked Quiet Ink text (falls back to Braille/amber glyphs when needed).
    indicator: ActivityLine,
    /// Shared Kitty sprite atlas on the frame; acquired while painting a Kitty placeholder target.
    sprites: Rc<ActivitySprites>,
    claimed: Rc<Cell<bool>>,
    /// What the row says, and since when, on the app's clock.
    said: RefCell<Say>,
    since: Cell<Instant>,
    /// What it says once that settled.
    next: RefCell<Option<Next>>,
    /// Shows the next once it settled.
    timer: Cell<Option<TimerId>>,
    colors: Cell<ActivityColors>,
    /// The transcript's content width.
    width: Cell<usize>,
    /// The popup's tab a click opens, while the line counts background work.
    tab: Cell<Option<&'static str>>,
    this: Weak<Inner>,
}

/// What a reply's last row says.
#[derive(Clone, PartialEq)]
enum Say {
    Nothing,
    /// The live line's clauses, activity state, and the popup's tab on the background work it counts.
    Live {
        clauses: Vec<(Cow<'static, str>, bool)>,
        state: ActivityState,
        tab: Option<&'static str>,
    },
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
        let colors = ActivityColors::new(cx.theme, page_background(cx.tui, cx.theme));
        let sprites = cx.tui.frame.activity.clone();
        let claimed = Rc::new(Cell::new(false));
        let resolve = resolve_placeholders(cx.tui.weak(), sprites.clone(), claimed.clone());
        let inner = Rc::new_cyclic(|this: &Weak<Inner>| {
            let indicator =
                ActivityLine::new(app, colors, sprites.clone(), resolve, bind!(this.clone(), |inner| inner.on_rest()));
            let hit = View::new(app).row().min_width(0).child(&indicator);
            // The prose's column: the live line's mark in it and its text two cells on.
            let line = View::new(app).row().height(1).shrink(0.0).padding_edge(Edge::Left, 3).child(&hit);
            Inner {
                app: app.clone(),
                tui: cx.tui.weak(),
                session: cx.session.clone(),
                row: row.clone(),
                line,
                hit,
                indicator,
                sprites,
                claimed,
                said: RefCell::new(Say::Nothing),
                since: Cell::new(app.now()),
                next: RefCell::default(),
                timer: Cell::new(None),
                colors: Cell::new(colors),
                width: Cell::new(cx.rows_width()),
                tab: Cell::new(None),
                this: this.clone(),
            }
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
        let colors = ActivityColors::new(cx.theme, page_background(cx.tui, cx.theme));
        let look = (colors, cx.rows_width());
        let restyled = (inner.colors.replace(look.0), inner.width.replace(look.1)) != look;
        let around = Around::get(cx.around, cx.state, cx.session);
        if around.asks {
            return inner.show(Say::Nothing, restyled, true);
        }
        let running = cx.state.status(cx.session) == SessionStatus::Running;
        inner.want(live(running.then(|| action(cx)), around.busy), restyled);
    }

    /// Fades the live line in from the page over [`HANDOFF`], as the reader scrolls back down to it and the footer's
    /// pill fades out. With animations off it shows at once.
    pub fn fade_in(&self) {
        let inner = &self.0;
        if !matches!(*inner.said.borrow(), Say::Live { .. }) {
            return;
        }
        inner.indicator.fade_in(HANDOFF);
    }
}

/// The live line: what the session does while it runs and its most pressing background work, as the footer's pill
/// names it, `Running command · 9 agents`; while it rests and only its background works, `Waiting for 2 agents` or
/// `1 script running`.
fn live(action: Option<(Cow<'static, str>, ActivityState)>, busy: Busy) -> Say {
    let Some((count, tab)) = busy.pill() else {
        return action.map_or(Say::Nothing, |(label, state)| Say::Live {
            clauses: vec![(label, true)],
            state,
            tab: None,
        });
    };
    let (clauses, state) = match action {
        Some((label, ActivityState::Agents { .. })) if busy.agents > 0 => {
            (vec![(label, true), (count.into(), false)], ActivityState::Agents { agent_count: busy.agents })
        }
        Some((label, state)) => (vec![(label, true), (count.into(), false)], state),
        None if busy.agents > 0 => {
            (vec![(format!("Waiting for {count}").into(), true)], ActivityState::Agents { agent_count: busy.agents })
        }
        None => (vec![(format!("{count} running").into(), true)], ActivityState::Running),
    };
    Say::Live { clauses, state, tab: Some(tab) }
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

/// Whether a permission request or question waits in `session`'s subtree (hides Quiet's live line and footer pill).
pub(crate) fn asks(state: &State, session: &SessionID) -> bool {
    state.permission_sessions().chain(state.form_sessions()).any(|id| within(state, session, id))
}

/// Settled live label and [`ActivityState`] for `session` while running without a blocking dock; prefers the
/// debounced value published by `Tail`, falling back to inspecting `state.messages` when `Tail` is scrolled out of
/// the 40-row tail window.
pub(crate) fn working_status(tui: &Tui, state: &State, session: &SessionID) -> Option<(String, ActivityState)> {
    if state.status(session) != SessionStatus::Running || asks(state, session) {
        return None;
    }
    crate::plugins::host::quiet_status(tui, session).or_else(|| {
        let (label, activity) = action_of(state.messages(session));
        Some((label.into_owned(), activity))
    })
}

/// What the running session does: label and paired Living 3×3 [`ActivityState`].
fn action(cx: &Context<'_>) -> (Cow<'static, str>, ActivityState) {
    action_of(cx.lookup.visible)
}

fn action_of(messages: &[SessionMessageInfo]) -> (Cow<'static, str>, ActivityState) {
    let compacting = messages
        .iter()
        .rev()
        .take(8)
        .any(|message| matches!(message, SessionMessageInfo::Compaction(SessionMessageCompaction::Running(_))));
    if compacting {
        return ("Compacting".into(), ActivityState::Thinking);
    }
    let last = messages.iter().rev().find_map(|message| match message {
        SessionMessageInfo::Assistant(assistant) => Some(assistant),
        _ => None,
    });
    let Some(last) = last.filter(|last| last.time.completed.is_none()) else {
        return ("Thinking".into(), ActivityState::Thinking);
    };
    if last.retry.is_some() {
        return ("Waiting to retry".into(), ActivityState::Retry);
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
    match running {
        None => match last.content.last() {
            Some(SessionMessageAssistantContentItem::Text(text)) if !text.text.trim().is_empty() => {
                ("Writing".into(), ActivityState::Thinking)
            }
            _ => ("Thinking".into(), ActivityState::Thinking),
        },
        Some(tool) => match ToolKind::of_ignore_ascii_case(&tool.name) {
            ToolKind::Shell => ("Running command".into(), ActivityState::Running),
            ToolKind::Execute => ("Running code".into(), ActivityState::Running),
            ToolKind::Read | ToolKind::List => ("Reading".into(), ActivityState::Reading),
            ToolKind::Glob | ToolKind::Grep => ("Searching".into(), ActivityState::Reading),
            ToolKind::WebSearch => ("Searching the web".into(), ActivityState::Reading),
            ToolKind::WebFetch => ("Fetching".into(), ActivityState::Reading),
            ToolKind::Edit | ToolKind::Write | ToolKind::Patch => ("Editing".into(), ActivityState::Editing),
            ToolKind::Subagent => ("Starting agent".into(), ActivityState::Agents { agent_count: 1 }),
            ToolKind::Question => ("Waiting for your answer".into(), ActivityState::NeedsYou),
            ToolKind::Skill => ("Loading skill".into(), ActivityState::Reading),
            ToolKind::GenerateText => ("Generating text".into(), ActivityState::Running),
            ToolKind::GenerateImage => ("Generating image".into(), ActivityState::Running),
            ToolKind::GenerateVideo => ("Generating video".into(), ActivityState::Running),
            ToolKind::Classify => ("Classifying".into(), ActivityState::Running),
            ToolKind::Lsp | ToolKind::Context => {
                (format!("Running {}", cut(&tool.name, 24)).into(), ActivityState::Reading)
            }
            _ => (format!("Running {}", cut(&tool.name, 24)).into(), ActivityState::Running),
        },
    }
}

impl Inner {
    /// Shows `say` at once unless the line is live, else once it settled; `restyled` updates the look right away.
    fn want(&self, say: Say, restyled: bool) {
        let said = self.said.borrow();
        if *said == say || !matches!(*said, Say::Live { .. }) {
            drop(said);
            return self.show(say, restyled, false);
        }
        drop(said);
        if restyled {
            self.draw(false, true, false);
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
                self.show(next.say, false, false);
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

    /// Applies settled `say` now, dropping any pending update. `immediate` bypasses the 280 ms fade-out (for
    /// permission/question docks).
    fn show(&self, say: Say, restyled: bool, immediate: bool) {
        self.stop();
        self.next.take();
        let changed = *self.said.borrow() != say;
        if changed {
            self.since.set(self.app.now());
            *self.said.borrow_mut() = say;
        }
        if !changed && !restyled && !(immediate && self.indicator.is_active()) {
            return;
        }
        self.draw(changed, restyled, immediate);
    }

    fn publish_status(&self, status: Option<(String, ActivityState)>) {
        let Some(tui) = self.tui.upgrade() else { return };
        if crate::plugins::host::set_quiet_status(&tui, &self.session, status)
            && crate::plugins::host::is_scrolled_away(&tui, &self.session)
        {
            let weak = tui.weak();
            self.app.defer(move |_| {
                if let Some(tui) = weak.upgrade() {
                    crate::prompt::editor::refresh_quiet_pill(&tui);
                    crate::plugins::host::refresh_quiet_chrome(&tui);
                }
            });
        }
    }

    fn draw(&self, changed: bool, restyled: bool, immediate: bool) {
        let said = self.said.borrow();
        let live = match &*said {
            Say::Nothing => None,
            Say::Live { clauses, state, tab } => Some((clauses.clone(), *state, *tab)),
        };
        drop(said);
        let published = live.as_ref().and_then(|(clauses, state, tab)| {
            (tab.is_none() || clauses.len() >= 2)
                .then(|| clauses.first().map(|(label, _)| (label.clone().into_owned(), *state)))
                .flatten()
        });
        self.publish_status(published);
        match live {
            None => {
                self.point(None);
                let active = self.indicator.is_active();
                if immediate || !opencode_tui_ui::motion::running() || (!changed && !active) {
                    if active {
                        self.indicator.hide();
                    }
                    if changed || active || self.claimed.get() || immediate {
                        self.row.visible(false);
                        self.release();
                    }
                    return;
                }
                if restyled {
                    self.indicator.set_colors(self.colors.get());
                }
                if changed && active {
                    self.indicator.finish();
                }
            }
            Some((clauses, state, tab)) => {
                let room = self.width.get().saturating_sub(5).max(1);
                let label = join(clauses, room);
                self.acquire();
                self.row.visible(true);
                self.point(tab);
                self.indicator.show(state, label, self.colors.get());
            }
        }
    }

    fn on_rest(&self) {
        if self.indicator.is_active() || matches!(*self.said.borrow(), Say::Live { .. }) {
            return;
        }
        self.row.visible(false);
        self.release();
    }

    fn acquire(&self) {
        if !self.indicator.is_active()
            && let Some(tui) = self.tui.upgrade()
        {
            crate::frame::ring::watch_placeholders(&tui);
        }
    }

    fn release(&self) {
        release_sprites(&self.app, self.tui.upgrade().as_deref(), &self.sprites, &self.claimed);
    }

    /// The popup's tab a click opens, with the clickable pointer over the line while there is one.
    fn point(&self, tab: Option<&'static str>) {
        if self.tab.replace(tab).is_some() != tab.is_some() {
            self.hit.mouse_pointer(if tab.is_some() { MousePointer::POINTER } else { MousePointer::DEFAULT });
        }
    }

    fn stop(&self) {
        if let Some(timer) = self.timer.take() {
            self.app.cancel_timer(timer);
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.publish_status(None);
        self.stop();
        self.indicator.hide();
        self.release();
    }
}

/// Quiet's prompt-footer pill (`18 agents`, `2 scripts`, `1 shell`) shown while the reader scrolled Quiet's live
/// line out of view. Uses the shared `Frame::activity` `ActivitySprites` atlas so it reuses cached Living 3×3 frames
/// without waking the footer plugin on every tick.
pub(crate) struct Pill {
    app: App,
    tui: Weak<Tui>,
    slot: View,
    indicator: ActivityLine,
    sprites: Rc<ActivitySprites>,
    claimed: Rc<Cell<bool>>,
    shown: Cell<bool>,
    colors: Cell<ActivityColors>,
    action: Cell<Option<PillAction>>,
    label: RefCell<String>,
}

#[derive(Clone, Copy)]
enum PillAction {
    Popup(&'static str),
    Bottom,
}

impl Pill {
    pub(crate) fn new(tui: &Tui, theme: &opencode_tui_ui::theme::Theme, slot: &View) -> Rc<Self> {
        Self::new_on(tui, theme, page_background(tui, theme), slot)
    }

    pub(crate) fn new_on(tui: &Tui, theme: &opencode_tui_ui::theme::Theme, background: Color, slot: &View) -> Rc<Self> {
        let app = &tui.app;
        let colors = ActivityColors::new(theme, background);
        let sprites = tui.frame.activity.clone();
        let claimed = Rc::new(Cell::new(false));
        let resolve = resolve_placeholders(tui.weak(), sprites.clone(), claimed.clone());
        let pill = Rc::new_cyclic(|this: &Weak<Self>| {
            let indicator =
                ActivityLine::new(app, colors, sprites.clone(), resolve, bind!(this.clone(), |pill| pill.on_rest()));
            slot.clear();
            slot.add(&indicator);
            slot.mouse_pointer(MousePointer::POINTER);
            Self {
                app: app.clone(),
                tui: tui.weak(),
                slot: slot.clone(),
                indicator,
                sprites,
                claimed,
                shown: Cell::new(false),
                colors: Cell::new(colors),
                action: Cell::new(None),
                label: RefCell::default(),
            }
        });
        let (weak, tui_weak) = (Rc::downgrade(&pill), tui.weak());
        slot.on_click(move |cx, _| {
            let Some(action) = weak.upgrade().and_then(|pill| pill.action.get()) else { return };
            if cx.app().selected_text().is_some_and(|text| !text.is_empty()) {
                return;
            }
            cx.defer(bind!(tui_weak, |tui, _| match action {
                PillAction::Popup(tab) => {
                    tui.keymap.dispatch("session.child.first", Some(tab));
                }
                PillAction::Bottom => {
                    tui.keymap.dispatch("session.last", None);
                }
            }));
        });
        pill
    }

    /// Updates the scrolled-away pill and returns `true` when the displayed label changed (so the footer plugin can
    /// refresh its width reservation).
    pub(crate) fn sync(
        &self,
        tui: &Tui,
        theme: &opencode_tui_ui::theme::Theme,
        busy: Busy,
        working: Option<(String, ActivityState)>,
        away: bool,
        scrolled: bool,
    ) -> bool {
        self.sync_on(theme, page_background(tui, theme), busy, working, away, scrolled)
    }

    /// Like [`Self::sync`], using an explicit opaque `background` (e.g. a child strip's raised surface).
    pub(crate) fn sync_on(
        &self,
        theme: &opencode_tui_ui::theme::Theme,
        background: Color,
        busy: Busy,
        working: Option<(String, ActivityState)>,
        away: bool,
        scrolled: bool,
    ) -> bool {
        let colors = ActivityColors::new(theme, background);
        let restyled = self.colors.replace(colors) != colors;
        let wanted = away.then_some(()).and_then(|()| match busy.pill() {
            Some((label, tab)) => {
                let state = if busy.agents > 0 {
                    ActivityState::Agents { agent_count: busy.agents }
                } else {
                    ActivityState::Running
                };
                Some((label, state, PillAction::Popup(tab)))
            }
            None => working.map(|(label, state)| (label, state, PillAction::Bottom)),
        });
        match wanted {
            Some((label, state, action)) => {
                let label_changed = self.label.replace(label.clone()) != label;
                let handoff_in = scrolled && !self.shown.get();
                self.acquire();
                self.slot.visible(true);
                self.shown.set(true);
                self.action.set(Some(action));
                self.indicator.show(state, label, colors);
                if handoff_in {
                    self.indicator.fade_in(HANDOFF);
                }
                label_changed
            }
            None => {
                let label_changed = !self.label.borrow().is_empty();
                self.label.borrow_mut().clear();
                self.action.set(None);
                let was_shown = self.shown.replace(false);
                let active = self.indicator.is_active();
                if !was_shown && !active {
                    return label_changed;
                }
                if opencode_tui_ui::motion::running() {
                    if restyled {
                        self.indicator.set_colors(colors);
                    }
                    if was_shown {
                        self.indicator.finish();
                    }
                } else {
                    self.indicator.hide();
                    self.slot.visible(false);
                    self.release();
                }
                label_changed
            }
        }
    }

    pub(crate) fn label_width(&self) -> usize {
        let label = self.label.borrow();
        if label.is_empty() { 0 } else { 2 + string_width(&label) }
    }

    pub(crate) fn hide_immediate(&self) -> bool {
        let label_changed = !self.label.borrow().is_empty();
        self.label.borrow_mut().clear();
        self.shown.set(false);
        self.action.set(None);
        if self.indicator.is_active() || self.claimed.get() {
            self.indicator.hide();
            self.slot.visible(false);
            self.release();
        }
        label_changed
    }

    fn on_rest(&self) {
        if self.indicator.is_active() || self.shown.get() {
            return;
        }
        self.slot.visible(false);
        self.release();
    }

    fn acquire(&self) {
        if !self.indicator.is_active()
            && let Some(tui) = self.tui.upgrade()
        {
            crate::frame::ring::watch_placeholders(&tui);
        }
    }

    fn release(&self) {
        release_sprites(&self.app, self.tui.upgrade().as_deref(), &self.sprites, &self.claimed);
    }
}

fn resolve_placeholders(
    tui: Weak<Tui>,
    sprites: Rc<ActivitySprites>,
    claimed: Rc<Cell<bool>>,
) -> opencode_tui_ui::motion::TargetFn {
    Box::new(move || {
        let Some(tui) = tui.upgrade() else { return (None, false) };
        let result = crate::frame::ring::activity_placeholders(&tui);
        if result.0.is_some() {
            if !claimed.replace(true) {
                sprites.acquire();
            }
        } else {
            release_sprites(&tui.app, Some(&tui), &sprites, &claimed);
        }
        result
    })
}

fn release_sprites(app: &App, tui: Option<&Tui>, sprites: &Rc<ActivitySprites>, claimed: &Cell<bool>) {
    if !claimed.replace(false) {
        return;
    }
    if sprites.release() {
        if let Some(tui) = tui {
            crate::frame::ring::forget_placeholders(tui);
        }
    } else if sprites.has_pending_deletes() {
        retry_flush(app.clone(), sprites.clone(), tui.map_or_else(Weak::new, Tui::weak), 40);
    }
}

impl Drop for Pill {
    fn drop(&mut self) {
        self.indicator.hide();
        self.release();
    }
}

/// Retries flushing queued Kitty `d=I` deletions after a backpressured hide/drop; exit cleanup drains any remainder.
pub(crate) fn retry_flush(app: App, sprites: Rc<ActivitySprites>, tui: Weak<Tui>, left: u8) {
    app.set_timeout(Duration::from_millis(50), move |cx| {
        if sprites.flush_pending() {
            if !sprites.is_active()
                && let Some(tui) = tui.upgrade()
            {
                crate::frame::ring::forget_placeholders(&tui);
            }
        } else if left > 1 {
            retry_flush(cx.app().clone(), sprites, tui, left - 1);
        } else if !sprites.is_active()
            && let Some(tui) = tui.upgrade()
        {
            crate::frame::ring::forget_placeholders(&tui);
        }
    });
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
        let quiet = project(rows.clone(), index, &none, false, true, false, true);
        assert_eq!(kinds(&quiet), ["message", "text", "message", "text", "reply:2:false"]);
        // Short of the tail no reply ends.
        assert_eq!(
            kinds(&project(rows.clone(), index, &none, false, false, false, true)),
            ["message", "text", "message", "text"]
        );
        // Revealed, each run of work is one group in its place, and each footer shows.
        let revealed = project(rows.clone(), index, &none, true, true, true, true);
        let expected = ["message", "group:2", "text", "footer", "message", "group:1", "text", "footer", "reply:2:true"];
        assert_eq!(kinds(&revealed), expected);
        // A call that waits on a permission request shows.
        let blocked = HashSet::from(["c2"]);
        let waiting = project(rows, index, &blocked, true, true, false, true);
        assert_eq!(kinds(&waiting), ["message", "text", "message", "tool", "text", "reply:2:true"]);
    }

    #[test]
    fn an_interruption_keeps_its_row_and_the_reply_ends_in_its_live_line() {
        let interrupted = json!({ "error": { "type": "aborted", "message": "Step interrupted" } });
        let (list, rows) = two_replies(interrupted);
        let index = Messages::of(&list);
        let none = HashSet::new();
        let quiet = project(rows.clone(), index, &none, false, true, false, true);
        assert_eq!(kinds(&quiet), ["message", "text", "message", "text", "footer", "reply:2:false"]);
        assert_eq!(kinds(&project(rows.clone(), index, &none, false, false, false, true)), &kinds(&quiet)[..5]);
        // A compaction after it goes before the reply's last row, whose live line follows the compaction.
        let mut list = list.clone();
        let compaction = json!({
            "id": "c1", "type": "compaction", "status": "running", "reason": "auto", "summary": "",
            "time": { "created": 3 },
        });
        list.push(serde_json::from_value(compaction).unwrap());
        let rows = [rows, vec![Spec::Message(MessageKey(4))]].concat();
        let live = project(rows, Messages::of(&list), &none, true, true, false, true);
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
        let quiet = project(rows, Messages::of(&list), &HashSet::new(), false, true, false, true);
        assert_eq!(kinds(&quiet), ["message", "text", "message", "reply:2:false"]);
    }

    #[test]
    fn a_line_drops_its_clauses_from_the_end_and_never_passes_its_room() {
        let clauses = || {
            vec![
                (Cow::Borrowed("Running command"), true),
                (Cow::Borrowed("編集 🧑‍🔬 agents"), false),
                (Cow::Borrowed("3 agents"), false),
            ]
        };
        // An emoji that a variation selector makes wide takes two cells.
        let wide = || vec![(Cow::Owned("☺\u{fe0f}".repeat(6)), true)];
        for room in 1..60 {
            let text = join(clauses(), room);
            assert!(string_width(&text) <= room, "{room}: {text}");
            if room >= string_width("Running command") {
                assert!(text.starts_with("Running command"), "{room}: {text}");
            }
            if room >= string_width("Running command · 編集 🧑‍🔬 agents · 3 agents") {
                assert!(text.ends_with("3 agents"), "{room}: {text}");
            }
            let text = join(wide(), room);
            assert!(string_width(&text) <= room, "{room}: {text}");
        }
        // Grapheme-wise truncation never splits ZWJ clusters and matches lam-alef's 2-cell terminal width.
        assert_eq!(string_width("لا"), 2);
        assert_eq!(join(vec![(Cow::Borrowed("Running لا"), true)], 9), "Running …");
        assert_eq!(join(vec![(Cow::Borrowed("👨‍👩‍👧👨‍👩‍👧"), true)], 3), "👨‍👩‍👧…");
        assert_eq!(join(vec![(Cow::Borrowed("👨‍👩‍👧👨‍👩‍👧"), true)], 2), "…");
    }

    #[test]
    fn the_live_line_names_the_most_pressing_background_work() {
        let said = |action: Option<(&'static str, ActivityState)>, busy: Busy| match live(
            action.map(|(label, state)| (Cow::Borrowed(label), state)),
            busy,
        ) {
            Say::Live { clauses, state, tab } => {
                (clauses.into_iter().map(|(text, _)| text.into_owned()).collect(), Some(state), tab)
            }
            Say::Nothing => (Vec::new(), None, None),
        };
        let busy = |agents, scripts, shells| Busy { agents, scripts, shells, ..Busy::default() };
        assert_eq!(
            said(Some(("Thinking", ActivityState::Thinking)), busy(0, 0, 0)),
            (vec!["Thinking".to_owned()], Some(ActivityState::Thinking), None)
        );
        assert_eq!(
            said(Some(("Reading", ActivityState::Reading)), busy(3, 1, 1)),
            (vec!["Reading".to_owned(), "3 agents".to_owned()], Some(ActivityState::Reading), Some("subagents"))
        );
        assert_eq!(
            said(Some(("Starting agent", ActivityState::Agents { agent_count: 1 })), busy(4, 0, 0)),
            (
                vec!["Starting agent".to_owned(), "4 agents".to_owned()],
                Some(ActivityState::Agents { agent_count: 4 }),
                Some("subagents"),
            )
        );
        assert_eq!(
            said(None, busy(1, 2, 0)),
            (vec!["Waiting for 1 agent".to_owned()], Some(ActivityState::Agents { agent_count: 1 }), Some("subagents"))
        );
        assert_eq!(
            said(None, busy(0, 2, 1)),
            (vec!["2 scripts running".to_owned()], Some(ActivityState::Running), Some("jobs"))
        );
        assert_eq!(
            said(None, Busy { images: 1, videos: 1, ..Busy::default() }),
            (vec!["2 jobs running".to_owned()], Some(ActivityState::Running), Some("jobs"))
        );
        assert_eq!(
            said(None, busy(0, 0, 1)),
            (vec!["1 shell running".to_owned()], Some(ActivityState::Running), Some("shell"))
        );
        assert!(matches!(live(None, busy(0, 0, 0)), Say::Nothing));
    }
}
