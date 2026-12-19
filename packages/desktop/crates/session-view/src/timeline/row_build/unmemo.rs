//! Unmemoized fallback row builder for assistant turn blocks ([`super::turn`]).

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::model::{ToolPayload, ToolStatus, Transcript};
use rune::El;

use super::super::super::group_hash::{self, extra_after_for, steps_from_locs};
use super::super::super::{GroupLocs, Projection, RowSpec, TurnRow, TurnRowKind};
use super::super::stream_key::{self, ReasoningPace};
use super::TurnSpan;
use super::hash::{fold_span_inner, steps_through_last, with_calls_output_after};
use crate::TimelineHost;
use crate::detail::{Category, Detail};
use crate::disclosure::{Disclosure, Disclosures};
use crate::palette::Pal;
use crate::style::ThoughtStreamMeta;
use crate::turns::plan::GroupPlan;
use crate::turns::{self, Block, Step};

type BuildGroupFn<'a> =
    dyn Fn(&[Step<'_>], &Rc<GroupLocs>, Range<usize>, bool, &HashSet<&str>) -> El + 'a;
type BuildCallsFn<'a> = dyn Fn(
        turns::Calls,
        &[Step<'_>],
        bool,
        bool,
        &HashMap<String, crate::tools::script::ScriptOutputMeta<&str>>,
    ) -> El
    + 'a;
type BuildTextFn<'a> = dyn Fn(usize, usize, &str, bool) -> El + 'a;

struct UnmemoHooks<'a> {
    expanded: &'a dyn Fn() -> &'a Disclosures,
    resolve_plan: &'a dyn Fn(&Rc<GroupLocs>, bool, bool, bool) -> Option<Rc<GroupPlan>>,
    build_planned: &'a dyn Fn(&Rc<GroupPlan>, Range<usize>, bool) -> El,
    build_group: &'a BuildGroupFn<'a>,
    build_events: &'a dyn Fn(&[Step<'_>]) -> El,
    build_subagent: &'a dyn Fn(&Step<'_>) -> El,
    build_question: &'a dyn Fn(&str, &ToolStatus, &ToolPayload) -> El,
    build_secret: &'a dyn Fn(&str, &ToolStatus, &ToolPayload) -> El,
    reasoning_meta: &'a dyn Fn(usize, usize, &str, &str, bool, ReasoningPace) -> ThoughtStreamMeta,
    build_thought: &'a dyn Fn(&[Step<'_>], &[ThoughtStreamMeta], bool, bool, bool, bool, bool) -> El,
    build_calls: &'a BuildCallsFn<'a>,
    session_revert: &'a dyn Fn() -> Option<&'a str>,
    session_stopped: &'a dyn Fn() -> bool,
    build_text: &'a BuildTextFn<'a>,
    build_block: &'a dyn Fn(&[Block<'_>], Range<usize>, bool, bool) -> El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn build_turn_unmemoized_inner(
    spec: &RowSpec,
    t: &Transcript,
    proj: &Projection,
    span: TurnSpan,
    row: &TurnRow,
    detail: &Detail,
    (script_diffs, flatten_cm): (bool, bool),
    hooks: &UnmemoHooks<'_>,
) -> El {
    let TurnSpan { start, end, .. } = span;
    let block = row.block as usize;
    let (end, turn_live) = proj.turn_bounds(start, end, row.live);
    let live = turn_live && row.live;
    let flat_exec = script_diffs && !flatten_cm;
    match &row.kind {
        TurnRowKind::Group {
            after_changes,
            group,
            fold,
        } => {
            let expanded = (hooks.expanded)();
            let mounted = expanded.contains(&spec.key)
                || matches!(expanded.get(&spec.key), Some(Disclosure::Shutting { .. }));
            if fold.is_none()
                && let Some(last) = group.last()
                && let Some(plan) =
                    (hooks.resolve_plan)(group, live, flat_exec && *after_changes, mounted)
            {
                let span = start..start + last.entry as usize + 1;
                return (hooks.build_planned)(&plan, span, live);
            }
            if let Some((grp_end, steps)) = steps_through_last(t, start, group, script_diffs) {
                let extra_after = extra_after_for(&steps, flat_exec && *after_changes);
                return (hooks.build_group)(&steps, group, start..grp_end, live, &extra_after);
            }
        }
        TurnRowKind::Events { group } => {
            if let Some((_, steps)) = steps_through_last(t, start, group, script_diffs) {
                return (hooks.build_events)(&steps);
            }
        }
        TurnRowKind::Subagent { loc: at } => {
            if let Some(step) = at.step(&t.messages[start..end], script_diffs) {
                return (hooks.build_subagent)(&step);
            }
        }
        TurnRowKind::Question { loc: at } => {
            if let Some(Step::Tool {
                id,
                status,
                payload,
                ..
            }) = at.step(&t.messages[start..end], script_diffs)
            {
                return (hooks.build_question)(id, status, payload);
            }
        }
        TurnRowKind::Secret { loc: at } => {
            if let Some(Step::Tool {
                id,
                status,
                payload,
                ..
            }) = at.step(&t.messages[start..end], script_diffs)
            {
                return (hooks.build_secret)(id, status, payload);
            }
        }
        TurnRowKind::Thought { thinking, group } => {
            if let Some((_, steps)) = steps_through_last(t, start, group, script_diffs) {
                let default_open = detail.expanded(Category::Thinking);
                let expanded = (hooks.expanded)();
                let (open, shutting, settled_open) = match steps.first() {
                    Some(Step::Thought { msg, index, .. }) => {
                        crate::disclosure::with_thought_key(msg, *index, |rkey| {
                            let o = expanded.get(rkey).map_or(default_open, Disclosure::is_open);
                            (
                                o,
                                !o && matches!(expanded.get(rkey), Some(Disclosure::Shutting { .. })),
                                o && expanded.is_settled_open(rkey, default_open),
                            )
                        })
                    }
                    _ => (false, false, false),
                };
                let pace = ReasoningPace::from_disclosure(settled_open, shutting);
                let mut streaming_meta: Option<ThoughtStreamMeta> = None;
                let stream_meta: Vec<_> = if open || shutting {
                    steps
                        .iter()
                        .zip(group.iter())
                        .filter_map(|(st, loc)| match st {
                            Step::Thought {
                                msg, body, took_ms, ..
                            } => {
                                let part_streaming = live && took_ms.is_none();
                                if !part_streaming && body.is_settled() {
                                    return Some(ThoughtStreamMeta::default());
                                }
                                let cow = body.as_cow();
                                let meta = (hooks.reasoning_meta)(
                                    start + loc.entry as usize,
                                    loc.part as usize,
                                    msg,
                                    cow.as_ref(),
                                    part_streaming,
                                    pace,
                                );
                                if part_streaming {
                                    streaming_meta = Some(meta);
                                }
                                Some(meta)
                            }
                            _ => None,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let row_streaming = live && settled_open && !shutting && streaming_meta.is_some();
                let release_floor = streaming_meta.is_some_and(|m| m.release_floor);
                let adaptive = streaming_meta.is_some_and(|m| m.trim.is_some_and(|t| t > 0.0)) && !release_floor;
                return (hooks.build_thought)(
                    &steps,
                    &stream_meta,
                    live,
                    *thinking,
                    row_streaming,
                    adaptive,
                    release_floor,
                );
            }
        }
        TurnRowKind::Calls {
            kind: ckind,
            after_changes,
            script_loc,
            group,
        } => {
            if let Some(last) = group.last() {
                let hi_entry = script_loc.map_or(last.entry, |sl| sl.entry.max(last.entry));
                let slice = &t.messages[start..start + hi_entry as usize + 1];
                if let Some(steps) = steps_from_locs(group, slice, script_diffs) {
                    let after = flat_exec && *after_changes;
                    return with_calls_output_after(
                        script_loc.filter(|_| flat_exec),
                        slice,
                        script_diffs,
                        &steps,
                        |out_after| (hooks.build_calls)(*ckind, &steps, live, after, out_after),
                    );
                }
            }
        }
        TurnRowKind::Fallback { .. } => {}
    }
    let visible = &t.messages[..t.visible_len((hooks.session_revert)())];
    let blocks = fold_span_inner(
        t,
        visible,
        start..end,
        detail,
        [
            turn_live,
            (hooks.session_stopped)(),
            script_diffs,
            flatten_cm,
        ],
    );
    match blocks.get(block) {
        Some(Block::Text {
            body,
            live,
            msg,
            part,
            ..
        }) => {
            let mi = start + msg;
            body.with_str(|b| (hooks.build_text)(mi, *part, b, *live))
        }
        _ => (hooks.build_block)(&blocks, start..end, turn_live, flat_exec),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_turn_unmemoized<S: TimelineHost>(
    spec: &RowSpec,
    s: &S,
    p: &Pal,
    t: &Transcript,
    proj: &Projection,
    fade: f32,
    span: TurnSpan,
    row: &TurnRow,
) -> El {
    let pt = span.pt;
    let block = row.block as usize;
    let detail = s.timeline_detail();
    let script_diffs = s.full_codemode(&t.session);
    let flatten_cm = s.flatten_code_mode();
    build_turn_unmemoized_inner(
        spec,
        t,
        proj,
        span,
        row,
        &detail,
        (script_diffs, flatten_cm),
        &UnmemoHooks {
            expanded: &|| s.expanded(),
            resolve_plan: &|group, live, after, mounted| {
                group_hash::plan::resolve(s, t, &spec.key, span.start, group, live, after, mounted)
                    .map(|p| p.plan)
            },
            build_planned: &|plan, range, live| {
                spec.wrap(
                    s,
                    turns::planned_group(s, p, &t.session, &spec.key, plan, &t.messages, range, live, fade)
                        .pt(pt),
                )
            },
            build_group: &|steps, group, range, live, extra_after| {
                spec.wrap(
                    s,
                    turns::group(
                        s,
                        p,
                        &t.session,
                        &spec.key,
                        steps,
                        group,
                        range,
                        live,
                        fade,
                        extra_after,
                    )
                    .pt(pt),
                )
            },
            build_events: &|steps| {
                spec.wrap(
                    s,
                    turns::events_row(s, p, &t.session, &spec.key, steps).pt(pt),
                )
            },
            build_subagent: &|step| {
                spec.wrap(s, turns::subagent_row(s, p, &t.session, step, block).pt(pt))
            },
            build_question: &|id, status, payload| {
                spec.wrap_question(
                    s,
                    id,
                    status,
                    payload,
                    crate::question_row::view(s, p, &t.session, id, status, payload).pt(pt),
                )
            },
            build_secret: &|id, status, payload| {
                spec.wrap(
                    s,
                    crate::tools::secret::view(s, p, &t.session, id, status, payload).pt(pt),
                )
            },
            reasoning_meta: &|mi, pi, msg, body, part_streaming, pace| {
                stream_key::reasoning_scan_and_meta(
                    s,
                    t,
                    mi,
                    pi,
                    msg,
                    &spec.key,
                    body,
                    part_streaming,
                    fade,
                    pace,
                )
                .1
            },
            build_thought: &|steps, stream_meta, live, thinking, row_streaming, adaptive, release_floor| {
                let room = if row_streaming { spec.stream_room(proj) } else { 0.0 };
                spec.wrap_thought(
                    s,
                    steps,
                    row_streaming,
                    adaptive,
                    release_floor,
                    room,
                    turns::thought_row_with_stream(
                        s,
                        p,
                        steps,
                        stream_meta,
                        live,
                        thinking,
                        fade,
                        pt,
                    ),
                )
            },
            build_calls: &|ckind, steps, live, after, out_after| {
                spec.wrap_calls(
                    s,
                    &t.session,
                    ckind,
                    steps,
                    live,
                    after,
                    turns::calls_row(s, p, &t.session, ckind, steps, live, after, out_after, pt),
                )
            },
            session_revert: &|| s.session_revert(&t.session),
            session_stopped: &|| s.is_session_stopped(&t.session),
            build_text: &|mi, part, b, live| {
                spec.text_row(s, p, t, mi, part, b, fade, live, pt, proj, None)
            },
            build_block: &|blocks, range, turn_live, flat_exec| {
                spec.wrap_block(
                    s,
                    &t.session,
                    blocks,
                    block,
                    turn_live,
                    flat_exec,
                    turns::block_row(
                        s, p, &t.session, blocks, block, range, turn_live, fade, pt, flat_exec,
                    ),
                )
            },
        },
    )
}
