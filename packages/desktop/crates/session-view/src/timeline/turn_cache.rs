//! Incremental turn projection. A nonempty, separately placed text part flushes every open
//! group (`turns::fold_with_flags`), so the messages through it form an immutable reusable
//! `Rc<[RowSpec]>` prefix chunk. Mutable per-turn bounds (`end`, `live`) live on
//! [`super::Projection::turn_bounds`] so unchanged prefix chunks share across frames without
//! cloning their rows.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use opencode_kit::model::{Message, NoticeKind, Part, Transcript};

use super::lru::SessionLru;
use super::span::SpanBuilder;
use super::{RowContent, RowSpec, TurnMeta, interrupted, parts, rhythm};
use crate::TimelineHost;
use crate::detail::{Category, Detail, Placement};
use crate::turns::Entry;

const CHUNK: usize = 64;
const KEPT: usize = 64;
const REST_KEPT: usize = 4;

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

#[derive(Clone)]
struct OwnedTurnKey(u64, String, String);

trait TurnKey {
    fn parts(&self) -> (u64, &str, &str);
}

impl TurnKey for OwnedTurnKey {
    fn parts(&self) -> (u64, &str, &str) { (self.0, &self.1, &self.2) }
}

impl TurnKey for (u64, &str, &str) {
    fn parts(&self) -> (u64, &str, &str) { *self }
}

impl PartialEq for OwnedTurnKey {
    fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
}

impl Eq for OwnedTurnKey {}

impl std::hash::Hash for OwnedTurnKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) { self.parts().hash(state); }
}

impl<'a> std::borrow::Borrow<dyn TurnKey + 'a> for OwnedTurnKey {
    fn borrow(&self) -> &(dyn TurnKey + 'a) { self }
}

impl PartialEq for dyn TurnKey + '_ {
    fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
}

impl Eq for dyn TurnKey + '_ {}

impl std::hash::Hash for dyn TurnKey + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) { self.parts().hash(state); }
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
    let Some(version) = s.transcript_version(&t.session) else {
        let fallback;
        let all = if prefix_end > start {
            fallback = super::entries_in(visible, &t.messages[start..end], detail);
            &fallback[..]
        } else {
            steps
        };
        return super::turn_rows(&t.session, &mut out.pending, all, start, end, live, detail, script_diffs, flatten, tiles);
    };
    if total_len < CHUNK || end - start != total_len || detail.placement(Category::Commentary) != Placement::Separate {
        let fallback;
        let all = if prefix_end > start {
            fallback = super::entries_in(visible, &t.messages[start..end], detail);
            &fallback[..]
        } else {
            steps
        };
        return super::turn_rows(&t.session, &mut out.pending, all, start, end, live, detail, script_diffs, flatten, tiles);
    }
    let source_id = s.transcript_source_id();
    let msg_id = t.messages[start].id();
    let lookup = (source_id, t.session.as_str(), msg_id);
    let flags = flags_of(detail, script_diffs, flatten, turn_diffs, tiles);
    let mut turn = TURNS
        .with_borrow_mut(|cache| cache.remove(&lookup as &dyn TurnKey))
        .filter(|k| k.start == start && k.flags == flags)
        .unwrap_or(Turn { version, start, flags, chunks: Vec::new() });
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
    if turn.chunks.iter().any(|c| !c.rows.is_empty()) {
        out.flush_pending(t);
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
        live,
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
        && matches!(a.parts.last(), Some(Part::Text { text }) if !text.trim().is_empty())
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
                    super::TurnRowKind::Group { group, .. }
                    | super::TurnRowKind::Events { group }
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
    super::turn_rows(&t.session, &mut rows, steps, from, end, true, detail, script_diffs, flatten, tiles);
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
    live: bool,
    detail: &Detail,
    script_diffs: bool,
    flatten: bool,
    tiles: bool,
) {
    let base = out.len();
    super::turn_rows(session, out, steps, from, end, live, detail, script_diffs, flatten, tiles);
    relocate_rows(&mut out[base..], start, from, blocks, false);
}