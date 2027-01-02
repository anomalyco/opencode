//! What a session's run is doing, read in one place: the turn's tail (Working's words, Move to
//! background, Copy and Interrupted) asks [`TimelineHost::run_state`] rather than each part
//! keeping its own busy, stopped and blocking predicates, so they never disagree. A stopped run
//! can't show Move to background, and a finished one can't show Working.

use opencode_kit::model::{Assistant, Message, Part, Retry, ToolStatus, Transcript};

use crate::TimelineHost;
use crate::working::Waiting;

/// A session's run, as its turn's tail shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionRunState {
    /// Nothing runs, and the last turn ended as it should.
    Idle,
    /// The run is active with this activity.
    Running(LiveActivity),
    /// The user pressed Stop and the server hasn't confirmed it yet: the turn reads as
    /// interrupted, and what the server still sends about the run changes nothing in its tail.
    Stopping,
    /// The run was stopped.
    Interrupted,
}

/// What a running turn is doing, as its status line says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LiveActivity {
    Working,
    /// The host's words while it starts the session ("Creating worktree", Desktop's
    /// `PreparingSession` status line).
    Preparing(&'static str),
    /// The turn ends in the thoughts the model is writing (`working::thinking`): the live
    /// thought row stands at the end of the turn in place of the status line wherever thinking
    /// shows (`turns::live_thinking_shows`).
    Thinking,
    /// The step's last call is a running shell command.
    WaitingShell,
    /// The step's last call is a running Code Mode script the run can move to the background.
    WaitingScript,
    /// The run waits on its foreground subagents: the step's last calls. A `background: true`
    /// launch never counts.
    WaitingSubagents { count: usize },
    /// The run waits on the user (a permission or a question).
    WaitingUser(Waiting),
    /// The server will try the failed step again (`open_retry`).
    Retrying,
}

impl LiveActivity {
    /// The status line's words (`timeline-next/status.ts`'s `timelineStatus`): Working unless
    /// the turn thinks or waits on the user, on a shell command or on its subagents. A script and
    /// a retry read as Working (the retry's countdown stands beside it, `tail::status_row`).
    pub fn words(self) -> &'static str {
        match self {
            LiveActivity::Preparing(words) => words,
            LiveActivity::Thinking => opencode_i18n::t!("ui.sessionTurn.status.thinking"),
            LiveActivity::WaitingUser(Waiting::Approval) => opencode_i18n::t!("session.timeline.status.waitingApproval"),
            LiveActivity::WaitingUser(Waiting::Answer) => opencode_i18n::t!("session.timeline.status.waitingAnswer"),
            LiveActivity::WaitingShell => opencode_i18n::t!("session.timeline.status.waitingShell"),
            LiveActivity::WaitingSubagents { count: 1 } => opencode_i18n::t!("rune.session.status.waitingSubagent"),
            LiveActivity::WaitingSubagents { count: 2.. } => opencode_i18n::t!("rune.session.status.waitingSubagents"),
            LiveActivity::Working | LiveActivity::WaitingScript | LiveActivity::WaitingSubagents { count: 0 } | LiveActivity::Retrying => {
                opencode_i18n::t!("session.timeline.status.working")
            }
        }
    }
}

impl SessionRunState {
    pub fn is_running(self) -> bool {
        matches!(self, SessionRunState::Running(_))
    }
    pub fn activity(self) -> Option<LiveActivity> {
        match self {
            SessionRunState::Running(activity) => Some(activity),
            _ => None,
        }
    }
    /// The user stopped the run, confirmed or not.
    pub fn stopped(self) -> bool {
        matches!(self, SessionRunState::Stopping | SessionRunState::Interrupted)
    }
}

/// What the last turn's tail shows: the status line while the run works, then the reply's
/// footer, Copy and its meta, led by Interrupted when the run was stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TurnTailState {
    Live(LiveActivity),
    Completed,
    Interrupted,
}

