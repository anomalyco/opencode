//! The running-work list's machine, as Desktop's `shell-panel-machine.ts`: shut, open on the
//! list, or open on one shell, whose phase runs from running through ending (it left the
//! running list and the panel waits to hear how) to ended (exited, timed out or killed). Stops
//! in flight are shared by the list's rows and the shell panel. `step` returns the effects
//! (`stop.run`, `ended.load`, timers, the shown shell's output reads) for the caller to run.

use std::collections::BTreeMap;

use crate::shells::tail::{self, Tail, TailEffect, TailEvent};
use crate::shells::Shell;

type SameScope<'a> = dyn Fn(&str, &str) -> bool + 'a;

/// A Stop that hasn't settled by then counts as failed (`SHELL_STOP_TIMEOUT_MS`).
pub const STOP_TIMEOUT_MS: i64 = 10_000;
/// How long a shown shell that left the list waits to hear how it ended (`SHELL_END_TIMEOUT_MS`).
pub const END_TIMEOUT_MS: i64 = 5_000;

/// How many of a session's background jobs are image and video generations; the rest are scripts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaCount {
    pub images: usize,
    pub videos: usize,
}

/// Localized parts of the activity capsule's label ("2 subagents · 1 script · 1 shell").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub subagents: String,
    /// The background jobs' count, named for what they are: scripts, images, videos, or jobs
    /// when they are mixed.
    pub jobs: String,
    pub shells: String,
    pub between: String,
    pub label: String,
}

/// Formats the localized subagent, background job and shell counts, the separator between them,
/// and the combined accessible label: each group joins the rest via `session.activity.summary`,
/// omitting empty groups (`activitySummary` in `packages/app/src/runtime/i18n/language.tsx`).
/// `media` says how many of the `jobs` are image and video generations.
pub fn summary(subs: usize, jobs: usize, media: MediaCount, sh: usize) -> Summary {
    let subagents = opencode_i18n::plural!("session.activity.subagents", subs);
    let scripts = match media {
        MediaCount { images: 0, videos: 0 } => opencode_i18n::plural!("session.activity.scripts", jobs),
        MediaCount { images, videos: 0 } if images >= jobs => opencode_i18n::plural!("session.activity.images", jobs),
        MediaCount { images: 0, videos } if videos >= jobs => opencode_i18n::plural!("session.activity.videos", jobs),
        _ => opencode_i18n::plural!("session.activity.jobs", jobs),
    };
    let shells = opencode_i18n::plural!("session.activity.shells", sh);
    // The summary's words between its two counts, in the language's order.
    let template = opencode_i18n::t!("session.activity.summary", subagents = "\u{1}", shells = "\u{2}");
    let between = template.split(['\u{1}', '\u{2}']).nth(1).unwrap_or("").trim().to_owned();
    let groups = [(subs, &subagents), (jobs, &scripts), (sh, &shells)];
    let label = groups.iter().rev().filter(|(n, _)| *n > 0).fold(String::new(), |rest, (_, group)| {
        if rest.is_empty() {
            (*group).clone()
        } else {
            opencode_i18n::t!("session.activity.summary", subagents = (*group).clone(), shells = rest).to_string()
        }
    });
    Summary { subagents, jobs: scripts, shells, between, label }
}

/// Which kind of running work an activity list row represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Subagent,
    Script,
    /// A running image generation, cancelled by its job id as a script is.
    Image,
    /// A running video generation, cancelled by its job id as a script is.
    Video,
    Shell,
}

/// How a shell ended (`ShellEnd`): `completed` freezes its run time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct End {
    pub status: EndStatus,
    pub exit: Option<i64>,
    pub completed: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndStatus {
    Exited,
    Timeout,
    Killed,
}

/// What `GET /api/shell/:id` says of a shell that left the list (`ShellEndInfo`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EndInfo {
    pub status: EndStatus,
    pub exit: Option<i64>,
    pub completed: Option<i64>,
}

/// `ShellPanelPhase`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Running,
    Ending { attempt: u64 },
    Ended(End),
}

/// How a shown background script ended (`completed` freezes its run time).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptEnd {
    pub status: ScriptEndStatus,
    pub completed: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptEndStatus {
    Completed,
    Failed,
    Stopped,
}

