//! Memoized and unmemoized row builders for assistant turn blocks (`RowContent::Turn`).

#[path = "hash.rs"]
mod hash;
mod inner;
#[path = "unmemo.rs"]
mod unmemo;

use std::cell::{Cell, RefCell};

use opencode_kit::model::{Message, Transcript};
use rune::{El, col};

use super::super::group_hash::{self, RowMemoContext};
use super::super::stamp_cache::{self, CacheWrite, TimelineRowCtx};
use super::super::{Projection, RowSpec, TurnRow, TurnRowKind};
use super::{RowShell, hold_math_if, stream_key};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::turns::{self, Block, Step};

#[derive(Clone, Copy)]
pub(super) struct TurnSpan {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) pt: f32,
}

impl RowSpec {
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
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
        let TurnSpan { start, end, pt } = span;
        let fade = ctx.fade;
        let block = row.block as usize;
        let (end, turn_live) = proj.turn_bounds(start, end, row.live);
        let live = turn_live && row.live;
        let (detail, script_diffs, flatten_cm) = (ctx.detail, ctx.script_diffs, ctx.flatten_cm);
        let flat_exec = script_diffs && !flatten_cm;
        let turn_cx = ctx.turn(cx.base);
        match &row.kind {
            TurnRowKind::Group {
                after_changes,
                group,
                fold,
            } => {
                let after = flat_exec && *after_changes;
                let hooks = inner::GroupRowHooks {
                    resolve_plan: &|mounted| {
                        group_hash::plan::resolve(
                            s, t, &self.key, start, group, live, after, mounted,
                        )
                        .map(|p| p.plan)
                    },
                    new_deps: &|steps| group_hash::plan::Dependencies::new(s, &t.session, steps),
                    hold_math: &|| hold_math_if(s, true),
                    deps_stamp: &|deps| deps.stamp(s, &t.session, &self.key),
                    slice_hash: &|detailed, range| {
                        if detailed {
                            group_hash::detail_of(s, t, range, &detail, script_diffs, flatten_cm)
                        } else {
                            group_hash::of(
                                s,
                                t,
                                range,
                                !group.is_empty(),
                                &detail,
                                script_diffs,
                                flatten_cm,
                            )
                        }
                    },
                    tile_ver: &|range| {
                        group_hash::events_tile_stamp(
                            s,
                            group,
                            &t.messages[start..range.end],
                            script_diffs,
                        )
                    },
                    group_settling: &|closed_hash| turns::group_settling(s, &self.key, closed_hash),
                    hdr_stamp: &|disclosure, mounted| {
                        s.ends()
                            .recall
                            .marks(&t.session)
                            .group_header_stamp(disclosure, mounted)
                    },
                    store_group: &|w, ver_hash, dep_end, open_aux| {
                        stamp_cache::store_group(
                            s, t, self, proj, ctx, w, ver_hash, dep_end, open_aux,
                        );
                    },
                    build_planned: &|plan, range| {
                        self.wrap(
                            s,
                            turns::planned_group(
                                s, p, &t.session, &self.key, plan, &t.messages, range, live, fade,
                            )
                            .pt(pt),
                        )
                    },
                    build_group: &|steps, range, extra_after| {
                        self.wrap(
                            s,
                            turns::group(
                                s,
                                p,
                                &t.session,
                                &self.key,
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
                    build_fallback: &|| {
                        let visible = &t.messages[..t.visible_len(s.session_revert(&t.session))];
                        let blocks = fold_span(s, t, visible, start..end, turn_live);
                        self.wrap_block(
                            s,
                            &t.session,
                            &blocks,
                            block,
                            turn_live,
                            flat_exec,
                            turns::block_row(
                                s,
                                p,
                                &t.session,
                                &blocks,
                                block,
                                start..end,
                                turn_live,
                                fade,
                                pt,
                                flat_exec,
                            ),
                        )
                    },
                };
                inner::memo_group_row(
                    self,
                    p,
                    t,
                    ctx,
                    turn_cx,
                    shell,
                    cache,
                    span,
                    (end, live, flat_exec, block),
                    *after_changes,
                    group,
                    fold.is_some(),
                    s.expanded(),
                    &hooks,
                )
            }
            TurnRowKind::Events { group } => inner::memo_events_row(
                self,
                p,
                t,
                ctx,
                turn_cx,
                shell,
                cache,
                start,
                pt,
                live,
                group,
                s.expanded(),
                &inner::EventsRowHooks {
                    tile_ver: &|range| {
                        group_hash::events_tile_stamp(
                            s,
                            group,
                            &t.messages[start..range.end],
                            script_diffs,
                        )
                    },
                    slice_hash: &|range| {
                        group_hash::of(s, t, range, true, &detail, script_diffs, flatten_cm)
                    },
                    store: &|w, ver_hash, dep_end| {
                        stamp_cache::store(
                            s,
                            t,
                            self,
                            proj,
                            ctx,
                            w,
                            ver_hash,
                            dep_end,
                            false,
                            false,
                            None,
                            Box::new([]),
                        );
                    },
                    build_empty: &|| self.wrap(s, col()),
                    build_events: &|steps| {
                        self.wrap(
                            s,
                            turns::events_row(s, p, &t.session, &self.key, steps).pt(pt),
                        )
                    },
                },
            ),
            TurnRowKind::Subagent { loc: at } => {
                let detail_cell: Cell<Option<(usize, u64)>> = Cell::new(None);
                let sub_cell: RefCell<Option<group_hash::SubagentRowStamp>> = RefCell::new(None);
                let el = inner::memo_subagent_row(
                    self,
                    p,
                    t,
                    turn_cx,
                    shell,
                    start,
                    pt,
                    *at,
                    script_diffs,
                    &|step| {
                        let sub = group_hash::subagent_row_stamp(s, &t.session, step);
                        if cache.is_some()
                            && !turn_live
                            && !stamp_cache::is_subagent_running(
                                s,
                                &t.session,
                                ctx.tiles(),
                                step,
                                &sub,
                            )
                        {
                            *sub_cell.borrow_mut() = Some(sub.clone());
                        }
                        sub
                    },
                    &|mi| {
                        let dh = group_hash::detail_of(
                            s,
                            t,
                            mi..mi + 1,
                            &detail,
                            script_diffs,
                            flatten_cm,
                        );
                        detail_cell.set(Some((mi, dh)));
                        dh
                    },
                    &|step| self.wrap(s, turns::subagent_row(s, p, &t.session, step, block).pt(pt)),
                );
                if let Some(w) = cache
                    && let Some((mi, detail_h)) = detail_cell.get()
                    && let Some(sub) = sub_cell.into_inner()
                {
                    let ver = (turn_cx, detail_h, *at, sub, pt.to_bits());
                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_SUBAGENT, ver);
                    stamp_cache::store(
                        s,
                        t,
                        self,
                        proj,
                        ctx,
                        w,
                        ver_hash,
                        mi + 1,
                        false,
                        false,
                        None,
                        Box::new([]),
                    );
                }
                el
            }
            TurnRowKind::Question { loc: at } => inner::memo_question_row(
                self,
                p,
                t,
                turn_cx,
                shell,
                cache,
                start,
                pt,
                live,
                *at,
                script_diffs,
                s.expanded(),
                &inner::QuestionRowHooks {
                    detail_of: &|mi| {
                        group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm)
                    },
                    action_ver: &|id| s.tool_row_action_version(id),
                    session_dir: &|| s.session_directory(&t.session),
                    copied: &|| crate::copied::stamp(s),
                    store: &|w, ver_hash, dep_end, id| {
                        stamp_cache::store(
                            s,
                            t,
                            self,
                            proj,
                            ctx,
                            w,
                            ver_hash,
                            dep_end,
                            false,
                            false,
                            None,
                            Box::from([Box::<str>::from(id)]),
                        );
                    },
                    build: &|id, status, payload| {
                        self.wrap_question(
                            s,
                            id,
                            status,
                            payload,
                            crate::question_row::view(s, p, &t.session, id, status, payload).pt(pt),
                        )
                    },
                },
            ),
            TurnRowKind::Secret { loc: at } => {
                if let (
                    _,
                    Some(Step::Tool {
                        id,
                        status,
                        payload,
                        ..
                    }),
                ) = hash::step_at(t, start, *at, script_diffs)
                {
                    return Some(self.wrap(
                        s,
                        crate::tools::secret::view(s, p, &t.session, id, status, payload).pt(pt),
                    ));
                }
                None
            }
            TurnRowKind::Thought { thinking, group } => inner::memo_thought_row(
                self,
                p,
                t,
                ctx,
                turn_cx,
                shell,
                cache,
                start,
                pt,
                live,
                *thinking,
                group,
                s.expanded(),
                &inner::ThoughtRowHooks {
                    reasoning_scan: &|mi, pi, msg, body, part_streaming, pace| {
                        stream_key::reasoning_scan_and_meta(
                            s,
                            t,
                            mi,
                            pi,
                            msg,
                            &self.key,
                            body,
                            part_streaming,
                            fade,
                            pace,
                        )
                    },
                    stream_room: &|| self.stream_room(proj),
                    hold_math: &|| hold_math_if(s, true),
                    copied: &|| crate::copied::stamp(s),
                    diagram_open_id: &|| s.diagrams().open_id(),
                    store: &|w, ver_hash, dep_end, has_math| {
                        stamp_cache::store(
                            s,
                            t,
                            self,
                            proj,
                            ctx,
                            w,
                            ver_hash,
                            dep_end,
                            has_math,
                            has_math,
                            None,
                            Box::new([]),
                        );
                    },
                    build: &|steps, stream_meta, row_streaming, adaptive, release_floor, room| {
                        self.wrap_thought(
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
                                *thinking,
                                fade,
                                pt,
                            ),
                        )
                    },
                },
            ),
            TurnRowKind::Calls {
                kind: ckind,
                after_changes,
                script_loc,
                group,
            } => inner::memo_calls_row(
                self,
                p,
                t,
                ctx,
                turn_cx,
                shell,
                cache,
                start,
                pt,
                (live, flat_exec, s.transcript_media()),
                *ckind,
                *after_changes,
                *script_loc,
                group,
                &inner::CallsRowHooks {
                    aux: &|steps| cx.tools_aux(s, steps),
                    has_open_fallback: &|steps| {
                        crate::tools::script::has_open_fallback(s, &t.session, steps)
                    },
                    script_file_ver: &|| s.script_file_version(&t.session),
                    detail_of: &|range| {
                        group_hash::detail_of(s, t, range, &detail, script_diffs, flatten_cm)
                    },
                    store: &|w, ver_hash, dep_end, script_file_ver, steps| {
                        stamp_cache::store_with_files(
                            s,
                            t,
                            self,
                            proj,
                            ctx,
                            w,
                            ver_hash,
                            dep_end,
                            false,
                            false,
                            Some(s.shell_output_version()),
                            script_file_ver,
                            stamp_cache::collect_action_ids(steps),
                        );
                    },
                    build: &|steps, after, out_after| {
                        self.wrap_calls(
                            s,
                            &t.session,
                            *ckind,
                            steps,
                            live,
                            after,
                            turns::calls_row(
                                s, p, &t.session, *ckind, steps, live, after, out_after, pt,
                            ),
                        )
                    },
                },
            ),
            _ => None,
        }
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

pub(super) fn fold_span<'a, S: TimelineHost>(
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