impl TurnTailState {
    /// The tail of a turn whose anchor message is `message`: `busy`, the lane is the run's.
    /// An aborted turn or a stop on record wins over `busy`: inbox work waiting for the resumed
    /// run keeps the session busy, but the stopped turn stays interrupted until the new turn opens.
    pub fn of(run: SessionRunState, busy: bool, message: &Message) -> TurnTailState {
        if aborted(message) || run.stopped() {
            return TurnTailState::Interrupted;
        }
        if busy {
            return TurnTailState::Live(run.activity().unwrap_or(LiveActivity::Working));
        }
        TurnTailState::Completed
    }
    /// The status line's activity while it shows: `None` while a live thought row stands in for
    /// it (`LiveActivity::Thinking` is only produced when thinking isn't hidden).
    pub fn status(self) -> Option<LiveActivity> {
        match self {
            TurnTailState::Live(a) => Some(a),
            _ => None,
        }
    }
}

/// Whether `message` is a step the user stopped (`timeline::interrupted`).
pub fn aborted(message: &Message) -> bool {
    matches!(message, Message::Assistant(a) if a.failure().is_some_and(|f| crate::timeline::interrupted(&f.kind)))
}

/// The tail's prompt (or first message) and latest step. A delivered steer or
/// shell note starts another turn even if the previous step is still open.
pub fn current_step<'a>(t: &'a Transcript, revert: Option<&str>) -> Option<(&'a str, &'a Assistant)> {
    let end = t.visible_len(revert);
    let start = t.prev_turn_boundary_before(end).unwrap_or(0);
    let last = t.messages[start..end].iter().rev().find(|m| {
        !matches!(m, Message::Notice(n) if !matches!(n.kind, opencode_kit::model::NoticeKind::Idle(_)))
    });
    match last {
        Some(Message::Assistant(a)) if a.completed.is_none() && (!a.has_error() || a.retry().is_some()) => {
            Some((t.messages[start].id(), a))
        }
        _ => None,
    }
}

/// The retry the server waits on in the current visible turn.
pub fn open_retry<'a>(t: &'a Transcript, revert: Option<&str>) -> Option<&'a Retry> {
    current_step(t, revert)?.1.retry()
}

mod ops {
    use opencode_kit::model::Transcript;

    use crate::TimelineHost;
    use crate::detail::Detail;
    use crate::working::{Waiting, Working};

    pub(super) trait RunStateOps: 'static {
        fn timeline_detail(&self) -> Detail;
        fn working_state(&self) -> &Working;
        fn session_revert(&self, session: &str) -> Option<&str>;
        fn is_session_executing(&self, session: &str) -> bool;
        fn turn_diffs(&self) -> bool;
        fn flatten_code_mode(&self) -> bool;
        fn is_session_stopped(&self, session: &str) -> bool;
        fn is_session_live(&self, session: &str) -> bool;
        fn timeline_busy(&self, t: &Transcript) -> bool;
        fn working_label_for(&self, session: &str) -> Option<&'static str>;
        fn session_waiting(&self, session: &str) -> Option<Waiting>;
        fn working_thinking(&self, session: &str) -> bool;
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript));
    }

    const _: Option<&dyn RunStateOps> = None;

    impl<S: TimelineHost> RunStateOps for S {
        fn timeline_detail(&self) -> Detail { <S as TimelineHost>::timeline_detail(self) }
        fn working_state(&self) -> &Working { <S as TimelineHost>::working_state(self) }
        fn session_revert(&self, session: &str) -> Option<&str> { <S as TimelineHost>::session_revert(self, session) }
        fn is_session_executing(&self, session: &str) -> bool { <S as TimelineHost>::is_session_executing(self, session) }
        fn turn_diffs(&self) -> bool { <S as TimelineHost>::turn_diffs(self) }
        fn flatten_code_mode(&self) -> bool { <S as TimelineHost>::flatten_code_mode(self) }
        fn is_session_stopped(&self, session: &str) -> bool { <S as TimelineHost>::is_session_stopped(self, session) }
        fn is_session_live(&self, session: &str) -> bool { <S as TimelineHost>::is_session_live(self, session) }
        fn timeline_busy(&self, t: &Transcript) -> bool { <S as TimelineHost>::timeline_busy(self, t) }
        fn working_label_for(&self, session: &str) -> Option<&'static str> { <S as TimelineHost>::working_label_for(self, session) }
        fn session_waiting(&self, session: &str) -> Option<Waiting> { <S as TimelineHost>::session_waiting(self, session) }
        fn working_thinking(&self, session: &str) -> bool { crate::working::thinking(self, session) }
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) { let _ = <S as TimelineHost>::with_transcript(self, session, f); }
    }
}