/// Lifecycle phase of the shown background script detail panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptPhase {
    Running,
    Ended(ScriptEnd),
}

/// `ShellPanelState`, less what Rune keeps elsewhere (focus moves, the capsule's fade-in),
/// extended with [`Panel::Script`] for background Code Mode script drill-in.
/// `back_lit`: Back holds the menu's highlight, focus having moved there, until the pointer
/// leaves it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Panel {
    #[default]
    Closed,
    List,
    Shell { shell: Shell, phase: Phase, back_lit: bool, tail: Tail },
    Script { script: crate::jobs::Script, code: String, phase: ScriptPhase, back_lit: bool },
}

/// The machine: the panel, the counter its attempts come from, and the Stops in flight keyed by
/// unique attempt (`stopping_entries`: `(scope, key)`, where `key` is a shell's id, a script's job
/// id, or a subagent's session). `stopping` stays synchronized with every key that still has at
/// least one in-flight attempt for callers reading `.keys()`. `armed`: the row whose Stop was
/// pressed once and waits for a second press to confirm, with when (ms).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Activity {
    pub panel: Panel,
    pub panel_scope: String,
    pub panel_attempt: u64,
    issued: u64,
    pub stopping: BTreeMap<String, u64>,
    pub stopping_entries: BTreeMap<u64, (String, String)>,
    pub armed: Option<(String, i64)>,
}

/// What runs in the background now (`ShellPanelWork`): row keys.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Work {
    pub enabled: bool,
    pub subagents: Vec<String>,
    /// Running background jobs' ids: Code Mode scripts and image and video generations.
    pub jobs: Vec<String>,
    pub shells: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    WorkSynced { scope: String, now: i64 },
    Toggled(bool),
    Selected(Shell),
    ScriptSelected { script: crate::jobs::Script, code: String, now: i64 },
    ScriptEnded { id: String, status: ScriptEndStatus, completed: i64 },
    Back,
    StopRequested { key: String, kind: Kind },
    StopSettled { scope: String, attempt: u64, stopped: bool, now: i64 },
    StopTimedOut { attempt: u64 },
    EndedSettled { scope: String, attempt: u64, info: Option<EndInfo>, now: i64 },
    EndedTimedOut { attempt: u64, now: i64 },
    /// The pointer left Back.
    BackLeft,
    Tail { scope: String, panel_attempt: u64, event: TailEvent },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Timer {
    Stopping,
    Ending,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    RunStop { attempt: u64, key: String, kind: Kind },
    LoadEnded { attempt: u64, id: String },
    TimerStart { attempt: u64, timer: Timer },
    /// `None` cancels every timer.
    TimerCancel(Option<u64>),
    Tail(TailEffect),
}

impl Activity {
    pub fn is_open(&self) -> bool {
        !matches!(self.panel, Panel::Closed)
    }

    /// Whether the panel is drilled into a shell or background script detail view.
    pub fn is_detail(&self) -> bool {
        matches!(self.panel, Panel::Shell { .. } | Panel::Script { .. })
    }

    /// The shown shell, its phase, and the output read so far.
    pub fn shown(&self) -> Option<(&Shell, Phase, &tail::Text, bool)> {
        match &self.panel {
            Panel::Shell { shell, phase, tail, back_lit } => Some((shell, *phase, tail.text(), *back_lit)),
            _ => None,
        }
    }

    /// The shown background script, its phase, and its normalized code preview.
    pub fn shown_script(&self) -> Option<(&crate::jobs::Script, ScriptPhase, &str, bool)> {
        match &self.panel {
            Panel::Script { script, code, phase, back_lit } => Some((script, *phase, code.as_str(), *back_lit)),
            _ => None,
        }
    }

    /// Whether a stop for `key` is currently in flight in `scope`.
    #[inline]
    pub fn is_stopping_in(&self, scope: &str, key: &str, same: impl Fn(&str, &str) -> bool) -> bool {
        self.is_stopping_in_dyn(scope, key, &same)
    }

    #[inline(never)]
    fn is_stopping_in_dyn(&self, scope: &str, key: &str, same: &SameScope<'_>) -> bool {
        self.stopping_entries.values().any(|(s, k)| k == key && same(s, scope))
    }
}

