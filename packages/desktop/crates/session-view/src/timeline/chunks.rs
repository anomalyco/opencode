//! Chunked turn row projection helpers for [`super::turn_cache`].

use std::collections::BTreeSet;
use std::rc::Rc;

use opencode_kit::model::{self, Message, NoticeKind, Part, Transcript};

use super::super::{
    GroupLocs, RowContent, RowSpec, TurnRow, TurnRowKind, attachments, interrupted, part_gap,
    parts, rhythm,
};
use super::Chunk;
use crate::detail::Detail;
use crate::turns::{self, Block, Entry, Step};

pub(super) fn barrier(entry: &Entry) -> bool {
    let Entry::Step(a) = entry else { return false };
    !a.has_error()
        && a.failure().is_none()
        && a.retry().is_none()
        && matches!(a.parts.last(), Some(Part::Text { text }) if !text.is_blank())
}

fn relocate_rows(
    rows: &mut [RowSpec],
    start: usize,
    from: usize,
    blocks: usize,
    frozen_prefix: bool,
) -> usize {
    let count = rows
        .iter()
        .filter(|r| {
            matches!(
                r.content,
                RowContent::Turn { .. } | RowContent::TurnText { .. }
            )
        })
        .count();
    for (i, row) in rows.iter_mut().enumerate() {
        match &mut row.content {
            RowContent::Turn {
                start: at,
                pt,
                detail,
                ..
            } => {
                // Preserve full-turn coordinates and block numbers, including the fallback
                // renderer and jump-to-message behavior. Only the work is chunked.
                *at = start;
                detail.block = detail
                    .block
                    .saturating_add(u32::try_from(blocks).unwrap_or(u32::MAX));
                let by = u32::try_from(from - start).unwrap_or(u32::MAX);
                let shift_group = |group: &mut Rc<[crate::turns::Loc]>| {
                    if let Some(slice) = Rc::get_mut(group) {
                        for loc in slice {
                            loc.entry += by;
                        }
                    } else {
                        *group = group
                            .iter()
                            .map(|&loc| crate::turns::Loc {
                                entry: loc.entry + by,
                                ..loc
                            })
                            .collect();
                    }
                };
                match &mut detail.kind {
                    TurnRowKind::Group { group, .. } => {
                        if by != 0 {
                            Rc::make_mut(group).shift(by);
                        }
                    }
                    TurnRowKind::Events { group } | TurnRowKind::Thought { group, .. } => {
                        shift_group(group)
                    }
                    TurnRowKind::Subagent { loc } | TurnRowKind::Question { loc } => {
                        loc.entry += by;
                    }
                    TurnRowKind::Calls {
                        script_loc, group, ..
                    } => {
                        if let Some(sl) = script_loc {
                            sl.entry += by;
                        }
                        shift_group(group);
                    }
                    TurnRowKind::Fallback { .. } => {}
                }
                if from > start {
                    detail.reply_head = false;
                    if i == 0 {
                        *pt = part_gap(Some(false), true);
                    }
                }
            }
            RowContent::TurnText {
                live,
                reply_head,
                pt,
                ..
            } => {
                if frozen_prefix {
                    *live = false;
                    row.streaming = false;
                }
                if from > start {
                    *reply_head = false;
                    if i == 0 {
                        *pt = part_gap(Some(false), false);
                    }
                }
            }
            RowContent::Error { reply_head, .. } if from > start => *reply_head = false,
            RowContent::ToolImages { start: at, .. } => *at = start as u32,
            _ => {}
        }
    }
    count
}