#[inline]
fn with_transcript<R>(
    s: &dyn ops::RunStateOps,
    session: &str,
    f: impl FnOnce(&Transcript) -> R,
) -> Option<R> {
    let mut out = None;
    let mut f = Some(f);
    s.visit_transcript(session, &mut |t| {
        if let Some(f) = f.take() {
            out = Some(f(t));
        }
    });
    out
}

#[inline(never)]
fn derive_in(s: &dyn ops::RunStateOps, session: &str) -> SessionRunState {
    match derive_raw_in(s, session) {
        SessionRunState::Running(raw) => {
            let detail = s.timeline_detail();
            derive_steady(session, raw, &detail, s.working_state(), &|| thought_folded_in_group_in(s, session, &detail))
        }
        run => run,
    }
}

/// [`TimelineHost::run_state`] from what any host knows: whether the session is live and
/// stopped, and its transcript. A running session's activity is the one its status line shows,
/// held steady over a quick back-and-forth (`working::Steady`).
#[inline]
pub fn derive<S: TimelineHost>(s: &S, session: &str) -> SessionRunState { derive_in(s, session) }

#[inline(never)]
fn derive_steady(
    session: &str,
    raw: LiveActivity,
    detail: &crate::detail::Detail,
    working: &crate::working::Working,
    is_thought_folded: &dyn Fn() -> bool,
) -> SessionRunState {
    let separate = detail.placement(crate::detail::Category::Thinking) == crate::detail::Placement::Separate;
    let holds = working.steady.borrow().holds_thinking(session, raw, separate);
    let thought_folded = holds && is_thought_folded();
    SessionRunState::Running(working.steady.borrow().read(session, raw, separate, thought_folded))
}

#[inline(never)]
fn thought_folded_in_group_in(s: &dyn ops::RunStateOps, session: &str, detail: &crate::detail::Detail) -> bool {
    if detail.placement(crate::detail::Category::Thinking) != crate::detail::Placement::Grouped
        || s.session_revert(session).is_some()
    {
        return false;
    }
    let executing = s.is_session_executing(session);
    with_transcript(s, session, |t| {
        thought_folded_in_transcript(
            session,
            t,
            detail,
            executing,
            &|| s.turn_diffs(),
            &|| s.flatten_code_mode(),
        )
    }) == Some(true)
}

/// Whether the active unended run's latest thought folded into a mixed activity group
/// (`Explored ...`) rather than settling onto its own visible `Thought` row (`turns::view::group`).
#[inline]
pub(crate) fn thought_folded_in_group<S: TimelineHost>(s: &S, session: &str, detail: &crate::detail::Detail) -> bool { thought_folded_in_group_in(s, session, detail) }

#[inline(never)]
fn thought_folded_in_transcript(
    session: &str,
    t: &Transcript,
    detail: &crate::detail::Detail,
    executing: bool,
    turn_diffs: &dyn Fn() -> bool,
    flatten_code_mode: &dyn Fn() -> bool,
) -> bool {
    use crate::turns::{Block, Step, all_thoughts};
    with_last_turn_blocks(session, t, detail, executing, turn_diffs, flatten_code_mode, |blocks| {
        blocks.iter().rev().find_map(|b| match b {
            Block::Group { steps, .. } if steps.iter().any(|st| matches!(st, Step::Thought { .. })) => Some(!all_thoughts(steps)),
            Block::Thought { .. } => Some(false),
            _ => None,
        }).unwrap_or(true)
    }).unwrap_or(false)
}

/// Keeps a thought the reader opened open as a call starts right after it: the call folds the
/// thought's own row into an activity group, which would otherwise mount shut over the words being
/// read and drop the timeline to its end. Only the call's start joins them, so a group the reader
/// shuts afterwards stays shut.
#[inline]
pub fn keep_thought_open<S: TimelineHost>(s: &mut S, session: &str) {
    if s.expanded().is_empty() { return; }
    let Some((thought, group)) = joined_thought(s, session) else { return };
    let expanded = s.expanded_mut();
    if expanded.contains(&thought) && expanded.get(&group).is_none() {
        expanded.insert_for(Some(session), group);
    }
}

