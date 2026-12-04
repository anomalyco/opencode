//! A transcript's rows, projected a span of messages at a time. A span starts at a prompt the
//! turn before it can't run past ([`boundary`]), so its rows depend only on its own messages,
//! the run under way where it starts ([`run_at`]) and the prompts that begin the next span:
//! [`super::projection`] keeps the spans of a long transcript and projects only the ones that
//! changed, newest first.

use std::collections::BTreeSet;
use std::ops::Range;

use opencode_kit::model::{self, InboxItem, Message, Transcript};

use super::{RowContent, RowSpec, delivery, dividers, entries, interrupted, prompt_images, prompts_join, rhythm, turn_cache};
use crate::TimelineHost;
use crate::compaction::Run;
use crate::detail::{Detail, Placement, notice_placement};
use crate::turns::{self, Entry};

/// What a projection reads from the host, read once for all its spans.
pub(super) struct Inputs<'a> {
    /// The session's run (`TimelineHost::run_state`), whose turn the last span's tail is.
    pub busy: bool,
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
}

impl<'a> Inputs<'a> {
    pub fn read<S: TimelineHost>(s: &'a S, t: &Transcript) -> Inputs<'a> {
        let run = s.run_state(&t.session);
        let busy = run.is_running();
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
        Inputs {
            busy,
            stopped,
            revert,
            shown,
            pending,
            queued,
            actions,
            runs_off: actions.is_some() || queued.is_some(),
            // Not the session's start while older messages remain to land above.
            older: s.more_above(&t.session),
            detail: s.timeline_detail(),
            turn_diffs: s.turn_diffs(),
            full_codemode: s.full_codemode(&t.session),
            flatten_code_mode: s.flatten_code_mode(),
        }
    }
}

/// How far back from the transcript's end a waiting steer is looked for among its prompts.
const DELIVERED: usize = 400;

/// Whether a span can start at prompt `c` of `messages`: the first of its run of prompts, after
/// a message no run of prompts takes in (`delivery::end`), and with no job report after its run,
/// which the turn before it would claim.
pub(super) fn boundary(messages: &[Message], c: usize) -> bool {
    let job = |m: Option<&Message>| matches!(m, Some(Message::Notice(model::Notice { kind: model::NoticeKind::Job { .. }, .. })));
    c > 0
        && matches!(messages.get(c), Some(Message::User { .. }))
        && !matches!(messages[c - 1], Message::User { .. })
        && !job(Some(&messages[c - 1]))
        && !job(messages.get(delivery::end(&[], messages, c)))
}

/// The run under way where message `c` starts (`execution`): its first prompt since the last run
/// ended, and the files its steps changed since.
pub(super) fn run_at(messages: &[Message], c: usize) -> Option<(String, BTreeSet<String>)> {
    let first = run_start(messages, c)?;
    let Message::User { id, .. } = &messages[first] else { return None };
    let files = messages[first..c].iter().filter_map(|m| match m {
        Message::Assistant(a) => Some(a.changed.iter().cloned()),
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
///
/// Each turn ends in its own tail under key `tail-{turn}`: a finished turn with a reply or
/// interruption holds its settled footer (`RowContent::TurnFooter`), and the run's turn holds
/// the active status lane (`RowContent::TurnTail`), sealing in place as its footer when it ends.
/// Rows keep a causal order around it, `[work, waiting reports, tail, waiting steers]`, so a
/// report that lands stays above the tail and a steer that lands stays below the tail before it,
/// opening its own: no row crosses another.
pub(super) fn project<S: TimelineHost>(s: &S, t: &Transcript, inp: &Inputs, range: Range<usize>, last: bool) -> Vec<RowSpec> {
    let mut out = Vec::new();
    let shown = inp.shown;
    let messages = &t.messages[..shown];
    let detail = &inp.detail;
    let script_diffs = inp.full_codemode;
    let flatten_cm = inp.flatten_code_mode;
    // Rows stand above a span that doesn't start the transcript.
    let base = range.start > 0;
    let older = inp.older || base;
    let viewport = crate::fold::viewport(s, &t.session);
    let fold = |_: &str| crate::fold::Fold { viewport, past: false };
    // A turn's consecutive steps fold together (see `turns`), with the notices Timeline detail
    // groups; prompts, notes and notices on their own rows end them, and hidden notices don't.
    let mut steps: Vec<Entry> = Vec::new();
    let mut start = range.start;
    // `steps` began with a shell command, whose turn holds only it and its notices.
    let mut shell_turn = false;
    // Each shell command's turn: where its first row goes, its message and the room over it.
    let mut shell_gaps: Vec<(usize, usize, f32)> = Vec::new();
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
                if std::mem::take(&mut shell_turn) {
                    turn_cache::rows(s, t, &mut out, &std::mem::take(&mut steps), start, mi, false, detail, script_diffs, flatten_cm);
                }
                if let Some(r) = &mut run {
                    r.1.extend(a.changed.iter().cloned());
                }
                open.last_step = Some(mi);
                let step_aborted = a.failure.as_ref().is_some_and(|f| interrupted(&f.kind));
                if super::parts::last_reply_text(m).is_some() {
                    open.reply = Some(mi);
                }
                open.aborted = step_aborted;
                if steps.is_empty() { start = mi; }
                steps.push(Entry::Step(a));
                // Steps after an interrupted one (the run went on after a stop) sit under an
                // Interrupted divider: the user stopped the turn, so the timeline confirms it
                // whatever the setting (`timeline-next/projection.ts`'s `turnRows`).
                if step_aborted && matches!(messages.get(mi + 1), Some(Message::Assistant(_))) {
                    turn_cache::rows(s, t, &mut out, &std::mem::take(&mut steps), start, mi + 1, false, detail, script_diffs, flatten_cm);
                    out.push(RowSpec { key: format!("d-{}", a.id), content: RowContent::TurnDivider(Run::default()), streaming: false, under: 0.0, divider: None });
                    open.reply = None;
                    open.aborted = false;
                }
            }
            // A run ends: with Changed files on, the files it changed list after its work.
            Message::Notice(n) if n.kind == model::NoticeKind::Idle => match run.take().filter(|r| inp.turn_diffs && !r.1.is_empty()) {
                Some((from, files)) => {
                    turn_cache::rows(s, t, &mut out, &std::mem::take(&mut steps), start, mi, false, detail, script_diffs, flatten_cm);
                    out.push(RowSpec { key: format!("td-{}", n.id), content: RowContent::TurnDiff { idle: mi, from, files: files.into_iter().collect(), pt: 16.0 }, streaming: false, under: 0.0, divider: None });
                }
                None if !steps.is_empty() => steps.push(Entry::Idle),
                None => {}
            },
            Message::Notice(n) if !steps.is_empty() || crate::detail::notice_folds(n, detail) => {
                match notice_placement(n, detail) {
                    _ if crate::detail::notice_folds(n, detail) => {
                        if steps.is_empty() { start = mi; }
                        steps.push(Entry::Notice(n));
                    }
                    Placement::Hidden => steps.push(Entry::Skip),
                    _ => {
                        turn_cache::rows(s, t, &mut out, &std::mem::take(&mut steps), start, mi, false, detail, script_diffs, flatten_cm);
                        out.push(RowSpec { key: format!("n-{}", n.id), content: RowContent::Notice { message: mi, alongside: None, from: None, run: Run::default(), pt: rhythm::NOTICE_PT }, streaming: false, under: 0.0, divider: None });
                    }
                }
            }
            Message::Notice(n) => {
                if notice_placement(n, detail) == Placement::Separate {
                    out.push(RowSpec { key: format!("n-{}", n.id), content: RowContent::Notice { message: mi, alongside: None, from: None, run: Run::default(), pt: rhythm::NOTICE_PT }, streaming: false, under: 0.0, divider: None });
                }
            }
            Message::User { id, .. } => {
                run.get_or_insert_with(|| (id.clone(), Default::default()));
                let end = delivery::end(&steps, messages, mi);
                // Keep source indices: the virtualizer rebuilds each group from this slice.
                if !steps.is_empty() { steps.extend(entries(&messages[mi..end], detail)); }
                turn_cache::rows(s, t, &mut out, &std::mem::take(&mut steps), start, end, false, detail, script_diffs, flatten_cm);
                seal(s, t, &mut out, &open, &mut shell_gaps);
                delivery::rows(&mut out, messages, mi..end, older, detail, &fold, inp.pending.first().copied().filter(|_| !inp.runs_off));
                // The turn is its last prompt's: a steer joining a run of prompts opens its own.
                let turn = messages[mi..end].iter().rev().find_map(|m| match m {
                    Message::User { id, .. } => Some(id.clone()),
                    _ => None,
                });
                open = Open { turn: turn.unwrap_or_else(|| id.clone()), first: out.len(), reply: None, last_step: None, aborted: false };
                while at.next_if(|(i, _)| *i < end).is_some() {}
            }
            // A shell command run from the composer is a turn of its own: its shell call, on its
            // own row or in a group as Timeline detail places shells, with the notices that
            // group after it (`projection.ts` Shell rows, `groupMessages`). It shows unless
            // Shell is hidden, and a failed one always.
            Message::Note { id, step, .. } => {
                turn_cache::rows(s, t, &mut out, &std::mem::take(&mut steps), start, mi, false, detail, script_diffs, flatten_cm);
                seal(s, t, &mut out, &open, &mut shell_gaps);
                open = Open { turn: id.clone(), first: out.len(), reply: None, last_step: None, aborted: false };
                // Desktop's TurnGap over every turn but the first (16), whose row sits 8 lower
                // than a turn's rows under a prompt.
                shell_gaps.push((out.len(), mi, if out.is_empty() && !base { 8.0 } else { 16.0 }));
                start = mi;
                steps.push(Entry::Step(step));
                shell_turn = true;
            }
            Message::Compaction(c) => {
                turn_cache::rows(s, t, &mut out, &std::mem::take(&mut steps), start, mi, false, detail, script_diffs, flatten_cm);
                for piece in crate::compaction::pieces(c) {
                    out.push(RowSpec { key: piece.key(&c.id), content: RowContent::Compaction { message: mi, piece, run: Run::default() }, streaming: false, under: 0.0, divider: None });
                }
            }
        }
    }
    if !last {
        // The next span's first prompt ends this span's turn, as it would mid-transcript.
        let end = delivery::end(&steps, messages, range.end);
        if !steps.is_empty() { steps.extend(entries(&messages[range.end..end], detail)); }
        turn_cache::rows(s, t, &mut out, &steps, start, end, false, detail, script_diffs, flatten_cm);
        seal(s, t, &mut out, &open, &mut shell_gaps);
        space_shells(&mut out, shell_gaps);
        dividers::pair_switches(t, &mut out);
        dividers::stack(t, &mut out);
        rhythm::space(t, &mut out);
        return out;
    }
    turn_cache::rows(s, t, &mut out, &steps, start, shown, inp.busy && inp.revert.is_none(), detail, script_diffs, flatten_cm);
    // Background shells and subagents that came back wait, each a notice of its own, in the
    // order the server admitted them (`visibleTimelineMessages`): above the run's tail, where
    // each lands as it is delivered, under the same key.
    let notices: Vec<RowSpec> = match s.inbox_for(&t.session) {
        Some(i) if inp.revert.is_none() => i.waiting_notices().filter(|n| notice_placement(n, detail) != Placement::Hidden)
            .map(|n| {
                let subagent = matches!(n.kind, opencode_kit::model::NoticeKind::Finished(ref f) if f.subagent);
                RowSpec { key: turns::notice_row_key(n, detail), content: RowContent::PendingNotice(n.id.clone(), subagent, rhythm::NOTICE_PT), streaming: false, under: 0.0, divider: None }
            })
            .collect(),
        _ => Vec::new(),
    };
    let waits = !notices.is_empty();
    match inp.actions {
        Some(last) => {
            // The run's turn's tail, under its work and the reports waiting on it, above what only
            // spaces the turn from the next (`tail_at`). Working lasts the whole run, like
            // Desktop's session status: each step's message finishes before the next one starts,
            // and those gaps used to blink it out.
            let at = tail_at(t, &out, open.first);
            let reports = notices.len();
            bump(at, reports + 1, &mut shell_gaps);
            out.splice(at..at, notices);
            let at = at + reports;
            // Working's clearance above the activity pill, from the row that ends the turn above:
            // the tail holds it so it glides rather than snapping the room under the timeline.
            let tail = rhythm::tail_extra(t, &out[..at]);
            out.insert(at, RowSpec {
                key: format!("tail-{}", open.turn),
                content: RowContent::TurnTail { run: run_key(messages, &open.turn), reply: open.reply, anchor: last, busy: inp.busy, tail },
                streaming: false,
                under: 0.0,
                divider: None,
            });
            // Changed files under it: subtract only the surplus room the active lane holds below
            // its footer so a closing code block never inflates `pt`. The footer is the one the
            // lane draws (`tail::lane_footer`).
            if let Some(RowSpec { content: RowContent::TurnDiff { pt, .. }, .. }) = out.get_mut(at + 1) {
                let text = open.reply.and_then(|i| super::parts::last_reply_text(&t.messages[i]));
                let interrupted = !inp.busy && (inp.stopped || crate::run_state::aborted(&t.messages[last]));
                let sources = !inp.busy && open.reply.is_some_and(|i| super::parts::sources_of(s, t, i).is_some());
                let footer = super::tail::lane_footer(text, open.reply.is_some(), interrupted, sources);
                let lane_h = (tail + crate::working::LANE).max(footer);
                *pt = (*pt - (lane_h - footer).max(0.0)).max(0.0);
            }
        }
        None => {
            seal(s, t, &mut out, &open, &mut shell_gaps);
            out.extend(notices);
        }
    }
    space_shells(&mut out, shell_gaps);
    // A compaction waiting to start sits under the tail, above the steers, as Desktop's.
    if let Some(id) = inp.queued {
        out.push(RowSpec { key: format!("cmpq-{id}"), content: RowContent::CompactionQueued(Run::default()), streaming: false, under: 0.0, divider: None });
    }
    // Undelivered steers wait under the tail, as Desktop shows them, in the row each becomes when
    // the server delivers it to the end of the transcript: the turn it starts opens its own tail
    // under it, and the tail above seals in place.
    let mut prev = match messages.last() {
        Some(Message::User { text, .. }) if steps.is_empty() && !inp.runs_off && !waits => Some(text.as_str()),
        _ => None,
    };
    let pending = &inp.pending;
    // Each run of joined steers shows one Pending, under its last: the bottom run's is the
    // session's, so it glides down as a steer joins and holds as the run's first delivers, and
    // a run above it, which a steer that couldn't join (one bringing files) left, is its first's.
    let last_run = (1..pending.len()).rev().find(|&k| !prompts_join(&pending[k - 1].text, pending[k])).unwrap_or(0);
    let mut head = String::new();
    for (k, item) in pending.iter().enumerate() {
        let above = prev.is_some_and(|x| prompts_join(x, item));
        let below = pending.get(k + 1).is_some_and(|n| prompts_join(&item.text, n));
        if !above || head.is_empty() {
            head.clone_from(&item.id);
        }
        let pending_key = if k >= last_run { format!("pending-{}", t.session) } else { format!("pending-{head}") };
        let top = prompt_images(&mut out, &item.id, older, above);
        out.push(RowSpec { key: format!("u-{}", item.id), content: RowContent::Pending { id: item.id.clone(), pending_key, above, below, top, fold: fold(&item.id) }, streaming: false, under: 0.0, divider: None });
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
    dividers::pair_switches(t, &mut out);
    dividers::stack(t, &mut out);
    rhythm::space(t, &mut out);
    out
}

/// Seals turn `open`: a finished turn with a reply or interruption ends in its settled footer
/// (`RowContent::TurnFooter`) under its work (`tail_at`), keeping the `tail-{turn}` key it had
/// while running so it stays where it stood.
fn seal<S: TimelineHost>(s: &S, t: &Transcript, out: &mut Vec<RowSpec>, open: &Open, shell_gaps: &mut [(usize, usize, f32)]) {
    if open.reply.is_none() && !open.aborted {
        return;
    }
    let at = tail_at(t, out, open.first);
    bump(at, 1, shell_gaps);
    let anchor = open.reply.or(open.last_step).unwrap_or(0);
    let sources = !open.aborted && open.reply.is_some_and(|i| super::parts::sources_of(s, t, i).is_some());
    out.insert(at, RowSpec {
        key: format!("tail-{}", open.turn),
        content: RowContent::TurnFooter { reply: open.reply, anchor, interrupted: open.aborted, sources },
        streaming: false,
        under: 0.0,
        divider: None,
    });
}

/// Where a turn's tail goes among `out`'s rows, the turn's from `first`: after its work, above
/// what only spaces it from the next turn (Changed files, a compaction, a divider such as a
/// switched model), so a reply's footer stays with its words.
fn tail_at(t: &Transcript, out: &[RowSpec], first: usize) -> usize {
    let spacer = |r: &RowSpec| match &r.content {
        RowContent::TurnDiff { .. } | RowContent::Compaction { .. } => true,
        RowContent::Notice { message, .. } => matches!(&t.messages[*message], Message::Notice(n) if crate::turn_errors::is_divider(n)),
        _ => false,
    };
    let mut at = out.len();
    while at > first && spacer(&out[at - 1]) {
        at -= 1;
    }
    at
}

/// Moves the shell-gap places recorded at or after row `at` down by `by` rows inserted there.
fn bump(at: usize, by: usize, shell_gaps: &mut [(usize, usize, f32)]) {
    for g in shell_gaps.iter_mut().filter(|g| g.0 >= at) {
        g.0 += by;
    }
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
