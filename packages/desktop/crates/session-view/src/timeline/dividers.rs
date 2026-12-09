//! Dividers back to back sit as one tight group, and a group sits the turn's usual gap from the
//! rows around it (p265): each divider row learns what's above and below it, and the row above a
//! divider learns to hold the room over the divider's words (`compaction::Over`).

use opencode_kit::model::{Message, NoticeKind, Transcript};

use super::{RowContent, RowSpec};
use crate::TimelineHost;
use crate::compaction::{Beside, Over, Run};

/// Collapses consecutive switch notices (`Agent`, `Model`, `Moved`) with nothing between into at
/// most one separator for agent+model and one for a move, dropping any kind switched back to where
/// the run started (`pairSwitches`, `packages/session-ui/src/timeline-next/projection.ts:786-872`,
/// `opencode#67519`).
pub(super) fn pair_switches(t: &Transcript, out: &mut Vec<RowSpec>) {
    let is_switch = |row: &RowSpec| match row.content {
        RowContent::Notice { message, .. } => matches!(
            &t.messages[message as usize],
            Message::Notice(n) if matches!(n.kind, NoticeKind::Agent { .. } | NoticeKind::Model { .. } | NoticeKind::Moved { .. })
        ),
        _ => false,
    };
    if !out.iter().any(is_switch) {
        return;
    }
    let old = std::mem::take(out);
    let mut run: Vec<RowSpec> = Vec::new();
    for row in old {
        if is_switch(&row) {
            run.push(row);
        } else {
            if !run.is_empty() {
                flush_switch_run(t, &std::mem::take(&mut run), out);
            }
            out.push(row);
        }
    }
    if !run.is_empty() {
        flush_switch_run(t, &run, out);
    }
}

fn net_switch<F>(items: &[(usize, usize)], unchanged: F) -> Option<(usize, usize, usize)>
where
    F: Fn(usize, usize) -> bool,
{
    let &(first_pos, first_msg) = items.first()?;
    let &(_, last_msg) = items.last()?;
    if items.len() > 1 && unchanged(first_msg, last_msg) {
        return None;
    }
    Some((first_pos, first_msg, last_msg))
}

fn flush_switch_run(t: &Transcript, run: &[RowSpec], out: &mut Vec<RowSpec>) {
    let mut agents = Vec::new();
    let mut models = Vec::new();
    let mut moves = Vec::new();
    for (pos, row) in run.iter().enumerate() {
        let RowContent::Notice { message, .. } = row.content else { continue };
        let message = message as usize;
        let Message::Notice(n) = &t.messages[message] else { continue };
        match &n.kind {
            NoticeKind::Agent { .. } => agents.push((pos, message)),
            NoticeKind::Model { .. } => models.push((pos, message)),
            NoticeKind::Moved { .. } => moves.push((pos, message)),
            _ => {}
        }
    }
    let agent = net_switch(&agents, |first, last| match (&t.messages[first], &t.messages[last]) {
        (
            Message::Notice(opencode_kit::model::Notice { kind: NoticeKind::Agent { previous: Some(p), .. }, .. }),
            Message::Notice(opencode_kit::model::Notice { kind: NoticeKind::Agent { agent: a, .. }, .. }),
        ) => p == a,
        _ => false,
    });
    let model = net_switch(&models, |first, last| match (&t.messages[first], &t.messages[last]) {
        (
            Message::Notice(opencode_kit::model::Notice { kind: NoticeKind::Model { previous: Some(p), .. }, .. }),
            Message::Notice(opencode_kit::model::Notice { kind: NoticeKind::Model { model: m, .. }, .. }),
        ) => p.provider == m.provider && p.id == m.id && p.variant == m.variant,
        _ => false,
    });
    let location = net_switch(&moves, |first, last| match (&t.messages[first], &t.messages[last]) {
        (
            Message::Notice(opencode_kit::model::Notice { kind: NoticeKind::Moved { previous: Some(p), .. }, .. }),
            Message::Notice(opencode_kit::model::Notice { kind: NoticeKind::Moved { directory: d, .. }, .. }),
        ) => p == d,
        _ => false,
    });
    let make_row = |message: usize, alongside: Option<usize>, from: Option<usize>| -> RowSpec {
        let id = t.messages[message].id();
        RowSpec {
            key: format!("n-{id}"),
            content: RowContent::Notice {
                message: message as u32,
                alongside: alongside.map(|i| i as u32),
                from: from.map(|i| i as u32),
                run: Run::default(),
                pt: 0.0,
            },
            streaming: false,
            under: 0.0,
            divider: None,
        }
    };
    let moved = location.map(|(_, _, last)| make_row(last, None, None));
    let mut kinds: Vec<(usize, usize, usize)> = [agent, model].into_iter().flatten().collect();
    kinds.sort_by_key(|&(pos, _, _)| pos);
    let chose = kinds.first().map(|&(_, _, last)| {
        let alongside = kinds.get(1).map(|&(_, _, l)| l);
        let from = model.and_then(|(_, first, last_m)| (first != last_m).then_some(first));
        make_row(last, alongside, from)
    });
    let loc_pos = location.map_or(run.len(), |(p, _, _)| p);
    let chose_pos = kinds.first().map_or(run.len(), |&(p, _, _)| p);
    if loc_pos < chose_pos {
        if let Some(r) = moved { out.push(r); }
        if let Some(r) = chose { out.push(r); }
    } else {
        if let Some(r) = chose { out.push(r); }
        if let Some(r) = moved { out.push(r); }
    }
}