/// The disclosure keys of the thoughts the turn's last call directly follows and of the group
/// holding both, while that call ends the turn.
#[inline(never)]
fn joined_thought(s: &dyn ops::RunStateOps, session: &str) -> Option<(String, String)> {
    use crate::turns::{Block, Step};
    let detail = s.timeline_detail();
    if detail.placement(crate::detail::Category::Thinking) != crate::detail::Placement::Grouped { return None; }
    let executing = s.is_session_executing(session);
    with_transcript(s, session, |t| {
        with_last_turn_blocks(session, t, &detail, executing, &|| s.turn_diffs(), &|| s.flatten_code_mode(), |blocks| {
            let Some(Block::Group { key, steps, .. }) = blocks.last() else { return None };
            let (call, before) = steps.split_last()?;
            call.tool_ref()?;
            // Thoughts in a row share the first one's disclosure.
            let Step::Thought { msg, index, .. } = before.iter().rev().take_while(|st| matches!(st, Step::Thought { .. })).last()? else { return None };
            Some((crate::disclosure::with_thought_key(msg, *index, str::to_owned), key.clone()))
        })
    })??
}

/// The rows of `t`'s last turn; `None` while it holds no thought.
#[inline(never)]
fn with_last_turn_blocks<R>(
    session: &str,
    t: &Transcript,
    detail: &crate::detail::Detail,
    executing: bool,
    turn_diffs: &dyn Fn() -> bool,
    flatten_code_mode: &dyn Fn() -> bool,
    f: impl FnOnce(&[crate::turns::Block<'_>]) -> R,
) -> Option<R> {
    use crate::detail::{Placement, notice_placement};
    use crate::turns::{Entry, fold_with_flags, step_halted};
    use opencode_kit::model::NoticeKind;
    let start = t.messages.iter().enumerate().rposition(|(i, m)| match m {
        Message::User { .. } | Message::Note { .. } | Message::Compaction(_) => true,
        Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_)) => turn_diffs() && t.messages[..i].iter().rev()
            .take_while(|m| !matches!(m, Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_))))
            .any(|m| matches!(m, Message::Assistant(a) if !a.changed().is_empty())),
        Message::Notice(n) => !crate::timeline::echoes_user_shell(n, &t.messages) && !crate::detail::notice_folds(n, detail) && notice_placement(n, detail) != Placement::Hidden,
        Message::Assistant(_) => aborted(m) && matches!(t.messages.get(i + 1), Some(Message::Assistant(_))),
    }).map_or(0, |i| i + 1);
    let turn = &t.messages[start..];
    if !turn.iter().any(|m| matches!(m, Message::Assistant(a) if a.parts.iter().any(|p| matches!(p, Part::Reasoning { .. })))) {
        return None;
    }
    let entries = crate::timeline::entries_in(&t.messages, turn, detail);
    let live = entries.iter().rev().find_map(|e| match e {
        Entry::Step(a) => Some(!step_halted(a) && (a.completed.is_none() || executing)),
        Entry::Idle => Some(false),
        Entry::Notice(_) | Entry::Skip => None,
    }).unwrap_or(false);
    let blocks = fold_with_flags((session, start), &entries, live, detail, flatten_code_mode());
    Some(f(&blocks))
}

#[inline(never)]
fn derive_raw_in(s: &dyn ops::RunStateOps, session: &str) -> SessionRunState {
    // A stop on record wins over a run the server still reports: what it sends about the run
    // until it confirms changes nothing in the tail. A new run or prompt forgets the stop.
    if s.is_session_stopped(session) {
        return SessionRunState::Interrupted;
    }
    if s.is_session_live(session) || with_transcript(s, session, |t| s.timeline_busy(t)) == Some(true) {
        return SessionRunState::Running(activity(s, session));
    }
    let revert = s.session_revert(session);
    if with_transcript(s, session, |t| trailing_aborted(t, revert)) == Some(true) {
        SessionRunState::Interrupted
    } else {
        SessionRunState::Idle
    }
}