/// A shell that ended while its panel is open still counts until the list closes
/// (`selectShellPanelView`'s `held`).
pub fn held(state: &Activity, work: &Work) -> bool {
    matches!(&state.panel, Panel::Shell { shell, .. } if !work.shells.contains(&shell.id))
}

/// A background script that ended while its detail panel is open still counts until the list closes.
pub fn held_script(state: &Activity, work: &Work) -> bool {
    matches!(&state.panel, Panel::Script { script, .. } if !work.jobs.contains(&script.id))
}

/// `transitionShellPanel`.
#[inline]
pub fn step(
    state: Activity,
    event: Event,
    work: &Work,
    scope: &str,
    same_scope: impl Fn(&str, &str) -> bool,
) -> (Activity, Vec<Effect>) {
    step_dyn(state, event, work, scope, &same_scope)
}

#[inline(never)]
fn step_dyn(
    state: Activity,
    event: Event,
    work: &Work,
    scope: &str,
    same_scope: &SameScope<'_>,
) -> (Activity, Vec<Effect>) {
    let before = tail_running(&state);
    let (mut next, mut effects) = transition(state, event, work, scope, same_scope);
    // Output stops polling once the shown shell leaves the running list; its final read lands.
    let after = tail_running(&next);
    if before != after
        && after.is_some()
        && let Panel::Shell { tail, .. } = &mut next.panel
    {
        let (t, e) = tail::step(std::mem::replace(tail, Tail::Complete { text: Default::default() }), TailEvent::Running(after == Some(true)));
        *tail = t;
        effects.extend(e.into_iter().map(Effect::Tail));
    }
    (next, effects)
}

