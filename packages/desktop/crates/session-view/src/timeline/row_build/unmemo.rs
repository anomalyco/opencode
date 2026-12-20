//! Unmemoized fallback row builder for assistant turn blocks ([`super::turn`]).

use std::collections::HashMap;

use opencode_kit::model::Transcript;
use rune::El;

use super::super::super::group_hash::{extra_after_for, steps_from_locs};
use super::super::super::{Projection, RowSpec, TurnRow, TurnRowKind};
use super::super::stream_key::ReasoningPace;
use super::TurnSpan;
use super::hash::{fold_span_inner, steps_through_last, with_calls_output_after};
use crate::TimelineHost;
use crate::detail::Category;
use crate::disclosure::Disclosure;
use crate::palette::Pal;
use crate::style::ThoughtStreamMeta;
use crate::turns::{Block, Step};

type ScriptOutputs<'a> = HashMap<String, crate::tools::script::ScriptOutputMeta<&'a str>>;

struct UnmemoCall<'a> {
    spec: &'a RowSpec,
    t: &'a Transcript,
    proj: &'a Projection,
    fade: f32,
    span: TurnSpan,
    block: usize,
}

struct UnmemoScanArgs<'a> {
    mi: usize,
    pi: usize,
    msg: &'a str,
    body: &'a str,
    part_streaming: bool,
    pace: ReasoningPace,
}

struct UnmemoThoughtArgs {
    live: bool,
    thinking: bool,
    row_streaming: bool,
    adaptive: bool,
    release_floor: bool,
    room: f32,
}

mod ops {
    use std::collections::HashSet;
    use std::ops::Range;
    use std::rc::Rc;

    use opencode_kit::model::{ToolPayload, ToolStatus};
    use rune::El;

    use super::super::super::super::GroupLocs;
    use super::super::super::super::group_hash;
    use super::super::super::stream_key;
    use super::{ScriptOutputs, UnmemoCall, UnmemoScanArgs, UnmemoThoughtArgs};
    use crate::TimelineHost;
    use crate::detail::Detail;
    use crate::disclosure::Disclosures;
    use crate::palette::Pal;
    use crate::style::ThoughtStreamMeta;
    use crate::turns::plan::GroupPlan;
    use crate::turns::{self, Block, Step};

    pub(super) trait UnmemoOps: 'static {
        fn timeline_detail(&self) -> Detail;
        fn full_codemode(&self, session: &str) -> bool;
        fn flatten_code_mode(&self) -> bool;
        fn expanded(&self) -> &Disclosures;
        fn resolve_plan(&self, c: &UnmemoCall<'_>, group: &Rc<GroupLocs>, flags: [bool; 3]) -> Option<Rc<GroupPlan>>;
        fn build_planned(&self, c: &UnmemoCall<'_>, p: &Pal, plan: &Rc<GroupPlan>, range: Range<usize>, live: bool) -> El;
        fn build_group(&self, c: &UnmemoCall<'_>, p: &Pal, steps: &[Step<'_>], group: &Rc<GroupLocs>, range: Range<usize>, extra: (&HashSet<&str>, bool)) -> El;
        fn build_events(&self, c: &UnmemoCall<'_>, p: &Pal, steps: &[Step<'_>]) -> El;
        fn build_subagent(&self, c: &UnmemoCall<'_>, p: &Pal, step: &Step<'_>) -> El;
        fn build_question(&self, c: &UnmemoCall<'_>, p: &Pal, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El;
        fn build_secret(&self, c: &UnmemoCall<'_>, p: &Pal, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El;
        fn reasoning_meta(&self, c: &UnmemoCall<'_>, a: &UnmemoScanArgs<'_>) -> ThoughtStreamMeta;
        fn build_thought(&self, c: &UnmemoCall<'_>, p: &Pal, steps: &[Step<'_>], meta: &[ThoughtStreamMeta], a: UnmemoThoughtArgs) -> El;
        fn build_calls(&self, c: &UnmemoCall<'_>, p: &Pal, steps: &[Step<'_>], kf: (turns::Calls, bool, bool), out_after: &ScriptOutputs<'_>) -> El;
        fn session_revert(&self, session: &str) -> Option<&str>;
        fn session_stopped(&self, session: &str) -> bool;
        fn build_text(&self, c: &UnmemoCall<'_>, p: &Pal, mi: usize, part: usize, body: &str, live: bool) -> El;
        fn build_block(&self, c: &UnmemoCall<'_>, p: &Pal, blocks: &[Block<'_>], range: Range<usize>, turn_live: bool, flat_exec: bool) -> El;
    }

    const _: Option<&dyn UnmemoOps> = None;

