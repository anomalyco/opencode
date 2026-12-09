//! A transcript's rows, projected a span of messages at a time. A span starts at a prompt the
//! turn before it can't run past ([`boundary`]), so its rows depend only on its own messages,\
//! the run under way where it starts ([`run_at`]) and the prompts that begin the next span:
//! [`super::projection`] keeps the spans of a long transcript and projects only the ones that
//! changed, newest first.

use std::collections::BTreeSet;
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::model::{self, InboxItem, Message, Transcript};

use super::{
    RowContent, RowSpec, TurnMeta, UserShells, delivery, dividers, entries_in, interrupted,
    prompt_images_in, prompts_join, rhythm, turn_cache,
};
use crate::TimelineHost;
use crate::compaction::Run;
use crate::detail::{Detail, Placement, notice_placement};
use crate::turns::{self, Entry};

/// Pre-spaced row chunks (`Rc<[RowSpec]>`) and per-turn `(start, end, live)` metadata emitted by
/// [`project`].
#[derive(Default)]
pub(super) struct SpanOut {
    pub chunks: Vec<Rc<[RowSpec]>>,
    pub turns: Vec<TurnMeta>,
}

impl SpanOut {
    pub fn flatten(self) -> Vec<RowSpec> {
        let total = self.chunks.iter().map(|c| c.len()).sum();
        let mut out = Vec::with_capacity(total);
        let turns = &self.turns;
        for chunk in self.chunks {
            out.extend(chunk.iter().cloned().map(|mut r| {
                match &mut r.content {
                    RowContent::Turn { start, end, detail, .. } => {
                        if let Ok(i) = turns.binary_search_by_key(start, |m| m.start) {
                            *end = turns[i].end;
                            detail.live = turns[i].live;
                            detail.shimmers &= turns[i].live;
                        }
                    }
                    RowContent::ToolImages { start, end, .. } => {
                        if let Ok(i) = turns.binary_search_by_key(start, |m| m.start) {
                            *end = turns[i].end;
                        }
                    }
                    _ => {}
                }
                r
            }));
        }
        out
    }

    pub fn shift_by(&mut self, by: usize) {
        for chunk in &mut self.chunks {
            *chunk = chunk.iter().map(|r| super::projection::shifted(r, by)).collect::<Vec<_>>().into();
        }
        for tm in &mut self.turns {
            tm.start += by;
            tm.end += by;
        }
    }
}

pub(super) struct SpanBuilder {
    chunks: Vec<Rc<[RowSpec]>>,
    chunks_rows: usize,
    pub pending: Vec<RowSpec>,
    shell_gaps: Vec<(usize, usize, f32)>,
    turns: Vec<TurnMeta>,
    tiles: bool,
}

impl SpanBuilder {
    fn new(tiles: bool) -> Self {
        Self {
            chunks: Vec::new(),
            chunks_rows: 0,
            pending: Vec::new(),
            shell_gaps: Vec::new(),
            turns: Vec::new(),
            tiles,
        }
    }

    fn len(&self) -> usize {
        self.chunks_rows + self.pending.len()
    }

    fn is_empty(&self) -> bool {
        self.chunks_rows == 0 && self.pending.is_empty()
    }

    fn has_prior(&self) -> bool {
        self.chunks_rows > 0
    }

    fn push(&mut self, row: RowSpec) {
        self.pending.push(row);
    }

    pub fn push_turn(&mut self, meta: TurnMeta) {
        self.turns.push(meta);
    }

    pub fn push_chunk(&mut self, chunk: Rc<[RowSpec]>) {
        if !chunk.is_empty() {
            self.chunks_rows += chunk.len();
            self.chunks.push(chunk);
        }
    }