#[inline(never)]
fn transition(
    state: Activity,
    event: Event,
    work: &Work,
    scope: &str,
    same_scope: &SameScope<'_>,
) -> (Activity, Vec<Effect>) {
    match event {
        Event::WorkSynced { scope: sync_scope, now } => work_synced(state, work, &sync_scope, now, same_scope),
        Event::StopRequested { key, kind } => request_stop(state, key, kind, work, scope, same_scope),
        Event::StopSettled { scope: reply_scope, attempt, stopped, now } => {
            settle_stop(state, attempt, Some((&reply_scope, stopped, now)), work, scope, same_scope)
        }
        Event::StopTimedOut { attempt } => settle_stop(state, attempt, None, work, scope, same_scope),
        Event::Toggled(false) if state.panel == Panel::Closed => (state, Vec::new()),
        Event::Toggled(false) => close(state),
        Event::Toggled(true) if state.panel != Panel::Closed || !work.enabled || count(work) == 0 => (state, Vec::new()),
        Event::Toggled(true) => {
            let issued = state.issued + 1;
            (Activity { panel: Panel::List, panel_scope: scope.to_owned(), panel_attempt: issued, issued, ..state }, Vec::new())
        }
        Event::Selected(shell) => {
            let mut effects = leave(&state);
            let panel_attempt = state.issued + 1;
            let running = state.is_stopping_in_dyn(scope, &shell.id, same_scope) || work.shells.contains(&shell.id);
            let (tail, reads) = tail::start(running);
            effects.extend(reads.into_iter().map(Effect::Tail));
            // Keep `panel_attempt` distinct from `Ending::attempt` so cancelling the end lookup
            // timer does not also drop the panel's pending tail read timer.
            let (issued, phase) = if running {
                (panel_attempt, Phase::Running)
            } else {
                let end_attempt = panel_attempt + 1;
                effects.extend(ending(end_attempt, &shell.id));
                (end_attempt, Phase::Ending { attempt: end_attempt })
            };
            (
                Activity {
                    panel: Panel::Shell { shell, phase, back_lit: true, tail },
                    panel_scope: scope.to_owned(),
                    panel_attempt,
                    issued,
                    armed: None,
                    ..state
                },
                effects,
            )
        }
        Event::ScriptSelected { script, code, now } => {
            let issued = state.issued + 1;
            let effects = leave(&state);
            let running = state.is_stopping_in_dyn(scope, &script.id, same_scope) || work.jobs.contains(&script.id);
            let phase = if running {
                ScriptPhase::Running
            } else {
                ScriptPhase::Ended(ScriptEnd { status: ScriptEndStatus::Completed, completed: now.max(script.started) })
            };
            (
                Activity {
                    panel: Panel::Script { script, code, phase, back_lit: true },
                    panel_scope: scope.to_owned(),
                    panel_attempt: issued,
                    issued,
                    armed: None,
                    ..state
                },
                effects,
            )
        }
        Event::ScriptEnded { id, status, completed } => {
            if !same_scope(&state.panel_scope, scope) {
                return (state, Vec::new());
            }
            match state.panel {
                Panel::Script { script, code, phase: ScriptPhase::Running, back_lit } if script.id == id => {
                    let end = ScriptEnd { status, completed: completed.max(script.started) };
                    (Activity { panel: Panel::Script { script, code, phase: ScriptPhase::Ended(end), back_lit }, ..state }, Vec::new())
                }
                panel => (Activity { panel, ..state }, Vec::new()),
            }
        }
        Event::Back => match state.panel {
            Panel::Shell { .. } | Panel::Script { .. } if count(work) == 0 => close(state),
            Panel::Shell { .. } | Panel::Script { .. } => {
                let issued = state.issued + 1;
                let effects = leave(&state);
                (Activity { panel: Panel::List, panel_scope: scope.to_owned(), panel_attempt: issued, issued, armed: None, ..state }, effects)
            }
            _ => (state, Vec::new()),
        },
        Event::EndedSettled { scope: reply_scope, attempt, info, now } => {
            ended(state, attempt, Some((&reply_scope, info)), now, same_scope)
        }
        Event::EndedTimedOut { attempt, now } => ended(state, attempt, None, now, same_scope),
        Event::BackLeft => match state.panel {
            Panel::Shell { shell, phase, tail, .. } => (Activity { panel: Panel::Shell { shell, phase, back_lit: false, tail }, ..state }, Vec::new()),
            Panel::Script { script, code, phase, .. } => (Activity { panel: Panel::Script { script, code, phase, back_lit: false }, ..state }, Vec::new()),
            _ => (state, Vec::new()),
        },
        Event::Tail { scope: reply_scope, panel_attempt, event } => {
            if panel_attempt != state.panel_attempt || !same_scope(&state.panel_scope, &reply_scope) {
                return (state, Vec::new());
            }
            match state.panel {
                Panel::Shell { shell, phase, back_lit, tail } => {
                    let (tail, effects) = tail::step(tail, event);
                    (Activity { panel: Panel::Shell { shell, phase, back_lit, tail }, ..state }, effects.into_iter().map(Effect::Tail).collect())
                }
                _ => (state, Vec::new()),
            }
        }
    }
}

fn ended(
    state: Activity,
    a: u64,
    settled: Option<(&str, Option<EndInfo>)>,
    now: i64,
    same_scope: &SameScope<'_>,
) -> (Activity, Vec<Effect>) {
    if let Some((reply_scope, _)) = settled
        && !same_scope(&state.panel_scope, reply_scope)
    {
        return (state, Vec::new());
    }
    let info = settled.and_then(|(_, info)| info);
    match state.panel {
        Panel::Shell { shell, phase: Phase::Ending { attempt }, back_lit, tail } if attempt == a => {
            // Removing a running shell ends it as killed, and the server forgets it.
            let end = End { status: info.map_or(EndStatus::Killed, |i| i.status), exit: info.and_then(|i| i.exit), completed: info.and_then(|i| i.completed).unwrap_or(now) };
            (Activity { panel: Panel::Shell { shell, phase: Phase::Ended(end), back_lit, tail }, ..state }, vec![Effect::TimerCancel(Some(a))])
        }
        panel => (Activity { panel, ..state }, Vec::new()),
    }
}