/// Notes on each divider row in `out` what sits beside it.
pub(super) fn stack(t: &Transcript, out: &mut [RowSpec]) {
    if !out.iter().any(|r| kind(t, &r.content) == Kind::Divider) {
        return;
    }
    let kinds: Vec<Kind> = out.iter().map(|r| kind(t, &r.content)).collect();
    for (i, &k) in kinds.iter().enumerate() {
        if k != Kind::Divider {
            continue;
        }
        let above = match i.checked_sub(1).map(|j| kinds[j]) {
            Some(Kind::Divider) => Beside::Divider,
            Some(Kind::Prompt) => Beside::Spaced,
            _ => Beside::Other,
        };
        let below = match kinds.get(i + 1) {
            Some(Kind::Divider) => Beside::Divider,
            Some(Kind::Prompt | Kind::Roomy) | None => Beside::Spaced,
            Some(Kind::Other) => Beside::Other,
        };
        // The row above holds the room over the divider's words (`Over`), except an active
        // `TurnTail` whose height stays untouched while `Over::Tail` spaces the divider itself.
        let over = match i.checked_sub(1).map(|j| &out[j].content) {
            None => Over::Own,
            Some(RowContent::TurnTail { .. }) => Over::Tail,
            Some(_) => Over::Above,
        };
        let run = Run { above, below, over };
        match &mut out[i].content {
            RowContent::Notice { run: r, .. } | RowContent::Compaction { run: r, .. } | RowContent::CompactionQueued(r) | RowContent::TurnDivider(r) => *r = run,
            _ => {}
        }
        if i > 0 && over == Over::Above {
            out[i - 1].divider = Some(above);
        }
    }
}

/// [`stack`] for rows `at` alone, against the rows beside them: where two spans of a projection
/// meet (`projection`). A projection's rows hold no lane.
pub(super) fn stack_at(t: &Transcript, out: &mut [RowSpec], at: std::ops::Range<usize>) {
    for i in at {
        if out.get(i).is_none_or(|r| kind(t, &r.content) != Kind::Divider) {
            continue;
        }
        let above = match i.checked_sub(1).map(|j| kind(t, &out[j].content)) {
            Some(Kind::Divider) => Beside::Divider,
            Some(Kind::Prompt) => Beside::Spaced,
            _ => Beside::Other,
        };
        let below = match out.get(i + 1).map(|r| kind(t, &r.content)) {
            Some(Kind::Divider) => Beside::Divider,
            Some(Kind::Prompt | Kind::Roomy) | None => Beside::Spaced,
            Some(Kind::Other) => Beside::Other,
        };
        let over = match i.checked_sub(1).map(|j| &out[j].content) {
            None => Over::Own,
            Some(RowContent::TurnTail { .. }) => Over::Tail,
            Some(_) => Over::Above,
        };
        match &mut out[i].content {
            RowContent::Notice { run: r, .. } | RowContent::Compaction { run: r, .. } | RowContent::CompactionQueued(r) | RowContent::TurnDivider(r) => *r = Run { above, below, over },
            _ => {}
        }
        if i > 0 && over == Over::Above {
            out[i - 1].divider = Some(above);
        }
    }
}

/// `row` is the first row with messages still to load above it: a divider takes no room over
/// its words, since the row that lands above it brings that room (`Over::Waiting`).
pub(super) fn wait(row: &mut RowContent) {
    if let RowContent::Notice { run: r, .. } | RowContent::Compaction { run: r, .. } | RowContent::CompactionQueued(r) | RowContent::TurnDivider(r) = row {
        r.over = Over::Waiting;
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Divider,
    /// A prompt: room over it, and its copy line under it.
    Prompt,
    /// Room over it only: a prompt's pictures, a note, Working.
    Roomy,
    Other,
}

fn kind(t: &Transcript, c: &RowContent) -> Kind {
    match c {
        RowContent::Notice { message, .. } => match &t.messages[*message as usize] {
            Message::Notice(n) if crate::turn_errors::is_divider(n) => Kind::Divider,
            _ => Kind::Other,
        },
        RowContent::Compaction { message, piece, .. } => match &t.messages[*message as usize] {
            Message::Compaction(_) if crate::compaction::is_divider(*piece) => Kind::Divider,
            _ => Kind::Other,
        },
        RowContent::CompactionQueued(_) | RowContent::TurnDivider(_) => Kind::Divider,
        RowContent::User { .. } | RowContent::Pending { .. } => Kind::Prompt,
        RowContent::UserImages { .. } | RowContent::TurnTail { .. } => Kind::Roomy,
        _ => Kind::Other,
    }
}

/// Each divider row's key and what sits beside it, top to bottom.
pub fn divider_runs<S: TimelineHost>(s: &S, t: &Transcript) -> Vec<(String, Run)> {
    super::rows(s, t).iter().filter(|r| kind(t, &r.content) == Kind::Divider).map(|r| {
        let run = match r.content {
            RowContent::Notice { run, .. } | RowContent::Compaction { run, .. } | RowContent::CompactionQueued(run) | RowContent::TurnDivider(run) => run,
            _ => unreachable!(),
        };
        (r.key.clone(), run)
    }).collect()
}
