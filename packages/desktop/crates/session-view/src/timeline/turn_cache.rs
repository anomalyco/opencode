//! Incremental turn projection. A nonempty, separately placed text part flushes every open
//! group (`turns::fold_with_flags`), so the messages through it form an immutable reusable
//! `Rc<[RowSpec]>` prefix chunk. Mutable per-turn bounds (`end`, `live`) live on
//! [`super::Projection::turn_bounds`] so unchanged prefix chunks share across frames without
//! cloning their rows.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use opencode_kit::model::{self, Message, NoticeKind, Part, Transcript};

use super::lru::SessionLru;
use super::span::SpanBuilder;
use super::{RowContent, RowSpec, TurnMeta, TurnRow, TurnRowKind, attachments, interrupted, part_gap, parts, rhythm};
use crate::TimelineHost;
use crate::detail::{Category, Detail, Placement};
use crate::turns::{self, Block, Entry, Step};

const CHUNK: usize = 64;
#[cfg(not(target_arch = "wasm32"))]
const KEPT: usize = 64;
#[cfg(target_arch = "wasm32")]
const KEPT: usize = 16;
#[cfg(not(target_arch = "wasm32"))]
const REST_KEPT: usize = 4;
#[cfg(target_arch = "wasm32")]
const REST_KEPT: usize = 1;

type Flags = (Detail, bool, bool, bool, bool, u32);

struct Chunk {
    end: usize,
    blocks: usize,
    rows: Rc<[RowSpec]>,
    last_step: Option<usize>,
    last_reply: Option<usize>,
    aborted: bool,
    has_idle: bool,
    changed_files: Vec<String>,
}

struct Turn {
    version: u64,
    start: usize,
    flags: Flags,
    chunks: Vec<Chunk>,
}

pub(super) struct PrefixHit {
    pub cursor: usize,
    pub last_step: Option<usize>,
    pub last_reply: Option<usize>,
    pub aborted: bool,
}

super::lru::borrowed_tuple_key! {
    struct OwnedTurnKey(u64, String, String);
    trait TurnKey -> (u64, &str, &str) { |k| (k.0, &k.1, &k.2) }
}

thread_local! {
    static TURNS: RefCell<SessionLru<OwnedTurnKey, Turn, KEPT>> = RefCell::new(SessionLru::new());
}

fn flags_of(detail: &Detail, script_diffs: bool, flatten: bool, turn_diffs: bool, tiles: bool) -> Flags {
    (*detail, script_diffs, flatten, turn_diffs, tiles, crate::scroller::device_scale().to_bits())
}