fn work_synced(
    state: Activity,
    work: &Work,
    sync_scope: &str,
    now: i64,
    same_scope: &SameScope<'_>,
) -> (Activity, Vec<Effect>) {
    if state.is_open() && !same_scope(&state.panel_scope, sync_scope) {
        return close(state);
    }
    match &state.panel {
        Panel::Closed => (state, Vec::new()),
        Panel::List if active(&state, work) => (state, Vec::new()),
        Panel::List => close(state),
        Panel::Shell { .. } | Panel::Script { .. } if !work.enabled => close(state),
        // A shell being stopped waits for its Stop to report how it ended.
        Panel::Shell { shell, phase, .. }
            if *phase != Phase::Running || state.is_stopping_in_dyn(sync_scope, &shell.id, same_scope) || work.shells.contains(&shell.id) =>
        {
            (state, Vec::new())
        }
        Panel::Shell { .. } => to_ending(state),
        Panel::Script { script, phase, .. }
            if *phase != ScriptPhase::Running || state.is_stopping_in_dyn(sync_scope, &script.id, same_scope) || work.jobs.contains(&script.id) =>
        {
            (state, Vec::new())
        }
        Panel::Script { .. } => match state.panel {
            Panel::Script { script, code, back_lit, .. } => {
                let end = ScriptEnd { status: ScriptEndStatus::Completed, completed: now.max(script.started) };
                (Activity { panel: Panel::Script { script, code, phase: ScriptPhase::Ended(end), back_lit }, ..state }, Vec::new())
            }
            panel => (Activity { panel, ..state }, Vec::new()),
        },
    }
}

fn request_stop(
    state: Activity,
    key: String,
    kind: Kind,
    work: &Work,
    scope: &str,
    same_scope: &SameScope<'_>,
) -> (Activity, Vec<Effect>) {
    if state.is_open() && !same_scope(&state.panel_scope, scope) {
        return (state, Vec::new());
    }
    let stoppable = match kind {
        Kind::Subagent => work.subagents.contains(&key),
        Kind::Script | Kind::Image | Kind::Video => work.jobs.contains(&key),
        Kind::Shell => work.shells.contains(&key),
    };
    if state.is_stopping_in_dyn(scope, &key, same_scope) || !stoppable {
        return (state, Vec::new());
    }
    // A shown shell or script that already left the list is ending on its own; stopping it would report it stopped.
    if matches!(&state.panel, Panel::Shell { shell, phase, .. } if shell.id == key && *phase != Phase::Running)
        || matches!(&state.panel, Panel::Script { script, phase, .. } if script.id == key && *phase != ScriptPhase::Running)
    {
        return (state, Vec::new());
    }
    let issued = state.issued + 1;
    let mut stopping = state.stopping;
    stopping.insert(key.clone(), issued);
    let mut stopping_entries = state.stopping_entries;
    stopping_entries.insert(issued, (scope.to_owned(), key.clone()));
    (
        Activity { issued, stopping, stopping_entries, ..state },
        vec![Effect::RunStop { attempt: issued, key, kind }, Effect::TimerStart { attempt: issued, timer: Timer::Stopping }],
    )
}