/// [`derive`] as the run reads this instant, before the status line holds it steady.
#[inline]
pub fn derive_raw<S: TimelineHost>(s: &S, session: &str) -> SessionRunState { derive_raw_in(s, session) }

#[inline(never)]
fn trailing_aborted(t: &Transcript, revert: Option<&str>) -> bool {
    let visible = &t.messages[..t.visible_len(revert)];
    visible.iter().rev().find(|m| !matches!(m, Message::Notice(_))).is_some_and(aborted)
}

/// What a live session's turn is doing.
#[inline(never)]
fn activity(s: &dyn ops::RunStateOps, session: &str) -> LiveActivity {
    if let Some(words) = s.working_label_for(session) {
        return LiveActivity::Preparing(words);
    }
    if let Some(w) = s.session_waiting(session) {
        return LiveActivity::WaitingUser(w);
    }
    let thinking = || s.working_thinking(session);
    let executing = || s.is_session_executing(session);
    with_transcript(s, session, |t| {
        step_activity_in(current_step(t, s.session_revert(session)).map(|(_, a)| a), &thinking, &executing)
    }).unwrap_or_else(|| step_activity_in(None, &thinking, &executing))
}

#[inline(never)]
fn step_activity_in(
    current: Option<&Assistant>,
    thinking: &dyn Fn() -> bool,
    executing: &dyn Fn() -> bool,
) -> LiveActivity {
    // Rate-limit / provider retries beat Thinking so a reasoning step waiting to retry always
    // shows its countdown beside Working.
    if current.and_then(Assistant::retry).is_some() {
        return LiveActivity::Retrying;
    }
    if thinking() {
        return LiveActivity::Thinking;
    }
    // The call the turn's last step ends on while it runs, and how many foreground subagents
    // run there: a foreground subagent holds its turn as a shell command does. A subagent
    // launched with `background: true` returns at once and never holds it.
    if !executing() { return LiveActivity::Working; }
    let step = current.and_then(|a| {
        // Match `timelineStatus` (`packages/session-ui/src/timeline-next/status.ts:31-38`, `opencode#67350`):
        // report `WaitingShell` if any active tool part is a shell or a running `execute` with an active inner shell.
        if a.parts.iter().any(is_waiting_shell) {
            return Some((Call::Shell, 0));
        }
        let last = a.parts.last().and_then(running)?;
        let subagents = a.parts.iter().filter(|p| matches!(running(p), Some(Call::Subagent))).count();
        Some((last, subagents))
    });
    match step {
        Some((Call::Shell, _)) => LiveActivity::WaitingShell,
        Some((Call::Script, _)) => LiveActivity::WaitingScript,
        Some((Call::Subagent, count)) => LiveActivity::WaitingSubagents { count },
        Some((Call::Other, _)) | None => LiveActivity::Working,
    }
}

/// A running call, by what it holds its turn on.
enum Call {
    Shell,
    Script,
    Subagent,
    Other,
}

/// Matches `isWaitingShell` (`packages/session-ui/src/timeline-next/status.ts:10-16`, `opencode#67350`).
fn is_waiting_shell(p: &Part) -> bool {
    let Part::Tool(t) = p else { return false };
    if !matches!(t.status, ToolStatus::Running | ToolStatus::Pending) {
        return false;
    }
    if crate::activity::rules::current_name(&t.name) == "shell" {
        return true;
    }
    t.name == "execute"
        && t.status == ToolStatus::Running
        && t.payload.summary().execute().is_some_and(|e| e.has_running_shell)
}

fn running(p: &Part) -> Option<Call> {
    let Part::Tool(t) = p else { return None };
    if !matches!(t.status, ToolStatus::Running | ToolStatus::Pending) {
        return None;
    }
    let sum = t.payload.summary();
    Some(match crate::activity::rules::current_name(&t.name) {
        "shell" => Call::Shell,
        "subagent" if sum.input.input_background == Some(true) => return None,
        "subagent" => Call::Subagent,
        "execute" if sum.meta_background == Some(true) => Call::Script,
        _ => Call::Other,
    })
}