    pub fn flush_pending(&mut self, t: &Transcript) {
        if self.pending.is_empty() {
            self.shell_gaps.clear();
            return;
        }
        space_shells(&mut self.pending, std::mem::take(&mut self.shell_gaps));
        dividers::pair_switches(t, &mut self.pending);
        dividers::stack(t, &mut self.pending);
        rhythm::space(t, self.tiles, &mut self.pending);
        if !self.pending.is_empty() {
            let chunk: Rc<[RowSpec]> = std::mem::take(&mut self.pending).into();
            self.chunks_rows += chunk.len();
            self.chunks.push(chunk);
        }
    }

    fn tail_at(&self, t: &Transcript, first: usize) -> usize {
        let spacer = |r: &RowSpec| match &r.content {
            RowContent::TurnDiff { .. } | RowContent::Compaction { .. } => true,
            RowContent::Notice { message, .. } => matches!(&t.messages[*message as usize], Message::Notice(n) if crate::turn_errors::is_divider(n)),
            _ => false,
        };
        let min_p = first.saturating_sub(self.chunks_rows);
        let mut at = self.pending.len();
        while at > min_p && spacer(&self.pending[at - 1]) {
            at -= 1;
        }
        at
    }

    fn bump_shells(&mut self, at_in_pending: usize, by: usize) {
        for g in self.shell_gaps.iter_mut().filter(|g| g.0 >= at_in_pending) {
            g.0 += by;
        }
    }

    fn tail_extra(&self, t: &Transcript, at_in_pending: usize) -> f32 {
        let rev = self.pending[..at_in_pending]
            .iter()
            .rev()
            .chain(self.chunks.iter().rev().flat_map(|c| c.iter().rev()));
        rhythm::tail_extra_iter(t, self.tiles, rev)
    }

    fn finish(mut self, t: &Transcript) -> SpanOut {
        self.flush_pending(t);
        SpanOut { chunks: self.chunks, turns: self.turns }
    }
}

/// Explicit state of the turn steps currently accumulating inside [`project`].
#[derive(Default)]
enum TurnBuild<'a> {
    #[default]
    Idle,
    Shell {
        start: usize,
        steps: Vec<Entry<'a>>,
    },
    Assistant {
        start: usize,
        prefix_end: usize,
        steps: Vec<Entry<'a>>,
    },
}

