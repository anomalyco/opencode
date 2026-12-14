//! A transcript's rows, projected a span of messages at a time. A span starts at a prompt the
//! turn before it can't run past ([`boundary`]), so its rows depend only on its own messages,\
//! the run under way where it starts ([`run_at`]) and the prompts that begin the next span:
//! [`super::projection`] keeps the spans of a long transcript and projects only the ones that
//! changed, newest first.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::model::{self, InboxItem, Message, Transcript};

use super::{
    RowContent, RowSpec, TurnMeta, delivery, dividers, echoes_user_shell_in, entries_for,
    interrupted, prompt_images_in, prompts_join, rhythm, turn_cache,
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
    /// A turn nothing has answered yet (`unanswered`) keeps its switches above the tail: they were
    /// made before its prompt ran, so the reply under them is the switched model's.
    fn tail_at(&self, t: &Transcript, first: usize, unanswered: bool) -> usize {
        let spacer = |r: &RowSpec| match &r.content {
            RowContent::TurnDiff { .. } | RowContent::Compaction { .. } => true,
            RowContent::Notice { message, .. } => !unanswered && matches!(&t.messages[*message as usize], Message::Notice(n) if crate::turn_errors::is_divider(n)),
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

/// Non-zero-packed message index (`idx + 1`), shrinking `Option<MsgIx>` from 16 B to 4 B.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub(super) struct MsgIx(NonZeroU32);

impl MsgIx {
    #[inline]
    pub(super) fn new(idx: usize) -> Option<Self> {
        u32::try_from(idx).ok()?.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }

    #[inline]
    pub(super) const fn get(self) -> usize { (self.0.get() - 1) as usize }

    #[inline]
    pub(super) const fn get_u32(self) -> u32 { self.0.get() - 1 }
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
    const fn has(self, bit: u16) -> bool { (self.0 & bit) != 0 }
}

/// What a projection reads from the host, read once for all its spans.
pub(super) struct Inputs<'a> {
    /// A staged revert's boundary: it hides its message, all after it and the waiting steers.
    pub revert: Option<&'a str>,
    pub pending: Box<[&'a InboxItem]>,
    pub queued: Option<&'a str>,
    /// The messages shown: those before the revert's boundary.
    pub shown: usize,
    /// The message Working and the turn's footer belong to.
    pub actions: Option<MsgIx>,
    /// A tool-only turn needs a temporary footer until its hint disappears.
    pub hint_footer: Option<MsgIx>,
    pub flags: InputFlags,
    pub detail: Detail,
}

impl<'a> Inputs<'a> {
    #[inline]
    pub(super) const fn busy(&self) -> bool { self.flags.has(InputFlags::BUSY) }
    #[inline]
    pub(super) const fn executing(&self) -> bool { self.flags.has(InputFlags::EXECUTING) }
    #[inline]
    pub(super) const fn turn_busy(&self) -> bool { self.flags.has(InputFlags::TURN_BUSY) }
    #[inline]
    pub(super) const fn stopped(&self) -> bool { self.flags.has(InputFlags::STOPPED) }
    #[inline]
    pub(super) const fn runs_off(&self) -> bool { self.flags.has(InputFlags::RUNS_OFF) }
    #[inline]
    pub(super) const fn older(&self) -> bool { self.flags.has(InputFlags::OLDER) }
    #[inline]
    pub(super) const fn turn_diffs(&self) -> bool { self.flags.has(InputFlags::TURN_DIFFS) }
    #[inline]
    pub(super) const fn full_codemode(&self) -> bool { self.flags.has(InputFlags::FULL_CODEMODE) }
    #[inline]
    pub(super) const fn flatten_code_mode(&self) -> bool { self.flags.has(InputFlags::FLATTEN_CODE_MODE) }
    #[inline]
    pub(super) const fn timeline_tiles(&self) -> bool { self.flags.has(InputFlags::TIMELINE_TILES) }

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
        let delivered = |id: &str| {
            t.hot_index_of(id)
                .is_some_and(|i| i < shown && shown - i <= DELIVERED && matches!(t.messages[i], Message::User { .. }))
        };
        let pending: Box<[&'a InboxItem]> = if revert.is_some() { Box::default() } else { s.inbox_for(&t.session).map(|i| i.steering().filter(|i| !delivered(&i.id)).collect()).unwrap_or_default() };
        // Working, or a compaction waiting to start, sits between the last prompt and the steers.
        let queued = if revert.is_none() { s.queued_compaction(&t.session) } else { None };
        // A new session's first prompt has no reply above it yet, and Working (or Interrupted if
        // stopped before the first reply arrives) shows under it all the same.
        let actions = last_assistant
            .or_else(|| ((busy || stopped) && revert.is_none() && shown > 0).then(|| last_turn.unwrap_or(shown - 1)))
            .and_then(MsgIx::new);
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
        let bits = u16::from(busy)
            | (u16::from(executing) << 1)
            | (u16::from(turn_busy) << 2)
            | (u16::from(stopped) << 3)
            | (u16::from(actions.is_some() || queued.is_some()) << 4)
            | (u16::from(s.more_above(&t.session)) << 5)
            | (u16::from(s.turn_diffs()) << 6)
            | (u16::from(s.full_codemode(&t.session)) << 7)
            | (u16::from(s.flatten_code_mode()) << 8)
            | (u16::from(s.timeline_tiles()) << 9);
        let hint_footer = s.turn_tail_extra_version(&t.session)
            .filter(|(turn, _)| s.working_state().needs_hint_footer(&t.session, turn))
            .and_then(|(turn, _)| t.hot_index_of(turn)).filter(|&i| i < shown).and_then(MsgIx::new);
        Inputs { revert, pending, queued, shown, actions, hint_footer, flags: InputFlags(bits), detail }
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
pub(super) fn run_at(t: &Transcript, c: usize) -> Option<(String, BTreeSet<String>)> {
    let first = run_start(t, c)?;
    let Message::User { id, .. } = t.messages.get(first)? else { return None };
    let files = t.messages[first..c].iter().filter_map(|m| match m {
        Message::Assistant(a) => Some(a.changed().iter().cloned()),
        _ => None,
    }).flatten().collect();
    Some((id.clone(), files))
}

/// Where the run under way at message `c` started: its first prompt since the last run ended
/// (`O(log T)` via `Transcript`'s idle and user indices).
fn run_start(t: &Transcript, c: usize) -> Option<usize> {
    let from = t.prev_idle_before(c).map_or(0, |i| i + 1);
    t.first_user_in(from..c)
}

/// What keys the run's tail's fades (`RowContent::TurnTail`): the first prompt of the run turn
/// `turn` belongs to, so a steer delivered mid-run (a new turn, the same run) keeps Working
/// fading on its tracks, while a new run lands at once. A shell command's turn is its own.
fn run_key(t: &Transcript, shown: usize, turn: &str) -> String {
    let at = t
        .hot_index_of(turn)
        .filter(|&i| i < shown && matches!(t.messages.get(i), Some(Message::User { .. })));
    match at.and_then(|at| run_start(t, at + 1)).and_then(|i| t.messages.get(i)) {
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

/// The rows of messages `range` of `t`, spaced among themselves. A span that isn't the `last`
/// ends where the next starts ([`boundary`]): the turn before it ends there, and what follows the
/// transcript's end (the run's tail, the waiting steers) is the last span's.
pub(super) fn project<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, range: Range<usize>, last: bool) -> SpanOut {
    // Rows stand above a span that doesn't start the transcript.
    let base = range.start > 0;
    let older = inp.older() || base;
    let mut out = SpanBuilder::new(inp.timeline_tiles(), older);
    let shown = inp.shown;
    let messages = &t.messages[..shown];
    let detail = &inp.detail;
    let script_diffs = inp.full_codemode();
    let flatten_cm = inp.flatten_code_mode();
    let turn_diffs = inp.turn_diffs();
    let mut turn_build = TurnBuild::Idle;
    // The run under way (`execution`): its first prompt and the files its steps changed.
    let mut run = if base { run_at(t, range.start) } else { None };
    let mut open = Open {
        turn: messages.get(range.start).map_or_else(Box::<str>::default, |m| Box::from(m.id())),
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
                        open.last_step = MsgIx::new(ls);
                    }
                    if let Some(lr) = hit.last_reply {
                        open.reply = MsgIx::new(lr);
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
                open.last_step = MsgIx::new(mi);
                let step_aborted = a.failure().is_some_and(|f| interrupted(&f.kind));
                if super::parts::last_reply_text(m).is_some() {
                    open.reply = MsgIx::new(mi);
                }
                open.aborted = step_aborted;
                turn_build.push(mi, Entry::Step(a));
                // Steps after an interrupted one (the run went on after a stop) sit under an
                // Interrupted divider: the user stopped the turn, so the timeline confirms it
                // whatever the setting (`timeline-next/projection.ts`'s `turnRows`).
                if step_aborted && matches!(messages.get(mi + 1), Some(Message::Assistant(_))) {
                    turn_build.flush(s, t, &mut out, mi + 1, false, detail, script_diffs, flatten_cm, turn_diffs);
                    out.push(RowSpec { key: format!("d-{}", a.id), content: RowContent::TurnDivider(Run::default()), streaming: false });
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
                            from: from.into_boxed_str(),
                            detail: Box::new(super::TurnDiffDetail { idle: mi as u32, pt: 16.0, files: files.into_iter().collect() }),
                        },
                        streaming: false,
                    });
                }
                None => turn_build.push_if_open(Entry::Idle),
            },
            Message::Notice(n) if echoes_user_shell_in(t, shown, n) => {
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
                        out.push(RowSpec { key: format!("n-{}", n.id), content: RowContent::Notice { message: mi as u32, alongside: None, from: None, run: Run::default(), pt }, streaming: false });
                    }
                }
            }
            Message::Notice(n) => {
                if notice_placement(n, detail) == Placement::Separate {
                    let pt = if crate::turn_errors::is_divider(n) { 0.0 } else { rhythm::NOTICE_PT };
                    out.push(RowSpec { key: format!("n-{}", n.id), content: RowContent::Notice { message: mi as u32, alongside: None, from: None, run: Run::default(), pt }, streaming: false });
                }
            }
            Message::User { id, .. } => {
                run.get_or_insert_with(|| (id.clone(), Default::default()));
                let end = delivery::end(turn_build.prefix_range(), turn_build.steps(), messages, mi, detail);
                let extra = if turn_build.is_open() { entries_for(t, shown, &messages[mi..end], detail) } else { Vec::new() };
                turn_build.flush_extended(s, t, &mut out, extra, end, false, detail, script_diffs, flatten_cm, turn_diffs);
                seal(s, t, &mut out, &open, inp.hint_footer);
                let has_prior = out.has_prior();
                delivery::rows(&mut out.pending, has_prior, messages, mi..end, older, detail, inp.pending.first().copied().filter(|_| !inp.runs_off()));
                // The turn is its last prompt's: a steer joining a run of prompts opens its own.
                let turn = messages[mi..end].iter().rev().find_map(|m| match m {
                    Message::User { id, .. } => Some(id.as_str()),
                    _ => None,
                });
                open = Open { turn: Box::from(turn.unwrap_or(id.as_str())), first: u32::try_from(out.len()).unwrap_or(u32::MAX), reply: None, last_step: None, aborted: false };
                while at.next_if(|(i, _)| *i < end).is_some() {}
            }
            Message::Note { id, step, .. } => {
                turn_build.flush(s, t, &mut out, mi, false, detail, script_diffs, flatten_cm, turn_diffs);
                seal(s, t, &mut out, &open, inp.hint_footer);
                open = Open { turn: Box::from(id.as_str()), first: u32::try_from(out.len()).unwrap_or(u32::MAX), reply: None, last_step: None, aborted: false };
                let gap = if out.is_empty() && !base { 8.0 } else { 16.0 };
                out.shell_gaps.push((out.pending.len(), mi, gap));
                turn_build = TurnBuild::Shell { start: mi, steps: vec![Entry::Step(step)] };
            }
            Message::Compaction(c) => {
                turn_build.flush(s, t, &mut out, mi, false, detail, script_diffs, flatten_cm, turn_diffs);
                for piece in crate::compaction::pieces(c) {
                    out.push(RowSpec { key: piece.key(&c.id), content: RowContent::Compaction { message: mi as u32, piece, run: Run::default() }, streaming: false });
                }
            }
        }
    }
    if !last {
        // The next span's first prompt ends this span's turn, as it would mid-transcript.
        let end = delivery::end(turn_build.prefix_range(), turn_build.steps(), messages, range.end, detail);
        let extra = if turn_build.is_open() { entries_for(t, shown, &messages[range.end..end], detail) } else { Vec::new() };
        turn_build.flush_extended(s, t, &mut out, extra, end, false, detail, script_diffs, flatten_cm, turn_diffs);
        seal(s, t, &mut out, &open, inp.hint_footer);
        return out.finish(t);
    }
    let had_open_turn = turn_build.is_open();
    let trailing_live = inp.turn_busy()
        && turn_build.has_live_step_since_idle(messages, inp.executing());
    turn_build.flush(s, t, &mut out, shown, trailing_live, detail, script_diffs, flatten_cm, turn_diffs);
    // Background shells and subagents that came back wait, each a notice of its own, in the
    // order the server admitted them (`visibleTimelineMessages`): above the run's tail, where
    // each lands as it is delivered, under the same key.
    let notices: Vec<RowSpec> = match s.inbox_for(&t.session) {
        Some(i) if inp.revert.is_none() => i.waiting_notices()
            .filter(|n| !echoes_user_shell_in(t, shown, n) && notice_placement(n, detail) != Placement::Hidden)
            .map(|n| {
                let subagent = matches!(n.kind, opencode_kit::model::NoticeKind::Finished(ref f) if f.subagent);
                RowSpec { key: turns::notice_row_key(n, detail), content: RowContent::PendingNotice(Box::from(n.id.as_str()), subagent, rhythm::NOTICE_PT), streaming: false }
            })
            .collect(),
        _ => Vec::new(),
    };
    let waits = !notices.is_empty();
    match inp.actions {
        Some(last_ix) => {
            let last = last_ix.get();
            let has_pending_work = !inp.pending.is_empty()
                || inp.queued.is_some()
                || inp.executing()
                || s.session_waiting(&t.session).is_some()
                || s.working_label_for(&t.session).is_some()
                || s.subagents_awaited(&t.session) > 0;
            let assistant_settled = !has_pending_work
                && matches!(&messages[last], Message::Assistant(a) if {
                    let idle_after = messages[last + 1..].iter().any(|m| matches!(m, Message::Notice(n) if n.kind == model::NoticeKind::Idle));
                    idle_after || !assistant_step_live(a, inp.executing())
                });
            let tail_busy = inp.busy() && inp.revert.is_none() && !assistant_settled;
            let at = out.tail_at(t, open.first as usize, open.reply.is_none() && open.last_step.is_none());
            let reports = notices.len();
            out.bump_shells(at, reports + 1);
            out.pending.splice(at..at, notices);
            let at = at + reports;
            let tail = out.tail_extra(t, at);
            let interrupted = !tail_busy && (inp.stopped() || crate::run_state::aborted(&t.messages[last]));
            // When an empty turn finishes, the gap folds away during the last
            // Working fade. Do not move its height back into the fading row.
            let prompt_lead = if open.reply.is_some() || rhythm::last_prompt_key(&out.pending[..at]).is_none() {
                rhythm::PromptLead::None
            } else if tail_busy || interrupted {
                rhythm::PromptLead::Present
            } else {
                rhythm::PromptLead::Retiring
            };
            out.pending.insert(at, RowSpec {
                key: format!("tail-{}", open.turn),
                content: RowContent::TurnTail {
                    reply: open.reply.map(MsgIx::get_u32),
                    anchor: last_ix.get_u32(),
                    detail: Box::new(super::TurnTailDetail {
                        run: run_key(t, shown, &open.turn).into_boxed_str(),
                        tail: if prompt_lead == rhythm::PromptLead::None { tail } else { tail - rhythm::PROMPT_LEAD },
                        prompt_lead,
                        busy: tail_busy,
                    }),
                },
                streaming: false,
            });
            if let Some(RowSpec { content: RowContent::TurnDiff { detail, .. }, .. }) = out.pending.get_mut(at + 1) {
                let sources = !tail_busy && open.reply.is_some_and(|i| super::parts::sources_of(s, t, i.get()).is_some());
                let (copy_y, lane_h) = super::tail::geometry(t, open.reply.map(MsgIx::get), sources && !interrupted, interrupted, tail);
                let footer = super::tail::lane_footer(copy_y, open.reply.is_some(), interrupted);
                detail.pt = (detail.pt - (lane_h - footer).max(0.0)).max(0.0);
            }
        }
        None => {
            seal(s, t, &mut out, &open, inp.hint_footer);
            out.pending.extend(notices);
        }
    }
    if let Some(id) = inp.queued {
        out.push(RowSpec { key: format!("cmpq-{id}"), content: RowContent::CompactionQueued(Run::default()), streaming: false });
    }
    let mut prev_has_text = match messages.last() {
        Some(Message::User { text, .. }) if !had_open_turn && !inp.runs_off() && !waits => !text.is_blank(),
        _ => false,
    };
    let pending = &inp.pending;
    for (k, item) in pending.iter().enumerate() {
        let above = prev_has_text && prompts_join("x", item);
        let below = pending.get(k + 1).is_some_and(|n| prompts_join(&item.text, n));
        let has_prior = out.has_prior();
        let top = prompt_images_in(&mut out.pending, &item.id, older || has_prior, above);
        if !item.text.trim().is_empty()
            || !model::user_comments(&item.id).is_empty()
            || !super::attachments::any(&item.id)
        {
            out.push(RowSpec { key: format!("u-{}", item.id), content: RowContent::Pending { id: item.id.clone(), above, below, top }, streaming: false });
        }
        prev_has_text = !item.text.trim().is_empty();
    }
    if !pending.is_empty() {
        out.push(RowSpec {
            key: format!("pending-footer-{}", t.session),
            content: RowContent::PendingFooter,
            streaming: false,
        });
    }
    out.finish(t)
}