/// Fast-forwards `span::project` past unchanged frozen prefix chunks starting at `start`.
/// Requires strict `c.end < from && c.end < limit` so message `cursor` itself is also unchanged
/// and still belongs to this turn.
#[allow(clippy::too_many_arguments)]
pub(super) fn prefix<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    start: usize,
    limit: usize,
    detail: &Detail,
    script_diffs: bool,
    flatten: bool,
    turn_diffs: bool,
    changed_out: Option<&mut BTreeSet<String>>,
) -> Option<PrefixHit> {
    let version = s.transcript_version(&t.session)?;
    if detail.placement(Category::Commentary) != Placement::Separate {
        return None;
    }
    let flags = flags_of(detail, script_diffs, flatten, turn_diffs, s.timeline_tiles());
    let lookup = (s.transcript_source_id(), t.session.as_str(), t.messages.get(start)?.id());
    TURNS.with_borrow_mut(|cache| {
        let turn = cache.get_mut(&lookup as &dyn TurnKey).filter(|k| k.start == start && k.flags == flags)?;
        let from = if turn.version == version {
            usize::MAX
        } else {
            s.transcript_changed_from(&t.session, turn.version).unwrap_or(0)
        };
        let keep = turn.chunks.iter().take_while(|c| !c.has_idle && c.end < from && c.end < limit).count();
        if keep == 0 {
            return None;
        }
        let kept = &turn.chunks[..keep];
        if let Some(out) = changed_out {
            for c in kept {
                out.extend(c.changed_files.iter().cloned());
            }
        }
        Some(PrefixHit {
            cursor: kept[keep - 1].end,
            last_step: kept.iter().rev().find_map(|c| c.last_step),
            last_reply: kept.iter().rev().find_map(|c| c.last_reply),
            aborted: kept[keep - 1].aborted,
        })
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rows<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    out: &mut SpanBuilder,
    steps: &[Entry],
    prefix_end: usize,
    start: usize,
    end: usize,
    live: bool,
    detail: &Detail,
    script_diffs: bool,
    flatten: bool,
    turn_diffs: bool,
) {
    if end > start {
        out.push_turn(TurnMeta { start, end, live });
    }
    let total_len = (prefix_end - start) + steps.len();
    // With grouped/hidden commentary, future calls can change placement before the suffix.
    // The ordinary fold remains the authority for those turns and for unversioned hosts.
    let tiles = s.timeline_tiles();
    let visible = &t.messages[..t.visible_len(s.session_revert(&t.session))];
    let stopped = end == visible.len() && s.is_session_stopped(&t.session);
    let phase = turns::Phase::of(steps, live, stopped);
    let can_chunk = total_len >= CHUNK
        && end - start == total_len
        && detail.placement(Category::Commentary) == Placement::Separate;
    let Some(version) = can_chunk.then(|| s.transcript_version(&t.session)).flatten() else {
        let fallback;
        let all = if prefix_end > start {
            fallback = super::entries_in(visible, &t.messages[start..end], detail);
            &fallback[..]
        } else {
            steps
        };
        return phase_rows(&t.session, &mut out.pending, all, start, end, phase, detail, script_diffs, flatten, tiles);
    };
    let source_id = s.transcript_source_id();
    let msg_id = t.messages[start].id();
    let lookup = (source_id, t.session.as_str(), msg_id);
    let flags = flags_of(detail, script_diffs, flatten, turn_diffs, tiles);
    let mut turn = TURNS
        .with_borrow_mut(|cache| cache.remove(&lookup as &dyn TurnKey))
        .filter(|k| k.start == start && k.flags == flags)
        .unwrap_or_else(|| Turn { version, start, flags, chunks: Vec::new() });
    let from = if turn.version == version {
        usize::MAX
    } else {
        s.transcript_changed_from(&t.session, turn.version).unwrap_or(0)
    };
    turn.chunks.truncate(turn.chunks.iter().take_while(|c| c.end <= from && c.end < end).count());
    let mut cursor = turn.chunks.last().map_or(start, |c| c.end);
    let mut blocks = turn.chunks.iter().map(|c| c.blocks).sum::<usize>();
    let recovered;
    let (slice_base, slice_entries): (usize, &[Entry]) = if cursor < prefix_end {
        recovered = super::entries_in(visible, &t.messages[cursor..prefix_end], detail)
            .into_iter()
            .chain(steps.iter().copied())
            .collect::<Vec<_>>();
        (cursor, &recovered)
    } else {
        (prefix_end, steps)
    };
    // Never freeze the last entry: its live text, retry/error and trailing thought placement
    // still depend on the turn's state even when the transcript version didn't move.
    let tail_avail = end - cursor;
    let tail_slice = &slice_entries[cursor - slice_base..end - slice_base];
    let last_barrier = tail_slice[..tail_avail.saturating_sub(1)]
        .iter()
        .rposition(barrier)
        .map(|i| cursor + i + 1);
    for next in cursor + 1..end {
        if (next - cursor < CHUNK && Some(next) != last_barrier) || !barrier(&slice_entries[next - slice_base - 1]) {
            continue;
        }
        let chunk = project_chunk(
            t,
            &slice_entries[cursor - slice_base..next - slice_base],
            start,
            cursor,
            next,
            blocks,
            detail,
            script_diffs,
            flatten,
            tiles,
        );
        blocks += chunk.blocks;
        cursor = next;
        turn.chunks.push(chunk);
    }
    if let Some(first) = turn.chunks.iter().find_map(|c| c.rows.first()) {
        out.flush_pending(t, Some(first));
        for chunk in &turn.chunks {
            if !chunk.rows.is_empty() {
                out.push_chunk(chunk.rows.clone());
            }
        }
    }
    project_tail(
        &t.session,
        &mut out.pending,
        &slice_entries[cursor - slice_base..end - slice_base],
        start,
        cursor,
        end,
        blocks,
        phase,
        detail,
        script_diffs,
        flatten,
        tiles,
    );
    turn.version = version;
    let key = OwnedTurnKey(source_id, t.session.clone(), msg_id.to_owned());
    super::lru::ensure_rest_hook();
    TURNS.with_borrow_mut(|cache| {
        cache.insert_or_evict(key, turn);
    });
}

pub(super) fn rest_trim(kept: &[(u64, String)], full_rest: bool) {
    TURNS.with(|cell| {
        let Ok(mut m) = cell.try_borrow_mut() else { return };
        if kept.is_empty() {
            m.trim_to(0);
            return;
        }
        m.retain_and_shrink(|k, _| kept.iter().any(|(src, id)| *src == k.0 && id == &k.1));
        let per_session = if full_rest { REST_KEPT } else { REST_KEPT * 2 };
        m.trim_to(per_session.saturating_mul(kept.len().max(1)));
    });
}

pub(super) fn retain_kept(kept: &[(u64, String)]) {
    TURNS.with(|cell| {
        let Ok(mut m) = cell.try_borrow_mut() else { return };
        if kept.is_empty() {
            m.trim_to(0);
        } else {
            m.retain_and_shrink(|k, _| kept.iter().any(|(src, id)| *src == k.0 && id == &k.1));
        }
    });
}

pub(super) fn forget_sessions(ids: &[String]) {
    TURNS.with(|cell| {
        if let Ok(mut m) = cell.try_borrow_mut() {
            m.retain_and_shrink(|k, _| !ids.iter().any(|id| id == &k.1));
        }
    });
}

pub(super) fn cache_bytes(seen_rc: &mut std::collections::HashSet<usize>) -> usize {
    TURNS.with(|cell| {
        cell.try_borrow().map_or(0, |m| {
            m.table_bytes().saturating_add(m.iter().fold(0usize, |acc, (k, t)| {
                let chunks = t.chunks.iter().fold(
                    t.chunks.capacity().saturating_mul(std::mem::size_of::<Chunk>()),
                    |a, c| {
                        let files = c.changed_files.iter().fold(
                            c.changed_files.capacity().saturating_mul(std::mem::size_of::<String>()),
                            |f, s| f.saturating_add(s.capacity()),
                        );
                        a.saturating_add(super::tls::rc_rows_bytes(&c.rows, seen_rc)).saturating_add(files)
                    },
                );
                acc.saturating_add(k.1.capacity()).saturating_add(k.2.capacity()).saturating_add(chunks)
            }))
        })
    })
}

fn barrier(entry: &Entry) -> bool {
    let Entry::Step(a) = entry else { return false };
    !a.has_error()
        && a.failure().is_none()
        && a.retry().is_none()
        && matches!(a.parts.last(), Some(Part::Text { text }) if !text.is_blank())
}

fn relocate_rows(rows: &mut [RowSpec], start: usize, from: usize, blocks: usize, frozen_prefix: bool) -> usize {
    let count = rows.iter().filter(|r| matches!(r.content, RowContent::Turn { .. } | RowContent::TurnText { .. })).count();
    for (i, row) in rows.iter_mut().enumerate() {
        match &mut row.content {
            RowContent::Turn { start: at, pt, detail, .. } => {
                // Preserve full-turn coordinates and block numbers, including the fallback
                // renderer and jump-to-message behavior. Only the work is chunked.
                *at = start;
                detail.block = detail.block.saturating_add(u32::try_from(blocks).unwrap_or(u32::MAX));
                let by = u32::try_from(from - start).unwrap_or(u32::MAX);
                let shift_group = |group: &mut Rc<[crate::turns::Loc]>| {
                    if let Some(slice) = Rc::get_mut(group) {
                        for loc in slice {
                            loc.entry += by;
                        }
                    } else {
                        *group = group
                            .iter()
                            .map(|&loc| crate::turns::Loc { entry: loc.entry + by, ..loc })
                            .collect();
                    }
                };
                match &mut detail.kind {
                    super::TurnRowKind::Group { group, .. } => {
                        if by != 0 { Rc::make_mut(group).shift(by); }
                    }
                    super::TurnRowKind::Events { group }
                    | super::TurnRowKind::Thought { group, .. } => shift_group(group),
                    super::TurnRowKind::Subagent { loc } | super::TurnRowKind::Question { loc } | super::TurnRowKind::Secret { loc } => {
                        loc.entry += by;
                    }
                    super::TurnRowKind::Calls { script_loc, group, .. } => {
                        if let Some(sl) = script_loc {
                            sl.entry += by;
                        }
                        shift_group(group);
                    }
                    super::TurnRowKind::Fallback { .. } => {}
                }
                if i == 0 && from > start {
                    *pt = super::part_gap(Some(false), true);
                }
            }
            RowContent::TurnText { live, pt, .. } => {
                if frozen_prefix {
                    *live = false;
                    row.streaming = false;
                }
                if i == 0 && from > start {
                    *pt = super::part_gap(Some(false), false);
                }
            }
            RowContent::ToolImages { start: at, .. } => *at = start as u32,
            _ => {}
        }
    }
    count
}

#[allow(clippy::too_many_arguments)]
fn project_chunk(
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
) -> Chunk {
    let mut rows = Vec::new();
    phase_rows(&t.session, &mut rows, steps, from, end, turns::Phase::Live, detail, script_diffs, flatten, tiles);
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
            Message::Notice(n) if n.kind == NoticeKind::Idle => has_idle = true,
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
fn project_tail(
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
) {
    let base = out.len();
    phase_rows(session, out, steps, from, end, phase, detail, script_diffs, flatten, tiles);
    relocate_rows(&mut out[base..], start, from, blocks, false);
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
    st.tool_ref()
        .is_some_and(|t| matches!(t.status, model::ToolStatus::Pending | model::ToolStatus::Running))
        || matches!(st, Step::Thought { took_ms: None, .. })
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
        Block::Group { steps: bsteps, at, .. } | Block::Calls { steps: bsteps, at, .. } => {
            !at.is_empty()
                && at.iter().all(|loc| entry_is_completed(steps, loc.entry as usize))
                && !bsteps.iter().any(step_is_active)
        }
        Block::Thought { steps: bsteps, at, live: thinking, .. } => {
            !*thinking
                && !at.is_empty()
                && at.iter().all(|loc| entry_is_completed(steps, loc.entry as usize))
                && !bsteps.iter().any(step_is_active)
        }
        Block::Events { at, .. } => {
            !at.is_empty() && at.iter().all(|loc| entry_is_completed(steps, loc.entry as usize))
        }
        Block::Subagent { step, at, .. } => {
            entry_is_completed(steps, at.entry as usize) && !step_is_active(step)
        }
        Block::Question { status, at, .. } | Block::Secret { status, at, .. } => {
            entry_is_completed(steps, at.entry as usize)
                && !matches!(status, model::ToolStatus::Pending | model::ToolStatus::Running)
        }
        Block::Text { .. } => false,
    }
}

/// A turn's rows, `steps` being its messages `start..end` one for one. `live`: these steps end
/// the transcript and the last one is still running.
#[allow(clippy::too_many_arguments)]
pub fn turn_rows(
    session: &str, out: &mut Vec<RowSpec>, steps: &[Entry], start: usize, end: usize, live: bool,
    detail: &Detail, script_diffs: bool, flatten_cm: bool, tiles: bool,
) {
    phase_rows(session, out, steps, start, end, turns::Phase::of(steps, live, false), detail, script_diffs, flatten_cm, tiles);
}

#[allow(clippy::too_many_arguments)]
fn phase_rows(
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
) {
    let live = phase == turns::Phase::Live;
    let blocks = turns::fold_turn((session, start), steps, phase, detail, script_diffs, flatten_cm);
    let script_links = turns::script_placement_locs(&blocks);
    let direct = end - start == steps.len();
    let block_count = blocks.len();
    // Whether the row above was a tool; `None` above the turn's first row.
    let mut prev: Option<bool> = None;
    let take_locs = |at: &mut Vec<turns::Loc>| Rc::<[turns::Loc]>::from(std::mem::take(at));
    let group_fold = |key: &str, steps: &[Step]| {
        let f = turns::group_disclosure_key(key, steps);
        (f != key).then(|| f.into_boxed_str())
    };
    for (i, mut b) in blocks.into_iter().enumerate() {
        let tool = !matches!(b, Block::Text { .. });
        let pt = part_gap(prev, tool);
        if direct && let Block::Text { key, msg, part, live, .. } = b {
            out.push(RowSpec {
                content: RowContent::TurnText { message: start + msg, part, live, pt },
                key,
                streaming: live,
            });
            prev = Some(tool);
            continue;
        }
        let shimmers = match &b {
            Block::Thought { live: thinking, steps, .. } => *thinking || (live && steps.iter().any(|st| matches!(st, Step::Thought { took_ms: None, .. }))),
            Block::Group { steps, .. } => {
                live && !steps.is_empty()
                    && steps.iter().all(|st| matches!(st, Step::Thought { .. }))
                    && steps.iter().any(|st| matches!(st, Step::Thought { took_ms: None, .. }))
            }
            _ => false,
        };
        let (after_changes, script_loc) = script_links.get(i).copied().unwrap_or((false, None));
        let block_live = live && !block_is_settled_prefix(&b, steps, i, block_count, direct, shimmers, script_loc);
        let kind = if direct {
            match &mut b {
                Block::Group { key, steps, at } => {
                    TurnRowKind::Group { after_changes, group: Rc::new(super::GroupLocs::new(std::mem::take(at))), fold: group_fold(key, steps) }
                }
                Block::Events { at, .. } => TurnRowKind::Events { group: take_locs(at) },
                Block::Subagent { at, .. } => TurnRowKind::Subagent { loc: *at },
                Block::Question { at, .. } => TurnRowKind::Question { loc: *at },
                Block::Secret { at, .. } => TurnRowKind::Secret { loc: *at },
                Block::Thought { at, live: thinking, .. } => TurnRowKind::Thought { thinking: *thinking, group: take_locs(at) },
                Block::Calls { kind: k, at, .. } => TurnRowKind::Calls { kind: *k, after_changes, script_loc, group: take_locs(at) },
                Block::Text { .. } => TurnRowKind::Fallback { fold: None },
            }
        } else {
            let fold = match &b {
                Block::Group { key, steps, .. } => group_fold(key, steps),
                _ => None,
            };
            TurnRowKind::Fallback { fold }
        };
        let content = RowContent::Turn {
            start,
            end,
            pt,
            detail: Box::new(TurnRow { block: i as u32, edges: rhythm::block_edges(&b, tiles), kind, live: block_live, shimmers }),
        };
        match b {
            Block::Group { key, steps, .. } => {
                // An open group's steps arrive whole: as a streaming row, opening one paced its
                // height at text-reveal speeds (seconds for a long group) and shutting snapped.
                out.push(RowSpec { streaming: false, content, key });
                // A group shows all of its calls' images once in a single gallery below the group,
                // open or closed (`context-group.tsx:370-373`, opencode#66430).
                let tools = attachments::group_tool_image_ids(&steps);
                if let Some(first) = tools.first() {
                    let key = format!("ti-{first}");
                    let content = RowContent::ToolImages { start: start as u32, end: end as u32, tools: tools.into_boxed_slice() };
                    out.push(RowSpec { key, content, streaming: false });
                }
            }
            Block::Text { key, live, .. } => {
                out.push(RowSpec { content, key, streaming: live });
            }
            Block::Events { key, .. } | Block::Subagent { key, .. } | Block::Thought { key, .. } | Block::Calls { key, .. } => {
                out.push(RowSpec { key, content, streaming: false });
            }
            Block::Question { id, .. } => out.push(RowSpec { key: format!("q-{id}"), content, streaming: false }),
            Block::Secret { id, .. } => out.push(RowSpec { key: format!("sec-{id}"), content, streaming: false }),
        }
        prev = Some(tool);
    }
    // Like Desktop, only the turn's last step reports its error, 24 below the work above it. A
    // running step's retry shows in the turn's tail (`tail::turn_tail`), so nothing mounts as it
    // starts or clears.
    let Some((at, a)) = steps.iter().enumerate().rev().find_map(|(i, e)| match e {
        Entry::Step(a) => Some((i, *a)),
        _ => None,
    }) else { return };
    let message = start + at;
    if live && a.retry().is_some() {
        return;
    }
    if a.has_error() && !a.failure().is_some_and(|f| interrupted(&f.kind)) {
        // 24 below what's above it (`pt-6`), until `rhythm` respaces it.
        out.push(RowSpec { key: format!("e-{}", a.id), content: RowContent::Error { message, pt: 24.0 }, streaming: false });
    }
}
