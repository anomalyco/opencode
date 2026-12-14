//! Unmemoized fallback row builder for assistant turn blocks ([`super::turn`]).

use opencode_kit::model::Transcript;
use rune::El;

use super::super::super::group_hash::{self, extra_after_for, steps_from_locs};
use super::super::super::{Projection, RowSpec, TurnRow, TurnRowKind, footer_text};
use super::super::stream_key;
use super::hash::{steps_through_last, with_calls_output_after};
use super::{TurnSpan, fold_span};
use crate::TimelineHost;
use crate::detail::Category;
use crate::palette::Pal;
use crate::turns::{self, Block, Step};

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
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
    let TurnSpan { start, end, pt } = span;
    let block = row.block as usize;
    let (end, turn_live) = proj.turn_bounds(start, end, row.live);
    let live = turn_live && row.live;
    let detail = s.timeline_detail();
    let script_diffs = s.full_codemode(&t.session);
    let flatten_cm = s.flatten_code_mode();
    let flat_exec = script_diffs && !flatten_cm;
    match &row.kind {
        TurnRowKind::Group {
            after_changes,
            group,
            fold,
        } => {
            let mounted =
                s.expanded().contains(&spec.key) || crate::disclosure::is_shutting(s, &spec.key);
            if fold.is_none()
                && let Some(last) = group.last()
                && let Some(prepared) = group_hash::plan::resolve(
                    s,
                    t,
                    &spec.key,
                    start,
                    group,
                    live,
                    flat_exec && *after_changes,
                    mounted,
                )
            {
                let span = start..start + last.entry as usize + 1;
                return spec.wrap(
                    s,
                    turns::planned_group(
                        s,
                        p,
                        &t.session,
                        &spec.key,
                        &prepared.plan,
                        span,
                        live,
                        fade,
                    )
                    .pt(pt),
                );
            }
            if let Some((grp_end, steps)) = steps_through_last(t, start, group, script_diffs) {
                let extra_after = extra_after_for(&steps, flat_exec && *after_changes);
                return spec.wrap(
                    s,
                    turns::group(
                        s,
                        p,
                        &t.session,
                        &spec.key,
                        &steps,
                        group,
                        start..grp_end,
                        live,
                        fade,
                        &extra_after,
                    )
                    .pt(pt),
                );
            }
        }
        TurnRowKind::Events { group } => {
            if let Some((_, steps)) = steps_through_last(t, start, group, script_diffs) {
                return spec.wrap(
                    s,
                    turns::events_row(s, p, &t.session, &spec.key, &steps).pt(pt),
                );
            }
        }
        TurnRowKind::Subagent { loc: at } => {
            if let Some(step) = at.step(&t.messages[start..end], script_diffs) {
                return spec.wrap(
                    s,
                    turns::subagent_row(s, p, &t.session, &step, block).pt(pt),
                );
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
                return spec.wrap_question(
                    s,
                    id,
                    status,
                    payload,
                    crate::question_row::view(s, p, &t.session, id, status, payload).pt(pt),
                );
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
                return spec.wrap(
                    s,
                    crate::tools::secret::view(s, p, &t.session, id, status, payload).pt(pt),
                );
            }
        }
        TurnRowKind::Thought { thinking, group } => {
            if let Some((_, steps)) = steps_through_last(t, start, group, script_diffs) {
                let default_open = detail.expanded(Category::Thinking);
                let needs_body = match steps.first() {
                    Some(Step::Thought { msg, index, .. }) => {
                        let rkey = format!("r-{msg}-{index}");
                        crate::disclosure::is_open(s, &rkey, default_open)
                            || crate::disclosure::is_shutting(s, &rkey)
                    }
                    _ => false,
                };
                let stream_meta: Vec<_> = if needs_body {
                    steps
                        .iter()
                        .zip(group.iter())
                        .filter_map(|(st, loc)| match st {
                            Step::Thought {
                                msg, body, took_ms, ..
                            } => {
                                let part_streaming = live && took_ms.is_none();
                                if !part_streaming && body.is_settled() {
                                    return Some(crate::style::ThoughtStreamMeta::default());
                                }
                                let cow = body.as_cow();
                                Some(
                                    stream_key::reasoning_scan_and_meta(
                                        s,
                                        t,
                                        start + loc.entry as usize,
                                        loc.part as usize,
                                        msg,
                                        &spec.key,
                                        cow.as_ref(),
                                        part_streaming,
                                    )
                                    .1,
                                )
                            }
                            _ => None,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                return spec.wrap(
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
                        |out_after| {
                            spec.wrap_calls(
                                s,
                                &t.session,
                                *ckind,
                                &steps,
                                live,
                                after,
                                turns::calls_row(
                                    s, p, &t.session, *ckind, &steps, live, after, out_after, pt,
                                ),
                            )
                        },
                    );
                }
            }
        }
        TurnRowKind::Fallback { .. } => {}
    }
    let visible = &t.messages[..t.visible_len(s.session_revert(&t.session))];
    let blocks = fold_span(s, t, visible, start..end, turn_live);
    match blocks.get(block) {
        Some(Block::Text {
            body,
            live,
            msg,
            part,
            ..
        }) => {
            let mi = start + msg;
            body.with_str(|b| {
                spec.text_row(
                    s,
                    p,
                    t,
                    mi,
                    *part,
                    b,
                    fade,
                    *live,
                    pt,
                    footer_text(t, mi, *part),
                    None,
                )
            })
        }
        _ => spec.wrap_block(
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
        ),
    }
}
