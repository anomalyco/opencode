//! Standalone turn block renderers (`ThoughtRow`, `TimelineEventRow`, `AssistantContent`,
//! `SessionReadToolGroup`, `FileGroup`, `timeline-subagent`) and shared thought/file-run
//! layout helpers used by [`super::view::group`].

use rune::{El, col};

use super::view::{ROW_MIN_H, TRIGGER_INSET, group};
use super::{Calls, Step, call, script_change};
use crate::TimelineHost;
use crate::activity::{event_row, events, label as activity};
use crate::detail::Category;
use crate::palette::Pal;
use crate::style::{ThoughtPart, ThoughtStreamMeta, reasoning_in_row};

/// Between a script and its own file changes inside an open group: 16 (`--timeline-gap-s`).
const SCRIPT_CHANGE_GAP: f32 = crate::timeline::rhythm::S;

/// Whether a `file_like` step draws a bordered file card (0 pt overhang) rather than a 28 pt
/// pending trigger (6 pt overhang). Every script `Step::Change` (both diff accordions and 32 pt
/// bordered `counts_row` cards, `timeline-next.css:54-65`) is a bordered card.
pub(super) fn file_step_is_card(st: &Step) -> bool {
    match st {
        Step::Change { .. } => true,
        st => st.tool_ref().is_some_and(|t| t.summary().draws_card()),
    }
}

/// Whether a run of `file_like` steps starts with a bordered card (0 pt top overhang).
pub fn file_run_head_is_card(steps: &[Step]) -> bool {
    let Some(first) = steps.first() else { return false };
    if script_change(first) {
        file_step_is_card(first)
    } else {
        steps.iter().take_while(|st| !script_change(st)).any(file_step_is_card)
    }
}

/// Whether a run of `file_like` steps ends with a bordered card or a flat `Output` row (0 pt
/// trigger bottom overhang).
pub(super) fn file_run_foot_is_flush(steps: &[Step], output_after: &std::collections::HashMap<String, (&str, String)>) -> bool {
    let Some(last) = steps.last() else { return false };
    if let Step::Change { msg, script, index, .. } = last
        && output_after.get(&crate::tools::script::change_id(msg, script, *index)).is_some_and(|(_, t)| !t.is_empty())
    {
        return true;
    }
    if script_change(last) {
        file_step_is_card(last)
    } else {
        steps.iter().rev().take_while(|st| !script_change(st)).any(file_step_is_card)
    }
}

fn thought_key_and_details(steps: &[Step]) -> Option<(String, bool)> {
    let Some(Step::Thought { msg, index, .. }) = steps.first() else { return None };
    let has_details = steps.iter().any(|st| matches!(st, Step::Thought { body, .. } if !body.trim().is_empty()));
    Some((format!("r-{msg}-{index}"), has_details))
}

/// Whether a thought run is expanded with non-empty text (and thus shows its body and pins its
/// sticky header).
fn thought_is_open<S: TimelineHost>(s: &S, steps: &[Step]) -> bool {
    let Some((key, has_details)) = thought_key_and_details(steps) else { return false };
    // Shutting, it still holds its open padding until the fold lands, so nothing under it jumps
    // 400 ms before it moves.
    has_details && (crate::disclosure::is_open(s, &key, s.timeline_detail().expanded(Category::Thinking)) || crate::disclosure::is_shutting(s, &key))
}

/// Whether any run of thoughts in `steps` is expanded with non-empty text.
pub(super) fn has_open_thought<S: TimelineHost>(s: &S, steps: &[Step]) -> bool {
    let mut i = 0;
    while i < steps.len() {
        if matches!(steps[i], Step::Thought { .. }) {
            let n = steps[i..].iter().take_while(|st| matches!(st, Step::Thought { .. })).count();
            if thought_is_open(s, &steps[i..i + n]) {
                return true;
            }
            i += n;
        } else {
            i += 1;
        }
    }
    false
}

/// Visual bottom overhang of a thought row (`TRIGGER_INSET` while shut, prose bottom half-leading
/// while open).
pub(super) fn thought_foot<S: TimelineHost>(s: &S, steps: &[Step]) -> f32 {
    let Some((key, has_details)) = thought_key_and_details(steps) else { return TRIGGER_INSET };
    let open = has_details && crate::disclosure::is_open(s, &key, s.timeline_detail().expanded(Category::Thinking));
    if open { crate::timeline::rhythm::prose_insets().1 } else { TRIGGER_INSET }
}