#[allow(clippy::too_many_arguments)]
pub(super) fn project_chunk(
    t: &Transcript,
    steps: &[Entry],
    start: usize,
    from: usize,
    end: usize,
    blocks: usize,
    detail: &Detail,
    script_diffs: bool,
    flatten: bool,
    tiles: bool,
    lead: bool,
) -> Chunk {
    let mut rows = Vec::new();
    phase_rows(
        &t.session,
        &mut rows,
        steps,
        from,
        end,
        turns::Phase::Live,
        detail,
        script_diffs,
        flatten,
        tiles,
        lead,
    );
    let count = relocate_rows(&mut rows, start, from, blocks, true);
    rhythm::space(t, tiles, &mut rows);
    let mut last_step = None;
    let mut last_reply = None;
    let mut aborted = false;
    let mut has_idle = false;
    let mut changed_set = BTreeSet::new();
    for (i, m) in t.messages[from..end].iter().enumerate() {
        let mi = from + i;
        match m {
            Message::Assistant(a) => {
                last_step = Some(mi);
                if parts::last_reply_text(m).is_some() {
                    last_reply = Some(mi);
                }
                aborted = a.failure().is_some_and(|f| interrupted(&f.kind));
                changed_set.extend(a.changed().iter().cloned());
            }
            Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_)) => has_idle = true,
            _ => {}
        }
    }
    Chunk {
        end,
        blocks: count,
        rows: rows.into(),
        last_step,
        last_reply,
        aborted,
        has_idle,
        changed_files: changed_set.into_iter().collect(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn project_tail(
    session: &str,
    out: &mut Vec<RowSpec>,
    steps: &[Entry],
    start: usize,
    from: usize,
    end: usize,
    blocks: usize,
    phase: turns::Phase,
    detail: &Detail,
    script_diffs: bool,
    flatten: bool,
    tiles: bool,
    lead: bool,
) {
    let base = out.len();
    phase_rows(
        session,
        out,
        steps,
        from,
        end,
        phase,
        detail,
        script_diffs,
        flatten,
        tiles,
        lead,
    );
    relocate_rows(&mut out[base..], start, from, blocks, false);
}

/// Whether a folded block carries at least one non-notice step (so a leading notice-only
/// group or background completion report does not claim the assistant-reply heading).
#[inline]
fn block_has_assistant(b: &Block<'_>) -> bool {
    match b {
        Block::Group { steps, .. } | Block::Events { steps, .. } => {
            steps.iter().any(|s| !matches!(s, Step::Notice(_)))
        }
        Block::Subagent { step, .. } => !matches!(step, Step::Notice(_)),
        Block::Text { .. }
        | Block::Question { .. }
        | Block::Thought { .. }
        | Block::Calls { .. } => true,
    }
}

#[inline]
fn entry_is_completed(steps: &[Entry<'_>], entry_idx: usize) -> bool {
    match steps.get(entry_idx) {
        Some(Entry::Step(a)) => a.completed.is_some(),
        Some(Entry::Notice(_)) => true,
        _ => false,
    }
}

#[inline]
fn step_is_active(st: &Step<'_>) -> bool {
    st.tool_ref().is_some_and(|t| {
        matches!(
            t.status,
            model::ToolStatus::Pending | model::ToolStatus::Running
        )
    }) || matches!(st, Step::Thought { took_ms: None, .. })
}

/// Whether a non-trailing block inside a live turn is strictly completed (every referenced
/// assistant step has `completed.is_some()` and no tool or thought inside it is still active),
/// allowing `TurnRow.live = false` so it settles and hits `stamp_cache` while the turn streams.
fn block_is_settled_prefix(
    b: &Block<'_>,
    steps: &[Entry<'_>],
    index: usize,
    block_count: usize,
    direct: bool,
    shimmers: bool,
    script_loc: Option<turns::Loc>,
) -> bool {
    if !direct || shimmers || index + 1 >= block_count {
        return false;
    }
    if let Some(sl) = script_loc
        && !entry_is_completed(steps, sl.entry as usize)
    {
        return false;
    }
    match b {
        Block::Group {
            steps: bsteps, at, ..
        }
        | Block::Calls {
            steps: bsteps, at, ..
        } => {
            !at.is_empty()
                && at
                    .iter()
                    .all(|loc| entry_is_completed(steps, loc.entry as usize))
                && !bsteps.iter().any(step_is_active)
        }
        Block::Thought {
            steps: bsteps,
            at,
            live: thinking,
            ..
        } => {
            !*thinking
                && !at.is_empty()
                && at
                    .iter()
                    .all(|loc| entry_is_completed(steps, loc.entry as usize))
                && !bsteps.iter().any(step_is_active)
        }
        Block::Events { at, .. } => {
            !at.is_empty()
                && at
                    .iter()
                    .all(|loc| entry_is_completed(steps, loc.entry as usize))
        }
        Block::Subagent { step, at, .. } => {
            entry_is_completed(steps, at.entry as usize) && !step_is_active(step)
        }
        Block::Question { status, at, .. } => {
            entry_is_completed(steps, at.entry as usize)
                && !matches!(
                    status,
                    model::ToolStatus::Pending | model::ToolStatus::Running
                )
        }
        Block::Text { .. } => false,
    }
}

/// A turn's rows, `steps` being its messages `start..end` one for one. `live`: these steps end
/// the transcript and the last one is still running.
#[allow(clippy::too_many_arguments)]
pub fn turn_rows(
    session: &str,
    out: &mut Vec<RowSpec>,
    steps: &[Entry],
    start: usize,
    end: usize,
    live: bool,
    detail: &Detail,
    script_diffs: bool,
    flatten_cm: bool,
    tiles: bool,
) {
    phase_rows(
        session,
        out,
        steps,
        start,
        end,
        turns::Phase::of(steps, live, false),
        detail,
        script_diffs,
        flatten_cm,
        tiles,
        true,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn phase_rows(
    session: &str,
    out: &mut Vec<RowSpec>,
    steps: &[Entry],
    start: usize,
    end: usize,
    phase: turns::Phase,
    detail: &Detail,
    script_diffs: bool,
    flatten_cm: bool,
    tiles: bool,
    lead: bool,
) {
    let live = phase == turns::Phase::Live;
    let blocks = turns::fold_turn(
        (session, start),
        steps,
        phase,
        detail,
        script_diffs,
        flatten_cm,
    );
    let script_links = turns::script_placement_locs(&blocks);
    let direct = end - start == steps.len();
    let block_count = blocks.len();
    // Whether the row above was a tool; `None` above the turn's first row.
    let mut prev: Option<bool> = None;
    let mut head = lead;
    let take_locs = |at: &mut Vec<turns::Loc>| Rc::<[turns::Loc]>::from(std::mem::take(at));
    let group_fold = |key: &str, steps: &[Step]| {
        let f = turns::group_disclosure_key(key, steps);
        (f != key).then(|| f.into_boxed_str())
    };
    for (i, mut b) in blocks.into_iter().enumerate() {
        let tool = !matches!(b, Block::Text { .. });
        let pt = part_gap(prev, tool);
        if direct
            && let Block::Text {
                key,
                msg,
                part,
                live,
                ..
            } = b
        {
            out.push(RowSpec {
                content: RowContent::TurnText {
                    message: start + msg,
                    part,
                    live,
                    reply_head: std::mem::take(&mut head),
                    pt,
                },
                key,
                streaming: live,
            });
            prev = Some(tool);
            continue;
        }
        let shimmers = match &b {
            Block::Thought {
                live: thinking,
                steps,
                ..
            } => {
                *thinking
                    || (live
                        && steps
                            .iter()
                            .any(|st| matches!(st, Step::Thought { took_ms: None, .. })))
            }
            Block::Group { steps, .. } => {
                live && !steps.is_empty()
                    && steps.iter().all(|st| matches!(st, Step::Thought { .. }))
                    && steps
                        .iter()
                        .any(|st| matches!(st, Step::Thought { took_ms: None, .. }))
            }
            _ => false,
        };
        let (after_changes, script_loc) = script_links.get(i).copied().unwrap_or((false, None));
        let block_live = live
            && !block_is_settled_prefix(&b, steps, i, block_count, direct, shimmers, script_loc);
        let kind = if direct {
            match &mut b {
                Block::Group { key, steps, at } => TurnRowKind::Group {
                    after_changes,
                    group: Rc::new(GroupLocs::new(std::mem::take(at))),
                    fold: group_fold(key, steps),
                },
                Block::Events { at, .. } => TurnRowKind::Events {
                    group: take_locs(at),
                },
                Block::Subagent { at, .. } => TurnRowKind::Subagent { loc: *at },
                Block::Question { at, .. } => TurnRowKind::Question { loc: *at },
                Block::Thought {
                    at, live: thinking, ..
                } => TurnRowKind::Thought {
                    thinking: *thinking,
                    group: take_locs(at),
                },
                Block::Calls { kind: k, at, .. } => TurnRowKind::Calls {
                    kind: *k,
                    after_changes,
                    script_loc,
                    group: take_locs(at),
                },
                Block::Text { .. } => TurnRowKind::Fallback { fold: None },
            }
        } else {
            let fold = match &b {
                Block::Group { key, steps, .. } => group_fold(key, steps),
                _ => None,
            };
            TurnRowKind::Fallback { fold }
        };
        let reply_head = head && block_has_assistant(&b);
        if reply_head {
            head = false;
        }
        let content = RowContent::Turn {
            start,
            end,
            pt,
            detail: Box::new(TurnRow {
                block: i as u32,
                edges: rhythm::block_edges(&b, tiles),
                kind,
                live: block_live,
                has_mcp_app: match &b {
                    Block::Calls { steps, .. } | Block::Group { steps, .. } =>
                        steps.iter().any(|st| st.tool_ref().is_some_and(|t| t.summary().has_mcp_app())),
                    _ => false,
                },
                reply_head,
                shimmers,
            }),
        };
        match b {
            Block::Group { key, steps, .. } => {
                // An open group's steps arrive whole: as a streaming row, opening one paced its
                // height at text-reveal speeds (seconds for a long group) and shutting snapped.
                out.push(RowSpec {
                    streaming: false,
                    content,
                    key,
                });
                // A group shows all of its calls' images once in a single gallery below the group,
                // open or closed (`context-group.tsx:370-373`, opencode#66430).
                let tools = attachments::group_tool_image_ids(&steps);
                if let Some(first) = tools.first() {
                    let key = format!("ti-{first}");
                    let content = RowContent::ToolImages {
                        start: start as u32,
                        end: end as u32,
                        tools: tools.into_boxed_slice(),
                    };
                    out.push(RowSpec {
                        key,
                        content,
                        streaming: false,
                    });
                }
            }
            Block::Text { key, live, .. } => {
                out.push(RowSpec {
                    content,
                    key,
                    streaming: live,
                });
            }
            Block::Events { key, .. }
            | Block::Subagent { key, .. }
            | Block::Thought { key, .. }
            | Block::Calls { key, .. } => {
                out.push(RowSpec {
                    key,
                    content,
                    streaming: false,
                });
            }
            Block::Question { id, .. } => out.push(RowSpec {
                key: format!("q-{id}"),
                content,
                streaming: false,
            }),
        }
        prev = Some(tool);
    }
    // Like Desktop, only the turn's last step reports its error, 24 below the work above it. A
    // running step's retry shows in the turn's tail (`tail::turn_tail`), so nothing mounts as it
    // starts or clears.
    let Some((at, a)) = steps.iter().enumerate().rev().find_map(|(i, e)| match e {
        Entry::Step(a) => Some((i, *a)),
        _ => None,
    }) else {
        return;
    };
    let message = start + at;
    if live && a.retry().is_some() {
        return;
    }
    if a.has_error() && !a.failure().is_some_and(|f| interrupted(&f.kind)) {
        // 24 below what's above it (`pt-6`), until `rhythm` respaces it.
        out.push(RowSpec {
            key: format!("e-{}", a.id),
            content: RowContent::Error {
                message,
                pt: 24.0,
                reply_head: std::mem::take(&mut head),
            },
            streaming: false,
        });
    }
}
