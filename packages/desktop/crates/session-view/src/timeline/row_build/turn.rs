//! Memoized and unmemoized row builders for assistant turn blocks (`RowContent::Turn`).

#[path = "hash.rs"]
mod hash;
mod inner;
#[path = "unmemo.rs"]
mod unmemo;

use opencode_kit::model::{Message, Transcript};
use rune::El;

use super::super::group_hash::RowMemoContext;
use super::super::stamp_cache::{CacheWrite, TimelineRowCtx};
use super::super::{Projection, RowSpec, TurnRow};
use super::RowShell;
use crate::TimelineHost;
use crate::palette::Pal;
use crate::turns::Block;

#[derive(Clone, Copy)]
pub(super) struct TurnSpan {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) pt: f32,
}

mod ops {
    use std::collections::HashSet;
    use std::ops::Range;
    use std::rc::Rc;

    use opencode_kit::model::{ToolPayload, ToolStatus};
    use rune::El;

    use super::super::super::group_hash::plan::Dependencies;
    use super::super::super::group_hash::{self, RowMemoContext, SubagentRowStamp, ToolsAuxStamp};
    use super::super::super::row_height::TextScan;
    use super::super::super::stamp_cache::{self, CacheWrite};
    use super::super::super::{GroupLocs, RowSpec};
    use super::super::{hold_math_if, stream_key};
    use super::fold_span;
    use super::inner::{
        CallsBuildArgs, GroupFallbackArgs, GroupOpenAux, ReasoningScanArgs, ScriptOutputs,
        StoreCalls, StorePlain, ThoughtBuildArgs, TurnCall, TurnRowOps,
    };
    use crate::TimelineHost;
    use crate::disclosure::Disclosures;
    use crate::palette::Pal;
    use crate::style::ThoughtStreamMeta;
    use crate::turns::plan::GroupPlan;
    use crate::turns::{self, Loc, Step};

