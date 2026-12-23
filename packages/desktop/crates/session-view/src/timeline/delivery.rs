//! Between assistant steps the server promotes steers and background job reports together.
//! A prompt does not own a report just because it was admitted one slot earlier.

use opencode_kit::model::InboxItem;

use super::*;
use crate::compaction::Run;
use crate::detail::{Detail, Placement, notice_placement};

fn step_has_job(a: &model::Assistant, id: &str) -> bool {
    a.parts.iter().any(|p| matches!(p, Part::Tool(t) if t.payload.summary().job_id_str() == Some(id)))
}

fn turn_owns_job(
    prefix: std::ops::Range<usize>,
    steps: &[Entry],
    messages: &[Message],
    id: &str,
    detail: &Detail,
) -> bool {
    for e in steps.iter().rev() {
        match e {
            Entry::Skip | Entry::Idle => return false,
            Entry::Step(a) if step_has_job(a, id) => return true,
            Entry::Step(_) | Entry::Notice(_) => {}
        }
    }
    for m in messages[prefix].iter().rev() {
        match m {
            Message::Assistant(a) if step_has_job(a, id) => return true,
            Message::Note { step, .. } if step_has_job(step, id) => return true,
            Message::Assistant(_) | Message::Note { .. } => {}
            Message::Notice(n) if matches!(n.kind, model::NoticeKind::Idle(_)) => return false,
            Message::Notice(n) if crate::detail::notice_folds(n, detail) => {}
            _ => return false,
        }
    }
    false
}

/// Consecutive prompts, including only intervening notices we can positively tie to this
/// turn's calls. Never cross an idle marker, control message or new assistant step.
pub(super) fn end(
    prefix: std::ops::Range<usize>,
    steps: &[Entry],
    messages: &[Message],
    first: usize,
    detail: &Detail,
) -> usize {
    let mut end = first + 1;
    while let Some(m) = messages.get(end) {
        match m {
            Message::User { .. } => {}
            Message::Notice(model::Notice { kind: model::NoticeKind::Job { id, .. }, .. })
                if turn_owns_job(prefix.clone(), steps, messages, id, detail) => {}
            _ => break,
        }
        end += 1;
    }
    end
}

pub(super) fn rows(
    out: &mut Vec<RowSpec>,
    has_prior: bool,
    messages: &[Message],
    span: std::ops::Range<usize>,
    older: bool,
    detail: &Detail,
    pending: Option<&InboxItem>,
) {
    for i in span.clone() {
        if let Message::Notice(n) = &messages[i] && notice_placement(n, detail) == Placement::Separate {
            let pt = if crate::turn_errors::is_divider(n) { 0.0 } else { rhythm::NOTICE_PT };
            out.push(RowSpec { key: format!("n-{}", n.id), content: RowContent::Notice { message: i as u32, alongside: None, from: None, run: Run::default(), pt }, streaming: false });
        }
    }
    let at_end = span.end == messages.len();
    let mut prompts = span.filter(|i| matches!(messages[*i], Message::User { .. })).peekable();
    let mut prev = None;
    while let Some(i) = prompts.next() {
        let m = &messages[i];
        let Message::User { id, text } = m else { continue };
        let above = prev.is_some_and(|p| joins(p, m));
        let below = prompts.peek().map_or_else(|| at_end && pending.is_some_and(|n| super::parts::prompts_join_prose(text, n)), |n| joins(m, &messages[*n]));
        let top = prompt_images_in(out, id, older || has_prior, above);
        if !text.is_blank() || !model::user_comments(id).is_empty() {
            out.push(RowSpec { key: format!("u-{id}"), content: RowContent::User { message: i, above, below, top }, streaming: false });
        }
        prev = Some(m);
    }
}
