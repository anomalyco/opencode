//! A transcript's rows, projected a span of messages at a time. A span starts at a prompt the
//! turn before it can't run past ([`boundary`]), so its rows depend only on its own messages,
//! the run under way where it starts ([`run_at`]) and the prompts that begin the next span:
//! [`super::projection`] keeps the spans of a long transcript and projects only the ones that
//! changed, newest first.

#[path = "span_project.rs"]
mod project_impl;

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::model::{self, Inbox, InboxItem, Message, Transcript};

use super::{RowContent, RowSpec, TurnMeta, delivery, dividers, rhythm, turn_cache};
use crate::TimelineHost;
use crate::detail::Detail;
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
                    RowContent::Turn {
                        start, end, detail, ..
                    } => {
                        if let Ok(i) = turns.binary_search_by_key(start, |m| m.start) {
                            *end = turns[i].end;
                            detail.live &= turns[i].live;
                            detail.shimmers &= turns[i].live;
                        }
                    }
                    RowContent::ToolImages { start, end, .. } => {
                        if let Ok(i) = turns.binary_search_by_key(&(*start as usize), |m| m.start) {
                            *end = turns[i].end as u32;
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
            *chunk = chunk
                .iter()
                .map(|r| super::projection::shifted(r, by))
                .collect::<Vec<_>>()
                .into();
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
    older: bool,
}

impl SpanBuilder {
    fn new(tiles: bool, older: bool) -> Self {
        Self {
            chunks: Vec::new(),
            chunks_rows: 0,
            pending: Vec::new(),
            shell_gaps: Vec::new(),
            turns: Vec::new(),
            tiles,
            older,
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

    pub fn flush_pending(&mut self, t: &Transcript, next: Option<&RowSpec>) {
        if self.pending.is_empty() {
            self.shell_gaps.clear();
            return;
        }
        let has_above = self.older || self.chunks_rows > 0;
        space_shells(&mut self.pending, std::mem::take(&mut self.shell_gaps));
        dividers::pair_switches(t, &mut self.pending);
        rhythm::insert_gaps(t, has_above, &mut self.pending, next);
        dividers::stack(t, &mut self.pending);
        rhythm::space(t, self.tiles, &mut self.pending);
        if !self.pending.is_empty() {
            let chunk: Rc<[RowSpec]> = std::mem::take(&mut self.pending).into();
            self.chunks_rows += chunk.len();
            self.chunks.push(chunk);
        }
    }

    /// Where a turn's tail goes: above the dividers, diffs and compactions that close the turn.
    /// A turn nothing has answered yet (`unanswered`) keeps its switches and compactions above the
    /// tail, and a running turn (`busy`) keeps compactions above `Working`.
    fn tail_at(&self, t: &Transcript, first: usize, unanswered: bool, busy: bool) -> usize {
        let spacer = |r: &RowSpec| match &r.content {
            RowContent::TurnDiff { .. } => true,
            RowContent::Compaction { .. } => !unanswered && !busy,
            RowContent::Notice { message, .. } => {
                !unanswered
                    && matches!(&t.messages[*message as usize], Message::Notice(n) if crate::turn_errors::is_divider(n))
            }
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
        self.flush_pending(t, None);
        SpanOut {
            chunks: self.chunks,
            turns: self.turns,
        }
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
            Self::Assistant {
                start, prefix_end, ..
            } => *start..*prefix_end,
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
                && step.parts.iter().any(|p| {
                    matches!(p, model::Part::Tool(t) if matches!(t.status, model::ToolStatus::Running | model::ToolStatus::Pending))
                })
        };
        let shell_failed = match self {
            Self::Shell { start, .. } => matches!(
                messages.get(*start),
                Some(Message::Note { failed: true, .. })
            ),
            Self::Idle | Self::Assistant { .. } => false,
        };
        let is_shell = matches!(self, Self::Shell { .. });
        for e in self.steps().iter().rev() {
            match e {
                Entry::Step(a) => {
                    return if is_shell {
                        shell_live(shell_failed, a)
                    } else {
                        project_impl::assistant_step_live(a, executing)
                    };
                }
                Entry::Idle => return false,
                Entry::Notice(_) | Entry::Skip => {}
            }
        }
        for m in messages[self.prefix_range()].iter().rev() {
            match m {
                Message::Assistant(a) => return project_impl::assistant_step_live(a, executing),
                Message::Note { failed, step, .. } => return shell_live(*failed, step),
                Message::Notice(n) if matches!(n.kind, model::NoticeKind::Idle(_)) => return false,
                _ => {}
            }
        }
        false
    }

    fn push(&mut self, start_if_idle: usize, entry: Entry<'a>) {
        match self {
            Self::Idle => {
                *self = Self::Assistant {
                    start: start_if_idle,
                    prefix_end: start_if_idle,
                    steps: vec![entry],
                };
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
    fn flush(
        &mut self,
        host: &turn_cache::TurnCacheHost<'_>,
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
                turn_cache::rows(
                    host,
                    t,
                    out,
                    &steps,
                    start,
                    start,
                    end,
                    live,
                    detail,
                    script_diffs,
                    flatten_cm,
                    turn_diffs,
                );
            }
            Self::Assistant {
                start,
                prefix_end,
                steps,
            } => {
                turn_cache::rows(
                    host,
                    t,
                    out,
                    &steps,
                    prefix_end,
                    start,
                    end,
                    live,
                    detail,
                    script_diffs,
                    flatten_cm,
                    turn_diffs,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn flush_extended(
        &mut self,
        host: &turn_cache::TurnCacheHost<'_>,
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
                turn_cache::rows(
                    host,
                    t,
                    out,
                    &steps,
                    start,
                    start,
                    end,
                    live,
                    detail,
                    script_diffs,
                    flatten_cm,
                    turn_diffs,
                );
            }
            Self::Assistant {
                start,
                prefix_end,
                mut steps,
            } => {
                steps.extend(extra);
                turn_cache::rows(
                    host,
                    t,
                    out,
                    &steps,
                    prefix_end,
                    start,
                    end,
                    live,
                    detail,
                    script_diffs,
                    flatten_cm,
                    turn_diffs,
                );
            }
        }
    }
}

/// Non-zero-packed message index (`idx + 1`), shrinking `Option<MsgIx>` from 16 B to 4 B.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub(super) struct MsgIx(NonZeroU32);

impl MsgIx {
    #[inline]
    pub(super) fn new(idx: usize) -> Option<Self> {
        u32::try_from(idx)
            .ok()?
            .checked_add(1)
            .and_then(NonZeroU32::new)
            .map(Self)
    }

    #[inline]
    pub(super) const fn get(self) -> usize {
        (self.0.get() - 1) as usize
    }

    #[inline]
    pub(super) const fn get_u32(self) -> u32 {
        self.0.get() - 1
    }
}

/// Bit-packed booleans for [`Inputs`] (10 flags in 2 bytes instead of 10 bytes).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(transparent)]
pub(super) struct InputFlags(u16);

impl InputFlags {
    const BUSY: u16 = 1 << 0;
    const EXECUTING: u16 = 1 << 1;
    const TURN_BUSY: u16 = 1 << 2;
    const STOPPED: u16 = 1 << 3;
    const RUNS_OFF: u16 = 1 << 4;
    const OLDER: u16 = 1 << 5;
    const TURN_DIFFS: u16 = 1 << 6;
    const FULL_CODEMODE: u16 = 1 << 7;
    const FLATTEN_CODE_MODE: u16 = 1 << 8;
    const TIMELINE_TILES: u16 = 1 << 9;

    #[inline]
    const fn has(self, bit: u16) -> bool {
        (self.0 & bit) != 0
    }
}

/// What a projection reads from the host, read once for all its spans.
pub(super) struct Inputs<'a> {
    /// A staged revert's boundary: it hides its message, all after it and the waiting steers.
    pub revert: Option<&'a str>,
    pub pending: Box<[&'a InboxItem]>,
    pub queued: Option<&'a str>,
    /// The messages shown: those before the revert's boundary (packed u32 so `Inputs` stays `<= 80 B`).
    shown_len: u32,
    /// Message index in `0..=shown` where a forked session diverges from its source session.
    fork_at: Option<MsgIx>,
    /// The message Working and the turn's footer belong to.
    pub actions: Option<MsgIx>,
    /// A tool-only turn needs a temporary footer until its hint disappears.
    pub hint_footer: Option<MsgIx>,
    pub flags: InputFlags,
    pub detail: Detail,
}

struct ReadRaw<'a> {
    run: crate::run_state::SessionRunState,
    executing: bool,
    revert: Option<&'a str>,
    fork: Option<(i64, Option<usize>)>,
    inbox: Option<&'a Inbox>,
    queued: Option<&'a str>,
    detail: Detail,
    working_idle: bool,
    more_above: bool,
    turn_diffs: bool,
    full_codemode: bool,
    flatten_code_mode: bool,
    timeline_tiles: bool,
    hint_turn: Option<&'a str>,
}

#[inline(never)]
fn build_inputs<'a>(t: &Transcript, raw: ReadRaw<'a>) -> Inputs<'a> {
    let busy = raw.run.is_running();
    let stopped = raw.run.stopped();
    let shown = t.visible_len(raw.revert);
    // A later prompt or shell note owns the tail; the previous reply already has its settled
    // footer (`packages/session-ui/src/timeline-next/projection.ts`, per-turn `turnRows`).
    // Notices, compaction and Changed files do not start a new turn.
    let last_turn = t.messages[..shown].iter().rposition(|m| {
        matches!(
            m,
            Message::Assistant(_) | Message::User { .. } | Message::Note { .. }
        )
    });
    let last_assistant = last_turn.filter(|&i| matches!(t.messages[i], Message::Assistant(_)));
    // A steer the transcript already has is a prompt, not Pending, however late the inbox
    // learns it was delivered: it shows once, under its key, as the turn it starts runs.
    let delivered = |id: &str| {
        t.hot_index_of(id).is_some_and(|i| {
            i < shown && shown - i <= DELIVERED && matches!(t.messages[i], Message::User { .. })
        })
    };
    let pending: Box<[&'a InboxItem]> = if raw.revert.is_some() {
        Box::default()
    } else {
        raw.inbox
            .map(|i| i.steering().filter(|i| !delivered(&i.id)).collect())
            .unwrap_or_default()
    };
    // A new session's first prompt has no reply above it yet, and Working (or Interrupted if
    // stopped before the first reply arrives) shows under it all the same.
    let actions = last_assistant
        .or_else(|| {
            ((busy || stopped) && raw.revert.is_none() && shown > 0)
                .then(|| last_turn.unwrap_or(shown - 1))
        })
        .and_then(MsgIx::new);
    let blocked_thinking = matches!(
        raw.run.activity(),
        Some(
            crate::run_state::LiveActivity::WaitingUser(_)
                | crate::run_state::LiveActivity::Retrying
        )
    );
    let turn_busy = busy
        && raw.revert.is_none()
        && raw.working_idle
        && !(blocked_thinking
            && turns::ends_in_thought(&t.messages[..shown], &raw.detail, raw.executing));
    let bits = u16::from(busy)
        | (u16::from(raw.executing) << 1)
        | (u16::from(turn_busy) << 2)
        | (u16::from(stopped) << 3)
        | (u16::from(actions.is_some() || raw.queued.is_some()) << 4)
        | (u16::from(raw.more_above) << 5)
        | (u16::from(raw.turn_diffs) << 6)
        | (u16::from(raw.full_codemode) << 7)
        | (u16::from(raw.flatten_code_mode) << 8)
        | (u16::from(raw.timeline_tiles) << 9);
    let hint_footer = raw
        .hint_turn
        .and_then(|turn| t.hot_index_of(turn))
        .filter(|&i| i < shown)
        .and_then(MsgIx::new);
    let fork_at = raw
        .fork
        .and_then(|(created, exact)| {
            exact
                .map(|k| k.min(shown))
                .or_else(|| super::fork_origin::divergence(&t.messages[..shown], created, raw.more_above))
        })
        .and_then(MsgIx::new);
    Inputs {
        revert: raw.revert,
        pending,
        queued: raw.queued,
        shown_len: u32::try_from(shown).unwrap_or(u32::MAX),
        fork_at,
        actions,
        hint_footer,
        flags: InputFlags(bits),
        detail: raw.detail,
    }
}

impl<'a> Inputs<'a> {
    #[inline]
    pub(super) const fn shown(&self) -> usize {
        self.shown_len as usize
    }
    #[inline]
    pub(super) fn fork_at(&self) -> Option<usize> {
        self.fork_at.map(MsgIx::get)
    }
    #[inline]
    pub(super) const fn busy(&self) -> bool {
        self.flags.has(InputFlags::BUSY)
    }
    #[inline]
    pub(super) const fn executing(&self) -> bool {
        self.flags.has(InputFlags::EXECUTING)
    }
    #[inline]
    pub(super) const fn turn_busy(&self) -> bool {
        self.flags.has(InputFlags::TURN_BUSY)
    }
    #[inline]
    pub(super) const fn stopped(&self) -> bool {
        self.flags.has(InputFlags::STOPPED)
    }
    #[inline]
    pub(super) const fn runs_off(&self) -> bool {
        self.flags.has(InputFlags::RUNS_OFF)
    }
    #[inline]
    pub(super) const fn older(&self) -> bool {
        self.flags.has(InputFlags::OLDER)
    }
    #[inline]
    pub(super) const fn turn_diffs(&self) -> bool {
        self.flags.has(InputFlags::TURN_DIFFS)
    }
    #[inline]
    pub(super) const fn full_codemode(&self) -> bool {
        self.flags.has(InputFlags::FULL_CODEMODE)
    }
    #[inline]
    pub(super) const fn flatten_code_mode(&self) -> bool {
        self.flags.has(InputFlags::FLATTEN_CODE_MODE)
    }
    #[inline]
    pub(super) const fn timeline_tiles(&self) -> bool {
        self.flags.has(InputFlags::TIMELINE_TILES)
    }

    #[inline]
    pub fn read<S: TimelineHost>(s: &'a S, t: &Transcript) -> Inputs<'a> { read_inputs(s, t) }
}

mod ops {
    use super::{Detail, Inbox, TimelineHost};
    use crate::run_state::SessionRunState;
    pub(super) trait ReadOps: 'static {
        fn run_state(&self, sid: &str) -> SessionRunState;
        fn revert(&self, sid: &str) -> Option<&str>;
        fn inbox(&self, sid: &str) -> Option<&Inbox>;
        fn queued(&self, sid: &str) -> Option<&str>;
        fn working_label(&self, sid: &str) -> Option<&'static str>;
        fn turn_tail_extra(&self, sid: &str) -> Option<(&str, u64)>;
        fn needs_hint_footer(&self, sid: &str, turn: &str) -> bool;
        fn executing(&self, sid: &str) -> bool;
        fn fork(&self, sid: &str) -> Option<(i64, Option<usize>)>;
        fn detail(&self) -> Detail;
        fn flags(&self, sid: &str) -> [bool; 5];
    }
    const _: Option<&dyn ReadOps> = None;
    impl<S: TimelineHost> ReadOps for S {
        fn run_state(&self, sid: &str) -> SessionRunState { <S as TimelineHost>::run_state(self, sid) }
        fn revert(&self, sid: &str) -> Option<&str> { <S as TimelineHost>::session_revert(self, sid) }
        fn inbox(&self, sid: &str) -> Option<&Inbox> { <S as TimelineHost>::inbox_for(self, sid) }
        fn queued(&self, sid: &str) -> Option<&str> { <S as TimelineHost>::queued_compaction(self, sid) }
        fn working_label(&self, sid: &str) -> Option<&'static str> { <S as TimelineHost>::working_label_for(self, sid) }
        fn turn_tail_extra(&self, sid: &str) -> Option<(&str, u64)> { <S as TimelineHost>::turn_tail_extra_version(self, sid) }
        fn needs_hint_footer(&self, sid: &str, turn: &str) -> bool { <S as TimelineHost>::working_state(self).needs_hint_footer(sid, turn) }
        fn executing(&self, sid: &str) -> bool { <S as TimelineHost>::is_session_executing(self, sid) }
        fn fork(&self, sid: &str) -> Option<(i64, Option<usize>)> { <S as TimelineHost>::session_fork(self, sid) }
        fn detail(&self) -> Detail { <S as TimelineHost>::timeline_detail(self) }
        fn flags(&self, sid: &str) -> [bool; 5] { [<S as TimelineHost>::more_above(self, sid), <S as TimelineHost>::turn_diffs(self), <S as TimelineHost>::full_codemode(self, sid), <S as TimelineHost>::flatten_code_mode(self), <S as TimelineHost>::timeline_tiles(self)] }
    }
}

#[inline(never)]
fn read_inputs<'a>(s: &'a dyn ops::ReadOps, t: &Transcript) -> Inputs<'a> {
    let sid = &t.session;
    let (run, revert) = (s.run_state(sid), s.revert(sid));
    let (inbox, queued) = if revert.is_none() { (s.inbox(sid), s.queued(sid)) } else { (None, None) };
    let working_idle = run.is_running() && revert.is_none() && s.working_label(sid).is_none();
    let hint_turn = s.turn_tail_extra(sid).filter(|(turn, _)| s.needs_hint_footer(sid, turn)).map(|(turn, _)| turn);
    let (executing, fork, detail) = (s.executing(sid), s.fork(sid), s.detail());
    let [more_above, turn_diffs, full_codemode, flatten_code_mode, timeline_tiles] = s.flags(sid);
    build_inputs(t, ReadRaw { run, executing, revert, fork, inbox, queued, detail, working_idle, more_above, turn_diffs, full_codemode, flatten_code_mode, timeline_tiles, hint_turn })
}

/// How far back from the transcript's end a waiting steer is looked for among its prompts.
const DELIVERED: usize = 400;

/// Whether a span can start at prompt `c` of `messages`: the first of its run of prompts, after
/// a message no run of prompts takes in (`delivery::end`), and with no job report after its run,
/// which the turn before it would claim.
pub(super) fn boundary(messages: &[Message], c: usize) -> bool {
    let default_detail = Detail::default();
    let job = |m: Option<&Message>| {
        matches!(
            m,
            Some(Message::Notice(model::Notice {
                kind: model::NoticeKind::Job { .. },
                ..
            }))
        )
    };
    c > 0
        && matches!(messages.get(c), Some(Message::User { .. }))
        && !matches!(messages[c - 1], Message::User { .. })
        && !job(Some(&messages[c - 1]))
        && !job(messages.get(delivery::end(0..0, &[], messages, c, &default_detail)))
}

/// The run under way where message `c` starts (`execution`): its first prompt since the last run
/// ended (clamped at `fork_at` so post-fork runs never inherit pre-fork changed files).
pub(super) fn run_at(t: &Transcript, c: usize, fork_at: Option<usize>) -> Option<(String, BTreeSet<String>)> {
    let first = run_start(t, c, fork_at)?;
    let Message::User { id, .. } = t.messages.get(first)? else {
        return None;
    };
    let files = t.messages[first..c]
        .iter()
        .filter_map(|m| match m {
            Message::Assistant(a) => Some(a.changed().iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect();
    Some((id.clone(), files))
}

/// Whether a run is open immediately before `c` (same predicate as [`run_at`] without scanning or
/// allocating changed-file sets).
pub(super) fn has_open_run(t: &Transcript, c: usize, fork_at: Option<usize>) -> bool {
    run_start(t, c, fork_at).is_some_and(|first| matches!(t.messages.get(first), Some(Message::User { .. })))
}

/// Where the run under way at message `c` started: its first prompt since the last run ended,
/// clamped at `fork_at` when `c >= fork_at` (`O(log T)` via `Transcript`'s idle and user indices).
fn run_start(t: &Transcript, c: usize, fork_at: Option<usize>) -> Option<usize> {
    let floor = fork_at.filter(|&fk| fk <= c).unwrap_or(0);
    let from = t.prev_idle_before(c).map_or(floor, |i| (i + 1).max(floor));
    t.first_user_in(from..c)
}

/// What keys the run's tail's fades (`RowContent::TurnTail`): the first prompt of the run turn
/// `turn` belongs to, so a steer delivered mid-run (a new turn, the same run) keeps Working
/// fading on its tracks, while a new run lands at once. A shell command's turn is its own.
fn run_key(t: &Transcript, shown: usize, turn: &str, fork_at: Option<usize>) -> String {
    let at = t
        .hot_index_of(turn)
        .filter(|&i| i < shown && matches!(t.messages.get(i), Some(Message::User { .. })));
    match at
        .and_then(|at| run_start(t, at + 1, fork_at))
        .and_then(|i| t.messages.get(i))
    {
        Some(Message::User { id, .. }) => id.clone(),
        _ => turn.to_owned(),
    }
}

/// A turn whose tail isn't placed yet: its key (its last prompt, else its first message), its
/// first row, its last reply with words, its last assistant step, and whether its last step was
/// interrupted.
struct Open {
    turn: Box<str>,
    first: u32,
    reply: Option<MsgIx>,
    last_step: Option<MsgIx>,
    aborted: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Option<MsgIx>>() == 4);
    assert!(std::mem::size_of::<InputFlags>() == 2);
    assert!(std::mem::size_of::<Inputs<'_>>() <= 80);
    assert!(std::mem::size_of::<Open>() <= 32);
};

#[inline(never)]
pub(super) fn project_with(host: &super::projection::ProjectHost<'_>, t: &Transcript, inp: &Inputs<'_>, range: Range<usize>, last: bool) -> SpanOut {
    let cache = turn_cache::TurnCacheHost {
        source_id: host.source_id, version: host.version, revert: inp.revert,
        stopped: host.stopped, tiles: inp.timeline_tiles(), changed_from: host.changed_from,
    };
    let inner = project_impl::ProjectHost {
        cache, sources_enabled: host.sources_enabled,
        has_host_waiting: last && host.has_host_waiting, inbox: host.inbox.filter(|_| last),
    };
    project_impl::project_inner(&inner, t, inp, range, last)
}

/// The rows of messages `range` of `t`, spaced among themselves. A span that isn't the `last`
/// ends where the next starts ([`boundary`]): the turn before it ends there, and what follows the
/// transcript's end (the run's tail, the waiting steers) is the last span's.
pub(super) fn project<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, range: Range<usize>, last: bool) -> SpanOut {
    let changed_from = |since: u64| s.transcript_changed_from(&t.session, since);
    project_with(&super::projection::ProjectHost::for_span(s, t, inp, last, &changed_from), t, inp, range, last)
}

/// Each shell command's turn takes the room Desktop's TurnGap gives it.
fn space_shells(out: &mut [RowSpec], gaps: Vec<(usize, usize, f32)>) {
    for (at, mi, gap) in gaps {
        if let Some(RowSpec {
            content: RowContent::Turn { start, pt, .. },
            ..
        }) = out.get_mut(at)
            && *start == mi
        {
            *pt = gap;
        }
    }
}