    impl<S: TimelineHost> UnmemoOps for S {
        fn timeline_detail(&self) -> Detail { <S as TimelineHost>::timeline_detail(self) }
        fn full_codemode(&self, session: &str) -> bool { <S as TimelineHost>::full_codemode(self, session) }
        fn flatten_code_mode(&self) -> bool { <S as TimelineHost>::flatten_code_mode(self) }
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn resolve_plan(&self, c: &UnmemoCall<'_>, group: &Rc<GroupLocs>, [live, after, mounted]: [bool; 3]) -> Option<Rc<GroupPlan>> {
            group_hash::plan::resolve(self, c.t, &c.spec.key, c.span.start, group, live, after, mounted).map(|p| p.plan)
        }
        fn build_planned(&self, c: &UnmemoCall<'_>, p: &Pal, plan: &Rc<GroupPlan>, range: Range<usize>, live: bool) -> El {
            c.spec.wrap(self, turns::planned_group(self, p, &c.t.session, &c.spec.key, plan, &c.t.messages, range, live, c.fade).pt(c.span.pt))
        }
        fn build_group(&self, c: &UnmemoCall<'_>, p: &Pal, steps: &[Step<'_>], group: &Rc<GroupLocs>, range: Range<usize>, (extra_after, live): (&HashSet<&str>, bool)) -> El {
            c.spec.wrap(self, turns::group(self, p, &c.t.session, &c.spec.key, steps, group, range, live, c.fade, extra_after).pt(c.span.pt))
        }
        fn build_events(&self, c: &UnmemoCall<'_>, p: &Pal, steps: &[Step<'_>]) -> El {
            c.spec.wrap(self, turns::events_row(self, p, &c.t.session, &c.spec.key, steps).pt(c.span.pt))
        }
        fn build_subagent(&self, c: &UnmemoCall<'_>, p: &Pal, step: &Step<'_>) -> El {
            c.spec.wrap(self, turns::subagent_row(self, p, &c.t.session, step, c.block).pt(c.span.pt))
        }
        fn build_question(&self, c: &UnmemoCall<'_>, p: &Pal, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
            c.spec.wrap_question(self, id, status, payload, crate::question_row::view(self, p, &c.t.session, id, status, payload).pt(c.span.pt))
        }
        fn build_secret(&self, c: &UnmemoCall<'_>, p: &Pal, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
            c.spec.wrap(self, crate::tools::secret::view(self, p, &c.t.session, id, status, payload).pt(c.span.pt))
        }
        fn reasoning_meta(&self, c: &UnmemoCall<'_>, a: &UnmemoScanArgs<'_>) -> ThoughtStreamMeta {
            stream_key::reasoning_scan_and_meta(self, c.t, a.mi, a.pi, a.msg, &c.spec.key, a.body, a.part_streaming, c.fade, a.pace).1
        }
        fn build_thought(&self, c: &UnmemoCall<'_>, p: &Pal, steps: &[Step<'_>], meta: &[ThoughtStreamMeta], a: UnmemoThoughtArgs) -> El {
            c.spec.wrap_thought(
                self, steps, a.row_streaming, a.adaptive, a.release_floor, a.room,
                turns::thought_row_with_stream(self, p, steps, meta, a.live, a.thinking, c.fade, c.span.pt),
            )
        }
        fn build_calls(&self, c: &UnmemoCall<'_>, p: &Pal, steps: &[Step<'_>], (ckind, live, after): (turns::Calls, bool, bool), out_after: &ScriptOutputs<'_>) -> El {
            c.spec.wrap_calls(
                self, &c.t.session, ckind, steps, live, after,
                turns::calls_row(self, p, &c.t.session, ckind, steps, live, after, out_after, c.span.pt),
            )
        }
        fn session_revert(&self, session: &str) -> Option<&str> { <S as TimelineHost>::session_revert(self, session) }
        fn session_stopped(&self, session: &str) -> bool { <S as TimelineHost>::is_session_stopped(self, session) }
        fn build_text(&self, c: &UnmemoCall<'_>, p: &Pal, mi: usize, part: usize, body: &str, live: bool) -> El {
            c.spec.text_row(self, p, c.t, mi, part, body, c.fade, live, c.span.pt, c.proj, None)
        }
        fn build_block(&self, c: &UnmemoCall<'_>, p: &Pal, blocks: &[Block<'_>], range: Range<usize>, turn_live: bool, flat_exec: bool) -> El {
            c.spec.wrap_block(
                self, &c.t.session, blocks, c.block, turn_live, flat_exec,
                turns::block_row(self, p, &c.t.session, blocks, c.block, range, turn_live, c.fade, c.span.pt, flat_exec),
            )
        }
    }
}