/// A Stop settled (`Some((reply_scope, stopped, now))`) or timed out.
#[inline(never)]
fn settle_stop(
    state: Activity,
    attempt: u64,
    settled: Option<(&str, bool, i64)>,
    work: &Work,
    scope: &str,
    same_scope: &SameScope<'_>,
) -> (Activity, Vec<Effect>) {
    let matches = state
        .stopping_entries
        .get(&attempt)
        .is_some_and(|(ss, _)| settled.is_none_or(|(expected, _, _)| same_scope(ss, expected)));
    if !matches {
        return (state, Vec::new());
    }
    let mut stopping_entries = state.stopping_entries;
    let Some((stop_scope, key)) = stopping_entries.remove(&attempt) else {
        return (Activity { stopping_entries, ..state }, Vec::new());
    };
    let mut stopping = state.stopping;
    if let Some(other) = stopping_entries.iter().rev().find_map(|(&a, (_, k))| (*k == key).then_some(a)) {
        stopping.insert(key.clone(), other);
    } else {
        stopping.remove(&key);
    }
    let cancel = Effect::TimerCancel(Some(attempt));
    let same_panel = same_scope(&state.panel_scope, scope) && same_scope(&state.panel_scope, &stop_scope);
    let shown_shell = same_panel && matches!(&state.panel, Panel::Shell { shell, phase: Phase::Running, .. } if shell.id == key);
    let shown_script = same_panel && matches!(&state.panel, Panel::Script { script, phase: ScriptPhase::Running, .. } if script.id == key);
    let state = Activity { stopping, stopping_entries, ..state };
    if shown_script {
        if let Some((_, true, now)) = settled
            && let Panel::Script { script, code, back_lit, .. } = state.panel
        {
            let end = ScriptEnd { status: ScriptEndStatus::Stopped, completed: now.max(script.started) };
            return (Activity { panel: Panel::Script { script, code, phase: ScriptPhase::Ended(end), back_lit }, ..state }, vec![cancel]);
        }
        if work.jobs.contains(&key) {
            return (state, vec![cancel]);
        }
        if let Panel::Script { script, code, back_lit, .. } = state.panel {
            let completed = settled.map_or(script.started, |(_, _, now)| now.max(script.started));
            let end = ScriptEnd { status: ScriptEndStatus::Completed, completed };
            return (Activity { panel: Panel::Script { script, code, phase: ScriptPhase::Ended(end), back_lit }, ..state }, vec![cancel]);
        }
        return (state, vec![cancel]);
    }
    if !shown_shell {
        return (state, vec![cancel]);
    }
    if let Some((_, true, now)) = settled
        && let Panel::Shell { shell, back_lit, tail, .. } = state.panel
    {
        let end = End { status: EndStatus::Killed, exit: None, completed: now };
        return (Activity { panel: Panel::Shell { shell, phase: Phase::Ended(end), back_lit, tail }, ..state }, vec![cancel]);
    }
    // A Stop that failed leaves the shell running, unless it left the list meanwhile and ends on its own.
    if work.shells.contains(&key) {
        return (state, vec![cancel]);
    }
    let (state, mut effects) = to_ending(state);
    effects.insert(0, cancel);
    (state, effects)
}

fn to_ending(state: Activity) -> (Activity, Vec<Effect>) {
    let issued = state.issued + 1;
    match state.panel {
        Panel::Shell { shell, back_lit, tail, .. } => {
            let effects = ending(issued, &shell.id);
            (Activity { panel: Panel::Shell { shell, phase: Phase::Ending { attempt: issued }, back_lit, tail }, issued, ..state }, effects)
        }
        panel => (Activity { panel, ..state }, Vec::new()),
    }
}

/// The menu always opens on the list, and closing forgets the shell so nothing follows it while
/// the menu is shut. Stops in flight carry on.
fn close(state: Activity) -> (Activity, Vec<Effect>) {
    let effects = leave(&state);
    (Activity { panel: Panel::Closed, panel_scope: String::new(), panel_attempt: 0, issued: state.issued + 1, armed: None, ..state }, effects)
}

/// Leaving a view drops the shown shell's end lookup and pending tail timer.
fn leave(state: &Activity) -> Vec<Effect> {
    match &state.panel {
        Panel::Shell { phase: Phase::Ending { attempt }, .. } if state.panel_attempt != 0 && *attempt != state.panel_attempt => {
            vec![Effect::TimerCancel(Some(*attempt)), Effect::TimerCancel(Some(state.panel_attempt))]
        }
        Panel::Shell { phase: Phase::Ending { attempt }, .. } => vec![Effect::TimerCancel(Some(*attempt))],
        Panel::Shell { .. } if state.panel_attempt != 0 => vec![Effect::TimerCancel(Some(state.panel_attempt))],
        _ => Vec::new(),
    }
}

fn ending(attempt: u64, id: &str) -> Vec<Effect> {
    vec![Effect::LoadEnded { attempt, id: id.to_owned() }, Effect::TimerStart { attempt, timer: Timer::Ending }]
}

/// Whether the shown shell's output is followed as running (`tailRunning`), if one is shown.
fn tail_running(state: &Activity) -> Option<bool> {
    match &state.panel {
        Panel::Shell { phase, .. } => Some(*phase == Phase::Running),
        _ => None,
    }
}

fn active(state: &Activity, work: &Work) -> bool {
    work.enabled && count(work) + usize::from(held(state, work)) + usize::from(held_script(state, work)) > 0
}

fn count(work: &Work) -> usize {
    work.subagents.len() + work.jobs.len() + work.shells.len()
}