impl<'a> TurnBuild<'a> {
    fn is_open(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    fn prefix_range(&self) -> Range<usize> {
        match self {
            Self::Assistant { start, prefix_end, .. } => *start..*prefix_end,
            Self::Idle | Self::Shell { .. } => 0..0,
        }
    }

    fn steps(&self) -> &[Entry<'a>] {
        match self {
            Self::Idle => &[],
            Self::Shell { steps, .. } | Self::Assistant { steps, .. } => steps,
        }
    }

    fn has_live_step_since_idle(&self, messages: &[Message], executing: bool) -> bool {
        // Transcripts without a trailing `NoticeKind::Idle` (paged/restored/fixture turns) keep
        // completed or errored steps permanently settled while preserving inter-step liveness for
        // active server executions (`packages/session-ui/src/timeline/turn-phase-machine.ts:15,57`).
        let shell_live = |failed: bool, step: &model::Assistant| {
            !failed
                && step.completed.is_none()
                && !step.has_error()
                && step.parts.iter().any(|p| matches!(p, model::Part::Tool(t) if matches!(t.status, model::ToolStatus::Running | model::ToolStatus::Pending)))
        };
        let shell_failed = match self {
            Self::Shell { start, .. } => matches!(messages.get(*start), Some(Message::Note { failed: true, .. })),
            Self::Idle | Self::Assistant { .. } => false,
        };
        let is_shell = matches!(self, Self::Shell { .. });
        for e in self.steps().iter().rev() {
            match e {
                Entry::Step(a) => return if is_shell { shell_live(shell_failed, a) } else { assistant_step_live(a, executing) },
                Entry::Idle => return false,
                Entry::Notice(_) | Entry::Skip => {}
            }
        }
        for m in messages[self.prefix_range()].iter().rev() {
            match m {
                Message::Assistant(a) => return assistant_step_live(a, executing),
                Message::Note { failed, step, .. } => return shell_live(*failed, step),
                Message::Notice(n) if n.kind == model::NoticeKind::Idle => return false,
                _ => {}
            }
        }
        false
    }

    fn push(&mut self, start_if_idle: usize, entry: Entry<'a>) {
        match self {
            Self::Idle => {
                *self = Self::Assistant { start: start_if_idle, prefix_end: start_if_idle, steps: vec![entry] };
            }
            Self::Shell { steps, .. } | Self::Assistant { steps, .. } => steps.push(entry),
        }
    }

    fn push_if_open(&mut self, entry: Entry<'a>) {
        if let Self::Shell { steps, .. } | Self::Assistant { steps, .. } = self {
            steps.push(entry);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn flush<S: TimelineHost>(
        &mut self,
        s: &S,
        t: &Transcript,
        out: &mut SpanBuilder,
        end: usize,
        live: bool,
        detail: &Detail,
        script_diffs: bool,
        flatten_cm: bool,
        turn_diffs: bool,
    ) {
        match std::mem::take(self) {
            Self::Idle => {}
            Self::Shell { start, steps } => {
                turn_cache::rows(s, t, out, &steps, start, start, end, live, detail, script_diffs, flatten_cm, turn_diffs);
            }
            Self::Assistant { start, prefix_end, steps } => {
                turn_cache::rows(s, t, out, &steps, prefix_end, start, end, live, detail, script_diffs, flatten_cm, turn_diffs);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn flush_extended<S: TimelineHost>(
        &mut self,
        s: &S,
        t: &Transcript,
        out: &mut SpanBuilder,
        extra: Vec<Entry<'a>>,
        end: usize,
        live: bool,
        detail: &Detail,
        script_diffs: bool,
        flatten_cm: bool,
        turn_diffs: bool,
    ) {
        match std::mem::take(self) {
            Self::Idle => {}
            Self::Shell { start, mut steps } => {
                steps.extend(extra);
                turn_cache::rows(s, t, out, &steps, start, start, end, live, detail, script_diffs, flatten_cm, turn_diffs);
            }
            Self::Assistant { start, prefix_end, mut steps } => {
                steps.extend(extra);
                turn_cache::rows(s, t, out, &steps, prefix_end, start, end, live, detail, script_diffs, flatten_cm, turn_diffs);
            }
        }
    }
}

/// What a projection reads from the host, read once for all its spans.
pub(super) struct Inputs<'a> {
    /// The session's run (`TimelineHost::run_state`), whose turn the last span's tail is.
    pub busy: bool,
    /// Whether this session's own server execution is active (`TimelineHost::is_session_executing`).
    pub executing: bool,
    /// Whether this session's own last turn can still stream or hold a live trailing thought
    /// (false when reverted, preparing, awaiting only detached subagents, or blocked on user wait/retry).
    pub turn_busy: bool,
    pub stopped: bool,
    /// A staged revert's boundary: it hides its message, all after it and the waiting steers.
    pub revert: Option<&'a str>,
    /// The messages shown: those before the revert's boundary.
    pub shown: usize,
    pub pending: Vec<&'a InboxItem>,
    pub queued: Option<&'a str>,
    /// The message Working and the turn's footer belong to.
    pub actions: Option<usize>,
    pub runs_off: bool,
    pub older: bool,
    pub detail: Detail,
    pub turn_diffs: bool,
    pub full_codemode: bool,
    pub flatten_code_mode: bool,
    pub timeline_tiles: bool,
}

impl<'a> Inputs<'a> {
    pub fn read<S: TimelineHost>(s: &'a S, t: &Transcript) -> Inputs<'a> {
        let run = s.run_state(&t.session);
        let busy = run.is_running();
        let executing = s.is_session_executing(&t.session);
        let stopped = run.stopped();
        let revert = s.session_revert(&t.session);
        let shown = t.visible_len(revert);
        // A later prompt or shell note owns the tail; the previous reply already has its settled
        // footer (`packages/session-ui/src/timeline-next/projection.ts`, per-turn `turnRows`).
        // Notices, compaction and Changed files do not start a new turn.
        let last_turn = t.messages[..shown].iter().rposition(|m| matches!(m, Message::Assistant(_) | Message::User { .. } | Message::Note { .. }));
        let last_assistant = last_turn.filter(|&i| matches!(t.messages[i], Message::Assistant(_)));
        // A steer the transcript already has is a prompt, not Pending, however late the inbox
        // learns it was delivered: it shows once, under its key, as the turn it starts runs.
        let delivered = |id: &str| t.messages[..shown].iter().rev().take(DELIVERED).any(|m| matches!(m, Message::User { id: u, .. } if u == id));
        let pending = if revert.is_some() { Vec::new() } else { s.inbox_for(&t.session).map(|i| i.steering().filter(|i| !delivered(&i.id)).collect()).unwrap_or_default() };
        // Working, or a compaction waiting to start, sits between the last prompt and the steers.
        let queued = if revert.is_none() { s.queued_compaction(&t.session) } else { None };
        // A new session's first prompt has no reply above it yet, and Working (or Interrupted if
        // stopped before the first reply arrives) shows under it all the same.
        let actions = last_assistant.or_else(|| ((busy || stopped) && revert.is_none() && shown > 0).then(|| last_turn.unwrap_or(shown - 1)));
        let detail = s.timeline_detail();
        let blocked_thinking = matches!(
            run.activity(),
            Some(crate::run_state::LiveActivity::WaitingUser(_) | crate::run_state::LiveActivity::Retrying)
        );
        let turn_busy = busy
            && revert.is_none()
            && s.working_label_for(&t.session).is_none()
            && s.subagents_awaited(&t.session) == 0
            && !(blocked_thinking && turns::ends_in_thought(&t.messages[..shown], &detail, executing));
        Inputs {
            busy,
            executing,
            turn_busy,
            stopped,
            revert,
            shown,
            pending,
            queued,
            actions,
            runs_off: actions.is_some() || queued.is_some(),
            // Not the session's start while older messages remain to land above.
            older: s.more_above(&t.session),
            detail,
            turn_diffs: s.turn_diffs(),
            full_codemode: s.full_codemode(&t.session),
            flatten_code_mode: s.flatten_code_mode(),
            timeline_tiles: s.timeline_tiles(),
        }
    }
}

/// How far back from the transcript's end a waiting steer is looked for among its prompts.
const DELIVERED: usize = 400;

/// Whether a span can start at prompt `c` of `messages`: the first of its run of prompts, after
/// a message no run of prompts takes in (`delivery::end`), and with no job report after its run,
/// which the turn before it would claim.
pub(super) fn boundary(messages: &[Message], c: usize) -> bool {
    let default_detail = Detail::default();
    let job = |m: Option<&Message>| matches!(m, Some(Message::Notice(model::Notice { kind: model::NoticeKind::Job { .. }, .. })));
    c > 0
        && matches!(messages.get(c), Some(Message::User { .. }))
        && !matches!(messages[c - 1], Message::User { .. })
        && !job(Some(&messages[c - 1]))
        && !job(messages.get(delivery::end(0..0, &[], messages, c, &default_detail)))
}

/// The run under way where message `c` starts (`execution`): its first prompt since the last run
/// ended, and the files its steps changed since.
pub(super) fn run_at(messages: &[Message], c: usize) -> Option<(String, BTreeSet<String>)> {
    let first = run_start(messages, c)?;
    let Message::User { id, .. } = &messages[first] else { return None };
    let files = messages[first..c].iter().filter_map(|m| match m {
        Message::Assistant(a) => Some(a.changed().iter().cloned()),
        _ => None,
    }).flatten().collect();
    Some((id.clone(), files))
}

/// Where the run under way at message `c` started: its first prompt since the last run ended.
fn run_start(messages: &[Message], c: usize) -> Option<usize> {
    let from = messages[..c].iter().rposition(|m| matches!(m, Message::Notice(n) if n.kind == model::NoticeKind::Idle)).map_or(0, |i| i + 1);
    (from..c).find(|&i| matches!(messages[i], Message::User { .. }))
}

/// What keys the run's tail's fades (`RowContent::TurnTail`): the first prompt of the run turn
/// `turn` belongs to, so a steer delivered mid-run (a new turn, the same run) keeps Working
/// fading on its tracks, while a new run lands at once. A shell command's turn is its own.
fn run_key(messages: &[Message], turn: &str) -> String {
    let at = messages.iter().rposition(|m| matches!(m, Message::User { id, .. } if id == turn));
    match at.and_then(|at| run_start(messages, at + 1)).map(|i| &messages[i]) {
        Some(Message::User { id, .. }) => id.clone(),
        _ => turn.to_owned(),
    }
}

/// A turn whose tail isn't placed yet: its key (its last prompt, else its first message), its
/// first row, its last reply with words, its last assistant step, and whether its last step was
/// interrupted.
struct Open {
    turn: String,
    first: usize,
    reply: Option<usize>,
    last_step: Option<usize>,
    aborted: bool,
}

/// The rows of messages `range` of `t`, spaced among themselves. A span that isn't the `last`
/// ends where the next starts ([`boundary`]): the turn before it ends there, and what follows the
/// transcript's end (the run's tail, the waiting steers) is the last span's.
pub(super) fn project<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, range: Range<usize>, last: bool) -> SpanOut {
    let mut out = SpanBuilder::new(inp.timeline_tiles);
    let shown = inp.shown;
    let messages = &t.messages[..shown];
    let mut user_shells = UserShells::new(messages);
    let detail = &inp.detail;
    let script_diffs = inp.full_codemode;
    let flatten_cm = inp.flatten_code_mode;
    let turn_diffs = inp.turn_diffs;
    // Rows stand above a span that doesn't start the transcript.
    let base = range.start > 0;
    let older = inp.older || base;
    let mut turn_build = TurnBuild::Idle;
    // The run under way (`execution`): its first prompt and the files its steps changed.
    let mut run = if base { run_at(messages, range.start) } else { None };
    let mut open = Open {
        turn: messages.get(range.start).map_or_else(String::new, |m| m.id().to_owned()),
        first: 0,
        reply: None,
        last_step: None,
        aborted: false,
    };
    let mut at = messages[range.clone()].iter().enumerate().map(|(i, m)| (range.start + i, m)).peekable();
    while let Some((mi, m)) = at.next() {
        match m {
            Message::Assistant(a) => {
                // A reply doesn't join a shell command's turn.
                if matches!(turn_build, TurnBuild::Shell { .. }) {
                    turn_build.flush(s, t, &mut out, mi, false, detail, script_diffs, flatten_cm, turn_diffs);
                }
                if matches!(turn_build, TurnBuild::Idle)
                    && let Some(hit) = turn_cache::prefix(
                        s,
                        t,
                        mi,
                        range.end,
                        detail,
                        script_diffs,
                        flatten_cm,
                        turn_diffs,
                        run.as_mut().filter(|_| turn_diffs).map(|r| &mut r.1),
                    )
                {
                    if let Some(ls) = hit.last_step {
                        open.last_step = Some(ls);
                    }
                    if let Some(lr) = hit.last_reply {
                        open.reply = Some(lr);
                    }
                    open.aborted = hit.aborted;
                    turn_build = TurnBuild::Assistant { start: mi, prefix_end: hit.cursor, steps: Vec::new() };
                    let skip = hit.cursor - mi - 1;
                    if skip > 0 {
                        let _ = at.nth(skip - 1);
                    }
                    continue;
                }
                if let Some(r) = &mut run {
                    r.1.extend(a.changed().iter().cloned());
                }
                open.last_step = Some(mi);
                let step_aborted = a.failure().is_some_and(|f| interrupted(&f.kind));
                if super::parts::last_reply_text(m).is_some() {
                    open.reply = Some(mi);
                }
                open.aborted = step_aborted;
                turn_build.push(mi, Entry::Step(a));
                // Steps after an interrupted one (the run went on after a stop) sit under an
                // Interrupted divider: the user stopped the turn, so the timeline confirms it
                // whatever the setting (`timeline-next/projection.ts`'s `turnRows`).
                if step_aborted && matches!(messages.get(mi + 1), Some(Message::Assistant(_))) {
                    turn_build.flush(s, t, &mut out, mi + 1, false, detail, script_diffs, flatten_cm, turn_diffs);
                    out.push(RowSpec { key: format!("d-{}", a.id), content: RowContent::TurnDivider(Run::default()), streaming: false, under: 0.0, divider: None });
                    open.reply = None;
                    open.aborted = false;
                }
            }
            // A run ends: with Changed files on, the files it changed list after its work.
            Message::Notice(n) if n.kind == model::NoticeKind::Idle => match run.take().filter(|r| turn_diffs && !r.1.is_empty()) {
                Some((from, files)) => {
                    turn_build.flush(s, t, &mut out, mi, false, detail, script_diffs, flatten_cm, turn_diffs);
                    out.push(RowSpec {
                        key: format!("td-{}", n.id),
                        content: RowContent::TurnDiff {
                            from,
                            detail: Box::new(super::TurnDiffDetail { idle: mi as u32, pt: 16.0, files: files.into_iter().collect() }),
                        },
                        streaming: false,
                        under: 0.0,
                        divider: None,
                    });
                }
                None => turn_build.push_if_open(Entry::Idle),
            },
            Message::Notice(n) if user_shells.echoes(n) => {
                turn_build.push_if_open(Entry::Skip);
            }
            Message::Notice(n) if turn_build.is_open() || crate::detail::notice_folds(n, detail) => {
                match notice_placement(n, detail) {
                    _ if crate::detail::notice_folds(n, detail) => {
                        turn_build.push(mi, Entry::Notice(n));
                    }
                    Placement::Hidden => turn_build.push_if_open(Entry::Skip),
                    _ => {
                        turn_build.flush(s, t, &mut out, mi, false, detail, script_diffs, flatten_cm, turn_diffs);
                        let pt = if crate::turn_errors::is_divider(n) { 0.0 } else { rhythm::NOTICE_PT };
                        out.push(RowSpec { key: format!("n-{}", n.id), content: RowContent::Notice { message: mi as u32, alongside: None, from: None, run: Run::default(), pt }, streaming: false, under: 0.0, divider: None });
                    }
                }
            }
            Message::Notice(n) => {
                if notice_placement(n, detail) == Placement::Separate {
                    let pt = if crate::turn_errors::is_divider(n) { 0.0 } else { rhythm::NOTICE_PT };
                    out.push(RowSpec { key: format!("n-{}", n.id), content: RowContent::Notice { message: mi as u32, alongside: None, from: None, run: Run::default(), pt }, streaming: false, under: 0.0, divider: None });
                }
            }
            Message::User { id, .. } => {
                run.get_or_insert_with(|| (id.clone(), Default::default()));
                let end = delivery::end(turn_build.prefix_range(), turn_build.steps(), messages, mi, detail);
                let extra = if turn_build.is_open() { entries_in(messages, &messages[mi..end], detail) } else { Vec::new() };
                turn_build.flush_extended(s, t, &mut out, extra, end, false, detail, script_diffs, flatten_cm, turn_diffs);
                seal(s, t, &mut out, &open);
                let has_prior = out.has_prior();
                delivery::rows(&mut out.pending, has_prior, messages, mi..end, older, detail, inp.pending.first().copied().filter(|_| !inp.runs_off));
                // The turn is its last prompt's: a steer joining a run of prompts opens its own.
                let turn = messages[mi..end].iter().rev().find_map(|m| match m {
                    Message::User { id, .. } => Some(id.clone()),
                    _ => None,
                });
                open = Open { turn: turn.unwrap_or_else(|| id.clone()), first: out.len(), reply: None, last_step: None, aborted: false };
                while at.next_if(|(i, _)| *i < end).is_some() {}
            }
            Message::Note { id, step, .. } => {
                turn_build.flush(s, t, &mut out, mi, false, detail, script_diffs, flatten_cm, turn_diffs);
                seal(s, t, &mut out, &open);
                open = Open { turn: id.clone(), first: out.len(), reply: None, last_step: None, aborted: false };
                let gap = if out.is_empty() && !base { 8.0 } else { 16.0 };
                out.shell_gaps.push((out.pending.len(), mi, gap));
                turn_build = TurnBuild::Shell { start: mi, steps: vec![Entry::Step(step)] };
            }
            Message::Compaction(c) => {
                turn_build.flush(s, t, &mut out, mi, false, detail, script_diffs, flatten_cm, turn_diffs);
                for piece in crate::compaction::pieces(c) {
                    out.push(RowSpec { key: piece.key(&c.id), content: RowContent::Compaction { message: mi as u32, piece, run: Run::default() }, streaming: false, under: 0.0, divider: None });
                }
            }
        }
    }
    if !last {
        // The next span's first prompt ends this span's turn, as it would mid-transcript.
        let end = delivery::end(turn_build.prefix_range(), turn_build.steps(), messages, range.end, detail);
        let extra = if turn_build.is_open() { entries_in(messages, &messages[range.end..end], detail) } else { Vec::new() };
        turn_build.flush_extended(s, t, &mut out, extra, end, false, detail, script_diffs, flatten_cm, turn_diffs);
        seal(s, t, &mut out, &open);
        return out.finish(t);
    }
    let had_open_turn = turn_build.is_open();
    let trailing_live = inp.turn_busy
        && turn_build.has_live_step_since_idle(messages, inp.executing);
    turn_build.flush(s, t, &mut out, shown, trailing_live, detail, script_diffs, flatten_cm, turn_diffs);
    // Background shells and subagents that came back wait, each a notice of its own, in the
    // order the server admitted them (`visibleTimelineMessages`): above the run's tail, where
    // each lands as it is delivered, under the same key.
    let notices: Vec<RowSpec> = match s.inbox_for(&t.session) {
        Some(i) if inp.revert.is_none() => i.waiting_notices()
            .filter(|n| !user_shells.echoes(n) && notice_placement(n, detail) != Placement::Hidden)
            .map(|n| {
                let subagent = matches!(n.kind, opencode_kit::model::NoticeKind::Finished(ref f) if f.subagent);
                RowSpec { key: turns::notice_row_key(n, detail), content: RowContent::PendingNotice(Box::from(n.id.as_str()), subagent, rhythm::NOTICE_PT), streaming: false, under: 0.0, divider: None }
            })
            .collect(),
        _ => Vec::new(),
    };
    let waits = !notices.is_empty();
    match inp.actions {
        Some(last) => {
            let has_pending_work = !inp.pending.is_empty()
                || inp.queued.is_some()
                || inp.executing
                || s.session_waiting(&t.session).is_some()
                || s.working_label_for(&t.session).is_some()
                || s.subagents_awaited(&t.session) > 0;
            let assistant_settled = !has_pending_work
                && matches!(&messages[last], Message::Assistant(a) if {
                    let idle_after = messages[last + 1..].iter().any(|m| matches!(m, Message::Notice(n) if n.kind == model::NoticeKind::Idle));
                    idle_after || !assistant_step_live(a, inp.executing)
                });
            let tail_busy = inp.busy && inp.revert.is_none() && !assistant_settled;
            let at = out.tail_at(t, open.first);
            let reports = notices.len();
            out.bump_shells(at, reports + 1);
            out.pending.splice(at..at, notices);
            let at = at + reports;
            let tail = out.tail_extra(t, at);
            out.pending.insert(at, RowSpec {
                key: format!("tail-{}", open.turn),
                content: RowContent::TurnTail {
                    reply: open.reply,
                    anchor: last,
                    detail: Box::new(super::TurnTailDetail {
                        run: run_key(messages, &open.turn).into_boxed_str(),
                        tail,
                        busy: tail_busy,
                    }),
                },
                streaming: false,
                under: 0.0,
                divider: None,
            });
            if let Some(RowSpec { content: RowContent::TurnDiff { detail, .. }, .. }) = out.pending.get_mut(at + 1) {
                let text = open.reply.and_then(|i| super::parts::last_reply_text(&t.messages[i]));
                let interrupted = !tail_busy && (inp.stopped || crate::run_state::aborted(&t.messages[last]));
                let sources = !tail_busy && open.reply.is_some_and(|i| super::parts::sources_of(s, t, i).is_some());
                let footer = super::tail::lane_footer(text, open.reply.is_some(), interrupted, sources);
                let lane_h = (tail + crate::working::LANE).max(footer);
                detail.pt = (detail.pt - (lane_h - footer).max(0.0)).max(0.0);
            }
        }
        None => {
            seal(s, t, &mut out, &open);
            out.pending.extend(notices);
        }
    }
    if let Some(id) = inp.queued {
        out.push(RowSpec { key: format!("cmpq-{id}"), content: RowContent::CompactionQueued(Run::default()), streaming: false, under: 0.0, divider: None });
    }
    let mut prev = match messages.last() {
        Some(Message::User { text, .. }) if !had_open_turn && !inp.runs_off && !waits => Some(text.as_str()),
        _ => None,
    };
    let pending = &inp.pending;
    for (k, item) in pending.iter().enumerate() {
        let above = prev.is_some_and(|x| prompts_join(x, item));
        let below = pending.get(k + 1).is_some_and(|n| prompts_join(&item.text, n));
        let has_prior = out.has_prior();
        let top = prompt_images_in(&mut out.pending, &item.id, older || has_prior, above);
        if !item.text.trim().is_empty()
            || !model::user_comments(&item.id).is_empty()
            || !super::attachments::any(&item.id)
        {
            out.push(RowSpec { key: format!("u-{}", item.id), content: RowContent::Pending { id: item.id.clone(), above, below, top }, streaming: false, under: 0.0, divider: None });
        }
        prev = Some(&item.text);
    }
    if !pending.is_empty() {
        out.push(RowSpec {
            key: format!("pending-footer-{}", t.session),
            content: RowContent::PendingFooter,
            streaming: false,
            under: 0.0,
            divider: None,
        });
    }
    out.finish(t)
}

fn assistant_step_live(a: &model::Assistant, executing: bool) -> bool {
    (!a.has_error() || a.retry().is_some())
        && !a.failure().is_some_and(|f| crate::timeline::interrupted(&f.kind))
        && (a.completed.is_none() || executing)
}

/// Seals turn `open`: a finished turn with a reply or interruption ends in its settled footer
/// (`RowContent::TurnFooter`) under its work (`tail_at`), keeping the `tail-{turn}` key it had
/// while running so it stays where it stood.
fn seal<S: TimelineHost>(s: &S, t: &Transcript, out: &mut SpanBuilder, open: &Open) {
    if open.reply.is_none() && !open.aborted {
        return;
    }
    let at = out.tail_at(t, open.first);
    out.bump_shells(at, 1);
    let anchor = open.reply.or(open.last_step).unwrap_or(0);
    let sources = !open.aborted && open.reply.is_some_and(|i| super::parts::sources_of(s, t, i).is_some());
    out.pending.insert(at, RowSpec {
        key: format!("tail-{}", open.turn),
        content: RowContent::TurnFooter { reply: open.reply, anchor, interrupted: open.aborted, sources },
        streaming: false,
        under: 0.0,
        divider: None,
    });
}

/// Each shell command's turn takes the room Desktop's TurnGap gives it.
fn space_shells(out: &mut [RowSpec], gaps: Vec<(usize, usize, f32)>) {
    for (at, mi, gap) in gaps {
        if let Some(RowSpec { content: RowContent::Turn { start, pt, .. }, .. }) = out.get_mut(at)
            && *start == mi
        {
            *pt = gap;
        }
    }
}