    impl<S: TimelineHost> TurnRowOps for S {
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn transcript_media(&self) -> bool { <S as TimelineHost>::transcript_media(self) }
        fn resolve_plan(&self, c: &TurnCall<'_>, group: &Rc<GroupLocs>, [live, after, mounted]: [bool; 3]) -> Option<Rc<GroupPlan>> {
            group_hash::plan::resolve(self, c.t, &c.spec.key, c.span.start, group, live, after, mounted).map(|p| p.plan)
        }
        fn new_deps(&self, session: &str, steps: &[Step<'_>]) -> Dependencies {
            Dependencies::new(self, session, steps)
        }
        fn hold_math(&self) { hold_math_if(self, true); }
        fn deps_stamp(&self, deps: &Dependencies, session: &str, key: &str) -> u64 {
            deps.stamp(self, session, key)
        }
        fn slice_hash(&self, c: &TurnCall<'_>, detailed: bool, has_group: bool, range: Range<usize>) -> u64 {
            if detailed {
                group_hash::detail_of(self, c.t, range, &c.ctx.detail, c.ctx.script_diffs, c.ctx.flatten_cm)
            } else {
                group_hash::of(self, c.t, range, has_group, &c.ctx.detail, c.ctx.script_diffs, c.ctx.flatten_cm)
            }
        }
        fn tile_ver(&self, c: &TurnCall<'_>, row_key: &str, open: bool, group: &[Loc], range_end: usize) -> Option<u64> {
            group_hash::events_tile_stamp(self, &c.t.session, row_key, open, group, &c.t.messages[c.span.start..range_end], c.ctx.script_diffs)
        }
        fn group_settling(&self, key: &str, closed_hash: Option<u64>) -> bool {
            turns::group_settling(self, key, closed_hash)
        }
        fn hdr_stamp(&self, session: &str, disclosure: &str, mounted: bool) -> (u64, u64) {
            <S as TimelineHost>::ends(self).recall.marks(session).group_header_stamp(disclosure, mounted)
        }
        fn store_group(&self, c: &TurnCall<'_>, write: CacheWrite, ver_hash: u64, dep_end: usize, aux: Option<GroupOpenAux>) {
            stamp_cache::store_group(self, c.t, c.spec, c.proj, c.ctx, write, ver_hash, dep_end, aux);
        }
        fn build_planned(&self, c: &TurnCall<'_>, p: &Pal, plan: &Rc<GroupPlan>, range: Range<usize>, live: bool) -> El {
            c.spec.wrap(self, turns::planned_group(self, p, &c.t.session, &c.spec.key, plan, &c.t.messages, range, live, c.ctx.fade).pt(c.span.pt))
        }
        fn build_group(&self, c: &TurnCall<'_>, p: &Pal, steps: &[Step<'_>], group: &[Loc], range: Range<usize>, (extra_after, live): (&HashSet<&str>, bool)) -> El {
            c.spec.wrap(self, turns::group(self, p, &c.t.session, &c.spec.key, steps, group, range, live, c.ctx.fade, extra_after).pt(c.span.pt))
        }
        fn build_fallback(&self, c: &TurnCall<'_>, p: &Pal, g: GroupFallbackArgs) -> El {
            let visible = &c.t.messages[..c.t.visible_len(<S as TimelineHost>::session_revert(self, &c.t.session))];
            let blocks = fold_span(self, c.t, visible, c.span.start..g.end, g.turn_live);
            c.spec.wrap_block(
                self, &c.t.session, &blocks, g.block, g.turn_live, g.flat_exec,
                turns::block_row(self, p, &c.t.session, &blocks, g.block, c.span.start..g.end, g.turn_live, c.ctx.fade, c.span.pt, g.flat_exec),
            )
        }
        fn wrap(&self, spec: &RowSpec, el: El) -> El { spec.wrap(self, el) }
        fn build_events(&self, c: &TurnCall<'_>, p: &Pal, steps: &[Step<'_>]) -> El {
            c.spec.wrap(self, turns::events_row(self, p, &c.t.session, &c.spec.key, steps).pt(c.span.pt))
        }
        fn subagent_row_stamp(&self, session: &str, step: &Step<'_>) -> SubagentRowStamp {
            group_hash::subagent_row_stamp(self, session, step)
        }
        fn is_subagent_running(&self, c: &TurnCall<'_>, step: &Step<'_>, sub: &SubagentRowStamp) -> bool {
            stamp_cache::is_subagent_running(self, &c.t.session, c.ctx.tiles(), step, sub)
        }
        fn build_subagent(&self, c: &TurnCall<'_>, p: &Pal, step: &Step<'_>, block: usize) -> El {
            c.spec.wrap(self, turns::subagent_row(self, p, &c.t.session, step, block).pt(c.span.pt))
        }
        fn tool_row_action_version(&self, id: &str) -> u64 {
            <S as TimelineHost>::tool_row_action_version(self, id)
        }
        fn session_directory(&self, session: &str) -> Option<&str> {
            <S as TimelineHost>::session_directory(self, session)
        }
        fn copied_stamp(&self) -> u64 { crate::copied::stamp(self) }
        fn code_blocks_version(&self) -> u64 { <S as TimelineHost>::code_blocks_version(self) }
        fn store_plain(&self, c: &TurnCall<'_>, a: StorePlain, action_id: Option<&str>) {
            let ids: Box<[Box<str>]> = match action_id {
                Some(id) => Box::from([Box::<str>::from(id)]),
                None => Box::new([]),
            };
            stamp_cache::store(self, c.t, c.spec, c.proj, c.ctx, a.write, a.ver_hash, a.dep_end, a.math, a.math, None, ids);
        }
        fn build_question(&self, c: &TurnCall<'_>, p: &Pal, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
            c.spec.wrap_question(self, id, status, payload, crate::question_row::view(self, p, &c.t.session, id, status, payload).pt(c.span.pt))
        }
        fn build_secret(&self, c: &TurnCall<'_>, p: &Pal, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
            c.spec.wrap(self, crate::tools::secret::view(self, p, &c.t.session, id, status, payload).pt(c.span.pt))
        }
        fn reasoning_scan(&self, c: &TurnCall<'_>, a: &ReasoningScanArgs<'_>) -> (TextScan, ThoughtStreamMeta) {
            stream_key::reasoning_scan_and_meta(self, c.t, a.mi, a.pi, a.msg, &c.spec.key, a.body, a.part_streaming, c.ctx.fade, a.pace)
        }
        fn diagram_open_id(&self) -> Option<u64> { <S as TimelineHost>::diagrams(self).open_id() }
        fn build_thought(&self, c: &TurnCall<'_>, p: &Pal, steps: &[Step<'_>], meta: &[ThoughtStreamMeta], a: ThoughtBuildArgs) -> El {
            c.spec.wrap_thought(
                self, steps, a.row_streaming, a.adaptive, a.release_floor, a.room,
                turns::thought_row_with_stream(self, p, steps, meta, a.live, a.thinking, c.ctx.fade, c.span.pt),
            )
        }
        fn tools_aux(&self, cx: RowMemoContext<'_>, steps: &[Step<'_>]) -> ToolsAuxStamp<'_> {
            cx.tools_aux(self, steps)
        }
        fn has_open_fallback(&self, session: &str, steps: &[Step<'_>]) -> bool {
            crate::tools::script::has_open_fallback(self, session, steps)
        }
        fn script_file_version(&self, session: &str) -> u64 {
            <S as TimelineHost>::script_file_version(self, session)
        }
        fn store_calls(&self, c: &TurnCall<'_>, a: StoreCalls, steps: &[Step<'_>]) {
            stamp_cache::store_with_files(
                self, c.t, c.spec, c.proj, c.ctx, a.write, a.ver_hash, a.dep_end,
                false, false, Some(<S as TimelineHost>::shell_output_version(self)), a.script_file_ver,
                stamp_cache::collect_action_ids(steps),
            );
        }
        fn build_calls(&self, c: &TurnCall<'_>, p: &Pal, steps: &[Step<'_>], a: CallsBuildArgs, out_after: &ScriptOutputs<'_>) -> El {
            c.spec.wrap_calls(
                self, &c.t.session, a.kind, steps, a.live, a.after,
                turns::calls_row(self, p, &c.t.session, a.kind, steps, a.live, a.after, out_after, c.span.pt),
            )
        }
    }
}

impl RowSpec {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn memo_turn_row<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        proj: &Projection,
        ctx: &TimelineRowCtx,
        cx: &RowMemoContext<'_>,
        shell: Option<RowShell<'_>>,
        cache: Option<CacheWrite>,
        span: TurnSpan,
        row: &TurnRow,
    ) -> Option<El> {
        inner::memo_turn_row(
            s,
            p,
            &inner::TurnCall { spec: self, t, proj, ctx, cx: *cx, shell, cache, span },
            row,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_turn_unmemoized<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        proj: &Projection,
        fade: f32,
        span: TurnSpan,
        row: &TurnRow,
    ) -> El {
        unmemo::build_turn_unmemoized(self, s, p, t, proj, fade, span, row)
    }
}

pub(in crate::timeline) fn fold_span<'a, S: TimelineHost>(
    s: &S,
    t: &'a Transcript,
    visible: &'a [Message],
    span: std::ops::Range<usize>,
    live: bool,
) -> Vec<Block<'a>> {
    hash::fold_span_inner(
        t,
        visible,
        span,
        &s.timeline_detail(),
        [
            live,
            s.is_session_stopped(&t.session),
            s.full_codemode(&t.session),
            s.flatten_code_mode(),
        ],
    )
}