#[inline(never)]
fn build_turn_unmemoized_inner(
    s: &dyn ops::UnmemoOps,
    p: &Pal,
    c: &UnmemoCall<'_>,
    row: &TurnRow,
) -> El {
    let TurnSpan { start, end, .. } = c.span;
    let detail = s.timeline_detail();
    let script_diffs = s.full_codemode(&c.t.session);
    let flatten_cm = s.flatten_code_mode();
    let (end, turn_live) = c.proj.turn_bounds(start, end, row.live);
    let live = turn_live && row.live;
    let flat_exec = script_diffs && !flatten_cm;
    match &row.kind {
        TurnRowKind::Group { after_changes, group, fold } => {
            let expanded = s.expanded();
            let mounted = expanded.contains(&c.spec.key)
                || matches!(expanded.get(&c.spec.key), Some(Disclosure::Shutting { .. }));
            if fold.is_none()
                && let Some(last) = group.last()
                && let Some(plan) =
                    s.resolve_plan(c, group, [live, flat_exec && *after_changes, mounted])
            {
                let span = start..start + last.entry as usize + 1;
                return s.build_planned(c, p, &plan, span, live);
            }
            if let Some((grp_end, steps)) = steps_through_last(c.t, start, group, script_diffs) {
                let extra_after = extra_after_for(&steps, flat_exec && *after_changes);
                return s.build_group(c, p, &steps, group, start..grp_end, (&extra_after, live));
            }
        }
        TurnRowKind::Events { group } => {
            if let Some((_, steps)) = steps_through_last(c.t, start, group, script_diffs) {
                return s.build_events(c, p, &steps);
            }
        }
        TurnRowKind::Subagent { loc: at } => {
            if let Some(step) = at.step(&c.t.messages[start..end], script_diffs) {
                return s.build_subagent(c, p, &step);
            }
        }
        TurnRowKind::Question { loc: at } => {
            if let Some(Step::Tool { id, status, payload, .. }) =
                at.step(&c.t.messages[start..end], script_diffs)
            {
                return s.build_question(c, p, id, status, payload);
            }
        }
        TurnRowKind::Secret { loc: at } => {
            if let Some(Step::Tool { id, status, payload, .. }) =
                at.step(&c.t.messages[start..end], script_diffs)
            {
                return s.build_secret(c, p, id, status, payload);
            }
        }
        TurnRowKind::Thought { thinking, group } => {
            if let Some((_, steps)) = steps_through_last(c.t, start, group, script_diffs) {
                let default_open = detail.expanded(Category::Thinking);
                let expanded = s.expanded();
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
                            Step::Thought { msg, body, took_ms, .. } => {
                                let part_streaming = live && took_ms.is_none();
                                if !part_streaming && body.is_settled() {
                                    return Some(ThoughtStreamMeta::default());
                                }
                                let cow = body.as_cow();
                                let meta = s.reasoning_meta(
                                    c,
                                    &UnmemoScanArgs {
                                        mi: start + loc.entry as usize,
                                        pi: loc.part as usize,
                                        msg,
                                        body: cow.as_ref(),
                                        part_streaming,
                                        pace,
                                    },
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
                let adaptive = streaming_meta
                    .is_some_and(|m| m.trim.is_some_and(|t| t > 0.0))
                    && !release_floor;
                let room = if row_streaming {
                    c.spec.stream_room(c.proj)
                } else {
                    0.0
                };
                return s.build_thought(
                    c,
                    p,
                    &steps,
                    &stream_meta,
                    UnmemoThoughtArgs {
                        live,
                        thinking: *thinking,
                        row_streaming,
                        adaptive,
                        release_floor,
                        room,
                    },
                );
            }
        }
        TurnRowKind::Calls { kind: ckind, after_changes, script_loc, group } => {
            if let Some(last) = group.last() {
                let hi_entry = script_loc.map_or(last.entry, |sl| sl.entry.max(last.entry));
                let slice = &c.t.messages[start..start + hi_entry as usize + 1];
                if let Some(steps) = steps_from_locs(group, slice, script_diffs) {
                    let after = flat_exec && *after_changes;
                    return with_calls_output_after(
                        script_loc.filter(|_| flat_exec),
                        slice,
                        script_diffs,
                        &steps,
                        |out_after| s.build_calls(c, p, &steps, (*ckind, live, after), out_after),
                    );
                }
            }
        }
        TurnRowKind::Fallback { .. } => {}
    }
    let visible = &c.t.messages[..c.t.visible_len(s.session_revert(&c.t.session))];
    let blocks = fold_span_inner(
        c.t,
        visible,
        start..end,
        &detail,
        [turn_live, s.session_stopped(&c.t.session), script_diffs, flatten_cm],
    );
    match blocks.get(c.block) {
        Some(Block::Text { body, live, msg, part, .. }) => {
            let mi = start + msg;
            body.with_str(|b| s.build_text(c, p, mi, *part, b, *live))
        }
        _ => s.build_block(c, p, &blocks, start..end, turn_live, flat_exec),
    }
}

#[inline]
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
    build_turn_unmemoized_inner(
        s,
        p,
        &UnmemoCall { spec, t, proj, fade, span, block: row.block as usize },
        row,
    )
}