fn assistant_step_live(a: &model::Assistant, executing: bool) -> bool {
    (!a.has_error() || a.retry().is_some())
        && !a.failure().is_some_and(|f| crate::timeline::interrupted(&f.kind))
        && (a.completed.is_none() || executing)
}

/// Keep the tail key and position through the reply, interruption or final hint fade.
fn seal<S: TimelineHost>(s: &S, t: &Transcript, out: &mut SpanBuilder, open: &Open, hint: Option<MsgIx>) {
    let fading = open.last_step.is_some() && hint.is_some_and(|i| t.messages[i.get()].id() == &*open.turn);
    if open.reply.is_none() && !open.aborted && !fading { return; }
    let at = out.tail_at(t, open.first as usize, false);
    out.bump_shells(at, 1);
    let anchor = open.reply.or(open.last_step).map_or(0, MsgIx::get_u32);
    let sources = !open.aborted && open.reply.is_some_and(|i| super::parts::sources_of(s, t, i.get()).is_some());
    let extra = if open.reply.is_none() { out.tail_extra(t, at) } else { 0.0 };
    out.pending.insert(at, RowSpec {
        key: format!("tail-{}", open.turn),
        content: RowContent::TurnFooter { reply: open.reply.map(MsgIx::get_u32), anchor, interrupted: open.aborted, sources, extra },
        streaming: false,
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
