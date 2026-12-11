//! Live thought summary heading extraction and linear-masked vertical drum beside "Thinking".

use std::borrow::Cow;

use opencode_kit::model::ReasoningText;
use opencode_ui::drum::Drum;
use opencode_ui::roll::HEADING_STAGGER;
use rune::El;

pub use opencode_kit::model::reasoning_heading;

use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::UI;

/// Renders the thought-summary heading beside shimmering "Thinking" in a unified linear-masked
/// vertical drum (`Drum`), with `lead` leading gap opening/closing smoothly with the cell.
pub fn heading_row<S: TimelineHost>(s: &S, p: &Pal, key: &str, heading: &str) -> El {
    heading_row_with(s, p, key, heading, 0.0, 0.0)
}

/// Like [`heading_row`], with a leading gap (`lead`) that opens/closes with the cell and an
/// optional stagger delay when entering alongside `Working -> Thinking`.
pub fn heading_row_with<S: TimelineHost>(s: &S, p: &Pal, key: &str, heading: &str, lead: f32, delay: f32) -> El {
    heading_row_edge(s, p, key, heading, lead, delay, opencode_ui::roll::EDGE_X)
}

/// Like [`heading_row_with`], with an explicit trailing fade-ramp width (`edge_x`) so an
/// adjacent disclosure chevron (`ml(6.0)`) stays outside the ramp throughout open/close glides.
pub fn heading_row_edge<S: TimelineHost>(s: &S, p: &Pal, key: &str, heading: &str, lead: f32, delay: f32, edge_x: f32) -> El {
    Drum::new(format!("heading/{key}"), heading, UI, p.muted)
        .lead(lead)
        .edge_x(edge_x)
        .delay(delay)
        .shrink(true)
        .reduced(s.reduced_motion() || s.software_decorative_reduced())
        .build()
}

/// Stagger delay when a heading enters on the same frame as `Working -> Thinking`.
pub const STAGGER: f32 = HEADING_STAGGER;

/// Trailing live reasoning parts of the active turn (`packages/session-ui/src/timeline-next/projection.ts`:
/// `trailingThoughts`, `TimelineRow.Thinking`), owned by `TurnTail` when `Category::Thinking` is
/// `Placement::Grouped` so clicking `Thinking <heading>` expands the live thoughts in place under
/// the same disclosure key (`r-{msg}-{ordinal}`) they keep once settled.
pub struct LiveThoughts<'a> {
    pub key: String,
    pub parts: Vec<crate::style::ThoughtPart<'a>>,
    pub heading: Option<String>,
    pub has_details: bool,
}

/// Internal [`LiveThoughts`] paired with parallel `(message_index, part_index, message_id)`
/// locations so expanded live thinking in `TurnTail` can attach verified append proofs and scans
/// without adding private fields to public [`LiveThoughts`].
pub(crate) struct IndexedLiveThoughts<'a> {
    pub(crate) thoughts: LiveThoughts<'a>,
    pub(crate) locs: Vec<(usize, usize, &'a str)>,
}

fn walk_trailing_thoughts_indexed<'a>(
    messages: &'a [opencode_kit::model::Message],
    detail: &crate::detail::Detail,
    executing: bool,
    mut keep_going: impl FnMut(usize, usize, &'a str, usize, &'a ReasoningText, bool) -> bool,
) -> bool {
    use opencode_kit::model::{Message, NoticeKind, Part};
    let mut saw_live = false;
    for (mi, m) in messages.iter().enumerate().rev() {
        let a = match m {
            Message::Assistant(a) => a,
            Message::Notice(n) if n.kind != NoticeKind::Idle && (crate::detail::notice_placement(n, detail) == crate::detail::Placement::Hidden || crate::timeline::echoes_user_shell(n, messages)) => continue,
            _ => break,
        };
        if crate::turns::step_halted(a) || (!saw_live && a.completed.is_some() && !executing) {
            break;
        }
        saw_live = true;
        let mut ordinal = None;
        for (pi, part) in a.parts.iter().enumerate().rev() {
            match part {
                Part::Text { text } if text.is_blank() => {}
                Part::Reasoning { text, completed, .. } => {
                    let ord = ordinal.get_or_insert_with(|| a.parts.iter().filter(|p| matches!(p, Part::Reasoning { .. })).count());
                    *ord = ord.saturating_sub(1);
                    if !keep_going(mi, pi, &a.id, *ord, text, completed.is_none()) {
                        return true;
                    }
                }
                Part::Tool(t)
                    if crate::activity::rules::rule_summary(&t.name, t.payload.summary()).hidden
                        || (crate::activity::rules::stopped_summary(&t.status, t.payload.summary()) && t.payload.summary().input.empty_input) => {}
                _ => return false,
            }
        }
    }
    false
}

/// Walks consecutive trailing reasoning parts of the active unended run at the end of `messages`
/// in reverse (`(msg_id, ordinal, body, streaming)`), without allocating, while `keep_going`
/// returns `true`. Returns `true` when `keep_going` stopped early.
pub(crate) fn walk_trailing_thoughts<'a>(
    messages: &'a [opencode_kit::model::Message],
    detail: &crate::detail::Detail,
    executing: bool,
    mut keep_going: impl FnMut(&'a str, usize, &'a ReasoningText, bool) -> bool,
) -> bool {
    walk_trailing_thoughts_indexed(messages, detail, executing, |_, _, msg, ord, body, streaming| {
        keep_going(msg, ord, body, streaming)
    })
}

/// Collects the consecutive trailing reasoning parts of the active unended run at the end of
/// `messages` along with parallel `(message_index, part_index, message_id)` locations.
pub(crate) fn live_thoughts_indexed<'a>(messages: &'a [opencode_kit::model::Message], detail: &crate::detail::Detail, executing: bool) -> Option<IndexedLiveThoughts<'a>> {
    let mut found: Vec<(usize, usize, &'a str, usize, &'a ReasoningText, bool)> = Vec::new();
    walk_trailing_thoughts_indexed(messages, detail, executing, |mi, pi, msg, ord, body, streaming| {
        found.push((mi, pi, msg, ord, body, streaming));
        true
    });
    if found.is_empty() {
        return None;
    }
    found.reverse();
    let has_details = found.iter().any(|(_, _, _, _, body, _)| !body.is_blank());
    let (_, _, msg, idx, _, _) = found.iter().copied().find(|(_, _, _, _, body, _)| !body.is_blank()).unwrap_or(found[0]);
    let mut parts = Vec::with_capacity(found.len());
    let mut locs = Vec::with_capacity(found.len());
    for (mi, pi, msg_id, _, body, streaming) in found {
        if !has_details || streaming || !body.is_blank() {
            parts.push(crate::style::ThoughtPart { body, streaming });
            locs.push((mi, pi, msg_id));
        }
    }
    let heading = parts.iter().rev().find_map(|p| p.body.heading().map(Cow::into_owned));
    Some(IndexedLiveThoughts {
        thoughts: LiveThoughts { key: format!("r-{msg}-{idx}"), parts, heading, has_details },
        locs,
    })
}

/// Collects the consecutive trailing reasoning parts of the active unended run at the end of
/// `messages`, matching `turns::ends_in_thought` and `turns::fold_with_flags`.
pub fn live_thoughts<'a>(messages: &'a [opencode_kit::model::Message], detail: &crate::detail::Detail, executing: bool) -> Option<LiveThoughts<'a>> {
    live_thoughts_indexed(messages, detail, executing).map(|it| it.thoughts)
}