/// Visual bottom overhang of a standalone `Block::Calls` row (`rhythm` expects `TRIGGER_INSET`).
fn calls_foot<S: TimelineHost>(
    s: &S,
    session: &str,
    live: bool,
    kind: Calls,
    steps: &[Step],
    after_changes: bool,
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> f32 {
    match kind {
        Calls::Reads => TRIGGER_INSET,
        Calls::Files => if file_run_foot_is_flush(steps, output_after) { 0.0 } else { TRIGGER_INSET },
        Calls::One => {
            let Some(first) = steps.first() else { return TRIGGER_INSET };
            let has_images = first.tool_ref().is_some_and(|t| !t.files.is_empty());
            if has_images {
                return 0.0;
            }
            let cx = crate::tools::Ctx { session, live, sticky: 0.0 };
            if call(first).is_some_and(|c| crate::tools::shows_body_with(s, cx, &c, after_changes)) { 0.0 } else { TRIGGER_INSET }
        }
    }
}

/// Whether the model hasn't finished one of the thoughts in `steps`.
fn unfinished(steps: &[Step]) -> bool {
    steps.iter().any(|st| matches!(st, Step::Thought { took_ms: None, .. }))
}

/// Thoughts one after another (`ThoughtRow`, anomalyco/opencode#66349): "Thought" and how long
/// they took together, opening to each in turn; one thought is the same row. Untouched, it opens
/// wherever Timeline detail expands thinking, live and settled alike. It reads Thinking while the
/// model is writing one of them (`live`, the turn runs), or while the row stands at the end of a
/// running turn (`thinking`: `TimelineRow.Thinking`). Its first thought's key holds it open or
/// shut (`row.tsx`: `group.refs[0].partID`), in a group and on its own row alike.
pub fn thoughts<S: TimelineHost>(s: &S, p: &Pal, steps: &[Step], live: bool, thinking: bool, fade: f32) -> El {
    thoughts_in_row(s, p, steps, &[], live, thinking, fade, crate::style::sticky_top(), None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn thoughts_in_row<S: TimelineHost>(s: &S, p: &Pal, steps: &[Step], stream_meta: &[ThoughtStreamMeta], live: bool, thinking: bool, fade: f32, sticky: f32, row_key: Option<&str>) -> El {
    let Some(Step::Thought { msg, index, .. }) = steps.first() else { return col() };
    let key = format!("r-{msg}-{index}");
    let thinking = thinking || (live && unfinished(steps));
    let parts: Vec<ThoughtPart> = steps
        .iter()
        .filter_map(|st| match st {
            Step::Thought { body, took_ms, .. } => Some(ThoughtPart { body, streaming: live && took_ms.is_none() }),
            _ => None,
        })
        .collect();
    // What they took together, added up before it's rounded (`thought.tsx:24-31`); sub-second
    // runs (`< 1000 ms`) omit a `"0s"` subtitle.
    let took: Option<i64> = steps
        .iter()
        .map(|st| match st {
            Step::Thought { took_ms, .. } => *took_ms,
            _ => None,
        })
        .sum();
    let secs = took.filter(|&ms| !thinking && ms >= 1000).map(|ms| (ms as f64 / 1000.0).round() as i64);
    let open = crate::disclosure::is_open(s, &key, s.timeline_detail().expanded(Category::Thinking));
    reasoning_in_row::<S>(s, p, &key, row_key, &parts, stream_meta, secs, thinking, open, fade, sticky).key(key)
}

/// An events row on its own (`TimelineEventRow`), keyed `key`: subagents and background shells
/// launched together, or reporting back one after another.
pub fn events<S: TimelineHost>(s: &S, p: &Pal, session: &str, key: &str, steps: &[Step]) -> El {
    let open = s.expanded().contains(key);
    let list: Vec<events::Event> = steps.iter().filter_map(activity::step_event).collect();
    let hint = list.iter().filter(|e| e.title.is_some()).count() as f32 * ROW_MIN_H;
    event_row::view(
        s,
        p,
        session,
        key,
        &list,
        open,
        crate::disclosure::toggle_group_with::<S>(key.to_owned(), hint),
        crate::disclosure::collapse_group::<S>(key.to_owned()),
    )
}

/// Renders a non-text [`super::Block`] at `block` inside `blocks` with cross-block script output
/// placement (`opencode#66509`).
#[allow(clippy::too_many_arguments)]
pub fn block_row<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    blocks: &[super::Block<'_>],
    block: usize,
    turn: std::ops::Range<usize>,
    live: bool,
    fade: f32,
    pt: f32,
    flat: bool,
) -> El {
    let placement = super::script_output_for_blocks(blocks, flat);
    match blocks.get(block) {
        Some(super::Block::Group { key, steps, at }) => group(s, p, session, key, steps, at, turn, live, fade, &placement.after_changes).pt(pt),
        Some(super::Block::Events { key, steps, .. }) => events(s, p, session, key, steps).pt(pt),
        Some(super::Block::Subagent { step, .. }) => subagent(s, p, session, step, block).pt(pt),
        Some(super::Block::Question { id, status, payload, .. }) => crate::question_row::view(s, p, session, id, status, payload).pt(pt),
        Some(super::Block::Secret { id, status, payload, .. }) => crate::tools::secret::view(s, p, session, id, status, payload).pt(pt),
        Some(super::Block::Thought { steps, live: thinking, .. }) => thought_row(s, p, steps, live, *thinking, fade, pt),
        Some(super::Block::Calls { kind, steps, .. }) => {
            let after = *kind == Calls::One
                && steps.first().and_then(Step::tool_ref).is_some_and(|t| placement.after_changes.contains(t.id));
            calls_row(s, p, session, *kind, steps, live, after, &placement.output_after, pt)
        }
        _ => col(),
    }
}

/// Standalone thought block with its bottom overhang trim applied (`Block::Thought`).
pub fn thought_row<S: TimelineHost>(s: &S, p: &Pal, steps: &[Step], live: bool, thinking: bool, fade: f32, pt: f32) -> El {
    thought_row_with_stream(s, p, steps, &[], live, thinking, fade, pt)
}

/// Like [`thought_row`], threading per-part incremental Markdown streaming metadata into
/// [`crate::style::reasoning_body`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn thought_row_with_stream<S: TimelineHost>(s: &S, p: &Pal, steps: &[Step], stream_meta: &[ThoughtStreamMeta], live: bool, thinking: bool, fade: f32, pt: f32) -> El {
    let foot = thought_foot(s, steps);
    thoughts_in_row(s, p, steps, stream_meta, live, live && thinking, fade, crate::style::sticky_top(), None).pt(pt).pb((TRIGGER_INSET - foot).max(0.0))
}

/// Standalone calls block with its bottom overhang trim applied (`Block::Calls`).
#[allow(clippy::too_many_arguments)]
pub fn calls_row<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    kind: Calls,
    steps: &[Step],
    live: bool,
    after_changes: bool,
    output_after: &std::collections::HashMap<String, (&str, String)>,
    pt: f32,
) -> El {
    let foot = calls_foot(s, session, live, kind, steps, after_changes, output_after);
    calls(s, p, session, kind, steps, live, after_changes, output_after).pt(pt).pb((TRIGGER_INSET - foot).max(0.0))
}

/// Calls on their own row (`AssistantContent`, `SessionReadToolGroup`, `FileGroup`), drawn as
/// they draw in a group: one call, plain reads sharing a line, or edits sharing a file card.
#[allow(clippy::too_many_arguments)]
pub fn calls<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    kind: Calls,
    steps: &[Step],
    live: bool,
    after_changes: bool,
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> El {
    let cx = crate::tools::Ctx { session, live, sticky: crate::style::sticky_top() };
    if kind == Calls::Files {
        return file_runs(s, p, cx, steps, output_after);
    }
    let calls: Vec<crate::tools::Call> = steps.iter().filter_map(call).collect();
    let Some(first) = calls.first() else { return col() };
    match kind {
        Calls::Reads => col().key(format!("reads-{}", first.id)).w_full().child(crate::tools::cached(s, p, cx, &calls, || crate::tools::read_group(s, p, cx, &calls))),
        Calls::Files => col(),
        Calls::One => {
            let files = steps[0].tool_ref().map_or(&[][..], |t| t.files);
            let gal = if s.transcript_media() && !files.is_empty() {
                let cfg = crate::media::Config::read(true, s.knobs());
                let turn_named = if cfg.dedupe == crate::media::Dedupe::Reply || cfg.strip == crate::media::Strip::Named {
                    s.with_transcript(session, |t| {
                        let idx = t.messages.iter().position(|m| match m {
                            opencode_kit::model::Message::Assistant(a) => a.parts.iter().any(|part| matches!(part, opencode_kit::model::Part::Tool(tp) if &*tp.id == first.id)),
                            opencode_kit::model::Message::Note { step, .. } => step.parts.iter().any(|part| matches!(part, opencode_kit::model::Part::Tool(tp) if &*tp.id == first.id)),
                            _ => false,
                        })?;
                        let range = crate::media::turn::turn_range(t, idx);
                        Some(crate::media::turn::turn_media(&t.messages[range], "", &[]))
                    })
                    .flatten()
                    .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let named = if cfg.dedupe == crate::media::Dedupe::Reply { turn_named.as_slice() } else { &[] };
                let promoted = if cfg.strip == crate::media::Strip::Named { turn_named.as_slice() } else { &[] };
                crate::media::tools::gallery_for_tool(s, p, &format!("step-images-{}", first.id), files, named, promoted, cfg.strip)
            } else {
                crate::images::gallery(s, p, &format!("step-images-{}", first.id), files, false, 0.0, None)
            };
            col().key(format!("step-{}", first.id)).w_full().child(crate::tools::view_with(s, p, cx, first, after_changes))
                .children(gal.map(|g| g.pt(SCRIPT_CHANGE_GAP)))
        }
    }
}

/// A subagent's event on its row (`timeline-subagent`): nothing while its call is still being
/// written.
pub fn subagent<S: TimelineHost>(s: &S, p: &Pal, session: &str, step: &Step, stagger: usize) -> El {
    let call = step.tool_ref().map(|t| (t.id, t.status));
    activity::step_event(step).map_or_else(col, |e| event_row::subagent_with(s, p, session, &e, call, stagger))
}

/// What keys a row of files: its first call's id, or its first change's.
pub(super) fn file_key(st: &Step) -> String {
    match st {
        Step::Change { msg, script, index, .. } => crate::tools::script::change_id(msg, script, *index),
        st if st.tool_ref().is_some() => st.tool_ref().map_or_else(String::new, |t| t.id.to_owned()),
        _ => String::new(),
    }
}

/// Edits and a script's changes in one row, as runs in the order they happened
/// (`session-ui/src/tools/file-runs.ts`'s `fileRuns`, `FileChangeRuns`): calls one after another
/// share one card of files, and each script's changes follow as its own cards
/// ([`crate::tools::script::changes`]).
pub(super) fn file_runs_owned<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: crate::tools::Ctx,
    steps: &[Step],
    output_after: &std::collections::HashMap<String, (String, String)>,
) -> El {
    let borrowed: std::collections::HashMap<String, (&str, String)> =
        output_after.iter().map(|(k, (sid, txt))| (k.clone(), (sid.as_str(), txt.clone()))).collect();
    file_runs(s, p, cx, steps, &borrowed)
}

fn file_runs<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: crate::tools::Ctx,
    steps: &[Step],
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> El {
    let Some(first) = steps.first() else { return col() };
    let mut out = col().key(format!("files-{}", file_key(first))).w_full().gap(crate::tools::script::CARD_GAP);
    let mut i = 0;
    while i < steps.len() {
        let changes = script_change(&steps[i]);
        let n = steps[i..].iter().take_while(|st| script_change(st) == changes).count();
        let run = &steps[i..i + n];
        out = out.child(if changes {
            let list: Vec<(&str, &str, usize, &opencode_kit::model::ToolFileSummary, &opencode_kit::model::ToolPayload)> = run.iter().filter_map(|st| match st {
                Step::Change { msg, script, index, file, payload } => Some((*msg, *script, *index, *file, *payload)),
                _ => None,
            }).collect();
            crate::tools::script::changes(s, p, cx, &list, output_after).key(format!("run-{}", file_key(&run[0])))
        } else {
            let calls: Vec<crate::tools::Call> = run.iter().filter_map(call).collect();
            col().key(format!("run-{}", file_key(&run[0]))).w_full().child(crate::tools::cached(s, p, cx, &calls, || crate::tools::file_group(s, p, cx, &calls)))
        });
        i += n;
    }
    out
}
