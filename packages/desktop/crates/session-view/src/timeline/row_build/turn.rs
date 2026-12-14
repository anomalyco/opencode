//! Memoized and unmemoized row builders for assistant turn blocks (`RowContent::Turn`).

#[path = "hash.rs"]
mod hash;
#[path = "unmemo.rs"]
mod unmemo;

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{Message, Transcript};
use rune::{El, col};

use super::super::group_hash::{self, RowMemoContext, extra_after_for, steps_from_locs};
use super::super::row_height::{self, FLAG_MATH, FLAG_MERMAID};
use super::super::stamp_cache::{self, CacheWrite, TimelineRowCtx};
use super::super::{Projection, RowSpec, TurnRow, TurnRowKind};
use super::{RowShell, hold_math_if, stream_key};
use crate::TimelineHost;
use crate::detail::Category;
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
                let disclosure = self.disclosure();
                let open = crate::disclosure::is_open(
                    s,
                    &disclosure,
                    disclosure.starts_with("r-") && detail.expanded(Category::Thinking),
                );
                let shutting = !open && crate::disclosure::is_shutting(s, &disclosure);
                let after = flat_exec && *after_changes;
                let range = group
                    .first()
                    .zip(group.last())
                    .map_or(start..end, |(f, l)| {
                        start + f.entry as usize..start + l.entry as usize + 1
                    });
                let mounted = open || shutting;
                let resolve = || {
                    group_hash::plan::resolve(s, t, &self.key, start, group, live, after, mounted)
                        .map(|p| p.plan)
                };
                let plan = if mounted && fold.is_none() {
                    resolve()
                } else {
                    None
                };
                // A thought-only or work-only group draws its own disclosure, not a virtual list.
                let special = if mounted && fold.is_some() && !group.is_empty() {
                    steps_from_locs(group, &t.messages[start..range.end], script_diffs)
                } else {
                    None
                };
                if !mounted || plan.is_some() || special.is_some() {
                    let deps = plan.as_ref().map(|p| p.deps.clone()).or_else(|| {
                        special.as_ref().map(|steps| {
                            std::rc::Rc::new(group_hash::plan::Dependencies::new(
                                s, &t.session, steps,
                            ))
                        })
                    });
                    let open_aux = deps.map(|deps| {
                        hold_math_if(s, deps.math);
                        let stamp = deps.stamp(s, &t.session, &self.key);
                        (deps, stamp)
                    });
                    let slice_hash = if open || shutting {
                        group_hash::detail_of(
                            s,
                            t,
                            range.clone(),
                            &detail,
                            script_diffs,
                            flatten_cm,
                        )
                    } else {
                        group_hash::of(
                            s,
                            t,
                            range.clone(),
                            !group.is_empty(),
                            &detail,
                            script_diffs,
                            flatten_cm,
                        )
                    };
                    let tile_ver = (!group.is_empty() && disclosure.contains(":events:"))
                        .then(|| {
                            group_hash::events_tile_stamp(
                                s,
                                group,
                                &t.messages[start..range.end],
                                script_diffs,
                            )
                        })
                        .flatten();
                    let closed_hash = (!open && !shutting).then_some(slice_hash);
                    if live && let Some(sh) = closed_hash {
                        turns::note_live_slice(&self.key, sh);
                    }
                    let label_settling = !live && turns::group_settling(s, &self.key, closed_hash);
                    let settling_tail = open && s.expanded().is_settling_tail(&disclosure);
                    let hdr_stamp = s
                        .ends()
                        .recall
                        .marks(&t.session)
                        .group_header_stamp(&disclosure, mounted);
                    let ver_hash = hash::hash_group_ver(hash::GroupVerInputs {
                        turn_cx,
                        slice_hash,
                        span_if_mounted: (open || shutting).then_some((start, range.end)),
                        empty_block: group.is_empty().then_some(block),
                        digest: group.digest,
                        hdr_stamp,
                        flags: [
                            live,
                            label_settling,
                            open,
                            shutting,
                            after,
                            settling_tail,
                            ctx.springing,
                        ],
                        tail_skip: s.expanded().opening_tail_skip(&disclosure),
                        tail_until_bits: s
                            .expanded()
                            .opening_tail_until(&disclosure)
                            .map(f64::to_bits),
                        floats: [pt.to_bits(), fade.to_bits(), ctx.fold_bounce_bits],
                        open_stamp: open_aux.as_ref().map(|(_, stamp)| *stamp),
                        tile_ver,
                    });
                    if let Some(w) = cache
                        && !live
                        && !label_settling
                        && !settling_tail
                        && !group.is_empty()
                        && !(ctx.tiles() && disclosure.contains(":events:"))
                        && open_aux.as_ref().is_none_or(|(d, _)| !d.skip_stamp_cache())
                    {
                        stamp_cache::store_group(
                            s, t, self, proj, ctx, w, ver_hash, range.end, open_aux,
                        );
                    }
                    return Some(self.memo_row_hashed(p, shell, ver_hash, || {
                        // A closed row only looks for its old heading on an actual memo miss.
                        let plan = if !mounted && fold.is_none() {
                            resolve()
                        } else {
                            plan
                        };
                        if let Some(plan) = plan {
                            return self.wrap(
                                s,
                                turns::planned_group(
                                    s,
                                    p,
                                    &t.session,
                                    &self.key,
                                    &plan,
                                    start..range.end,
                                    live,
                                    fade,
                                )
                                .pt(pt),
                            );
                        }
                        if !group.is_empty()
                            && let Some(steps) = special.or_else(|| {
                                steps_from_locs(group, &t.messages[start..range.end], script_diffs)
                            })
                        {
                            let extra_after = extra_after_for(&steps, after);
                            return self.wrap(
                                s,
                                turns::group(
                                    s,
                                    p,
                                    &t.session,
                                    &self.key,
                                    &steps,
                                    group,
                                    start..range.end,
                                    live,
                                    fade,
                                    &extra_after,
                                )
                                .pt(pt),
                            );
                        }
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
                    }));
                }
            }
            TurnRowKind::Events { group } => {
                if let Some((first, last)) = group.first().zip(group.last()) {
                    let range = start + first.entry as usize..start + last.entry as usize + 1;
                    let open = s.expanded().contains(&self.key);
                    let shutting = !open && crate::disclosure::is_shutting(s, &self.key);
                    let tile_ver = group_hash::events_tile_stamp(
                        s,
                        group,
                        &t.messages[start..range.end],
                        script_diffs,
                    );
                    let slice_hash = group_hash::of(
                        s,
                        t,
                        range.clone(),
                        true,
                        &detail,
                        script_diffs,
                        flatten_cm,
                    );
                    let ver_hash = hash::hash_events_ver(
                        turn_cx,
                        slice_hash,
                        group.as_ref(),
                        pt,
                        [open, shutting],
                        tile_ver,
                    );
                    if let Some(w) = cache
                        && !live
                        && !ctx.tiles()
                    {
                        stamp_cache::store(
                            s,
                            t,
                            self,
                            proj,
                            ctx,
                            w,
                            ver_hash,
                            range.end,
                            false,
                            false,
                            None,
                            Box::new([]),
                        );
                    }
                    return Some(self.memo_row_hashed(p, shell, ver_hash, || {
                        let Some(steps) =
                            steps_from_locs(group, &t.messages[start..range.end], script_diffs)
                        else {
                            return self.wrap(s, col());
                        };
                        self.wrap(
                            s,
                            turns::events_row(s, p, &t.session, &self.key, &steps).pt(pt),
                        )
                    }));
                }
            }
            TurnRowKind::Subagent { loc: at } => {
                if let (mi, Some(step)) = hash::step_at(t, start, *at, script_diffs) {
                    let sub_ver = group_hash::subagent_row_stamp(s, &t.session, &step);
                    let ver = (
                        turn_cx,
                        group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm),
                        *at,
                        sub_ver,
                        pt.to_bits(),
                    );
                    return Some(self.memo_row(p, shell, stamp_cache::TAG_SUBAGENT, ver, || {
                        self.wrap(
                            s,
                            turns::subagent_row(s, p, &t.session, &step, block).pt(pt),
                        )
                    }));
                }
            }
            TurnRowKind::Question { loc: at } => {
                if let (
                    mi,
                    Some(Step::Tool {
                        id,
                        status,
                        payload,
                        ..
                    }),
                ) = hash::step_at(t, start, *at, script_diffs)
                {
                    let expanded = s.expanded();
                    let open_shutting = expanded.open_and_shutting_prefixed("question-", id, true);
                    let ver_hash = hash::hash_question_ver(hash::QuestionVerInputs {
                        turn_cx,
                        detail_hash: group_hash::detail_of(
                            s,
                            t,
                            mi..mi + 1,
                            &detail,
                            script_diffs,
                            flatten_cm,
                        ),
                        at: *at,
                        open_shutting,
                        tool_stamp: expanded.stamp_parts("tool:", id, ""),
                        pt,
                        action_ver: s.tool_row_action_version(id),
                        session_dir: s.session_directory(&t.session),
                        copied: crate::copied::stamp(s),
                    });
                    if let Some(w) = cache
                        && !live
                    {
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
                            Box::from([Box::<str>::from(id)]),
                        );
                    }
                    return Some(self.memo_row_hashed(p, shell, ver_hash, || {
                        self.wrap_question(
                            s,
                            id,
                            status,
                            payload,
                            crate::question_row::view(s, p, &t.session, id, status, payload).pt(pt),
                        )
                    }));
                }
            }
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
            }
            TurnRowKind::Thought { thinking, group } => {
                if let Some((first, last)) = group.first().zip(group.last()) {
                    let range = start + first.entry as usize..start + last.entry as usize + 1;
                    let slice = &t.messages[start..range.end];
                    let default_open = detail.expanded(Category::Thinking);
                    if let Some(steps) = steps_from_locs(group, slice, script_diffs)
                        && let Some(Step::Thought { msg, index, .. }) = steps.first()
                    {
                        let (msg, index) = (*msg, *index);
                        let (open, shutting) = if s.expanded().none_touched() {
                            (default_open, false)
                        } else {
                            let rkey = format!("r-{msg}-{index}");
                            let o = crate::disclosure::is_open(s, &rkey, default_open);
                            (o, !o && crate::disclosure::is_shutting(s, &rkey))
                        };
                        let (mut has_math, mut has_mermaid) = (false, false);
                        let mut stream_meta = Vec::new();
                        let content_hash = if open || shutting {
                            let mut h = DefaultHasher::new();
                            1u8.hash(&mut h);
                            for (i, (st, loc)) in steps.iter().zip(group.iter()).enumerate() {
                                if let Step::Thought {
                                    msg,
                                    index,
                                    body,
                                    took_ms,
                                    started,
                                } = st
                                {
                                    let part_streaming = live && took_ms.is_none();
                                    if !part_streaming && body.is_settled() {
                                        let m = body.may_have_math();
                                        let d = body.may_have_mermaid();
                                        has_math |= m;
                                        has_mermaid |= d;
                                        (
                                            0u8,
                                            msg,
                                            index,
                                            body.len(),
                                            body.content_hash(),
                                            m,
                                            d,
                                            took_ms,
                                            started,
                                        )
                                            .hash(&mut h);
                                    } else {
                                        let cow = body.as_cow();
                                        let (scan, meta) = stream_key::reasoning_scan_and_meta(
                                            s,
                                            t,
                                            start + loc.entry as usize,
                                            loc.part as usize,
                                            msg,
                                            &self.key,
                                            cow.as_ref(),
                                            part_streaming,
                                        );
                                        has_math |= scan.has(FLAG_MATH);
                                        has_mermaid |= scan.has(FLAG_MERMAID);
                                        (1u8, msg, index, scan.hash, body.len(), took_ms, started)
                                            .hash(&mut h);
                                        stream_meta
                                            .resize(i, crate::style::ThoughtStreamMeta::default());
                                        stream_meta.push(meta);
                                    }
                                }
                            }
                            hold_math_if(s, has_math);
                            h.finish()
                        } else {
                            hash::closed_thought_hash(&steps, msg, index, live, *thinking)
                        };
                        let copied = (open || shutting).then(|| crate::copied::stamp(s));
                        let ver_hash = hash::hash_thought_ver(hash::ThoughtVerInputs {
                            turn_cx,
                            content_hash,
                            group: group.as_ref(),
                            flags: [live, *thinking, open, shutting],
                            pt,
                            fade,
                            copied,
                            math_ver: has_math
                                .then(|| row_height::math_row_version_tracked(&self.key)),
                            mermaid_ver: has_mermaid.then(|| {
                                (
                                    s.diagrams().open_id(),
                                    rune_kit::mermaid::web_ready_generation(),
                                )
                            }),
                        });
                        if let Some(w) = cache
                            && !live
                        {
                            stamp_cache::store(
                                s,
                                t,
                                self,
                                proj,
                                ctx,
                                w,
                                ver_hash,
                                range.end,
                                has_math,
                                has_math,
                                None,
                                Box::new([]),
                            );
                        }
                        return Some(self.memo_row_hashed(p, shell, ver_hash, || {
                            let build = || {
                                self.wrap(
                                    s,
                                    turns::thought_row_with_stream(
                                        s,
                                        p,
                                        &steps,
                                        &stream_meta,
                                        live,
                                        *thinking,
                                        fade,
                                        pt,
                                    ),
                                )
                            };
                            if has_math {
                                rune_kit::math::collect(&self.key, build)
                            } else {
                                build()
                            }
                        }));
                    }
                }
            }
            TurnRowKind::Calls {
                kind: ckind,
                after_changes,
                script_loc,
                group,
            } => {
                if let Some((first, last)) = group.first().zip(group.last()) {
                    let lo_entry = script_loc.map_or(first.entry, |sl| sl.entry.min(first.entry));
                    let hi_entry = script_loc.map_or(last.entry, |sl| sl.entry.max(last.entry));
                    let range = start + lo_entry as usize..start + hi_entry as usize + 1;
                    let slice = &t.messages[start..range.end];
                    if let Some(steps) = steps_from_locs(group, slice, script_diffs) {
                        let after = flat_exec && *after_changes;
                        let eff_script = script_loc.filter(|_| flat_exec);
                        let aux = cx.tools_aux(s, &steps);
                        let tool_media_ver = s
                            .transcript_media()
                            .then(|| crate::media::turn::tool_media_stamp(t, start, ctx.media_cfg));
                        let script_file_ver = (*ckind == turns::Calls::Files
                            && crate::tools::script::has_open_fallback(s, &t.session, &steps))
                        .then(|| s.script_file_version(&t.session));
                        let ver_hash = hash::hash_calls_ver(hash::CallsVerInputs {
                            turn_cx,
                            detail_hash: group_hash::detail_of(
                                s,
                                t,
                                range.clone(),
                                &detail,
                                script_diffs,
                                flatten_cm,
                            ),
                            group: group.as_ref(),
                            ckind: *ckind,
                            after,
                            eff_script,
                            live,
                            pt,
                            aux,
                            tool_media_ver,
                            script_file_ver,
                        });
                        if let Some(w) = cache
                            && !live
                        {
                            let dep_end = if s.transcript_media() {
                                stamp_cache::turn_dep_end(t, start)
                            } else {
                                range.end
                            };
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
                                stamp_cache::collect_action_ids(&steps),
                            );
                        }
                        return Some(self.memo_row_hashed(p, shell, ver_hash, || {
                            hash::with_calls_output_after(
                                eff_script,
                                slice,
                                script_diffs,
                                &steps,
                                |out_after| {
                                    self.wrap_calls(
                                        s,
                                        &t.session,
                                        *ckind,
                                        &steps,
                                        live,
                                        after,
                                        turns::calls_row(
                                            s, p, &t.session, *ckind, &steps, live, after,
                                            out_after, pt,
                                        ),
                                    )
                                },
                            )
                        }));
                    }
                }
            }
            _ => {}
        }
        None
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
