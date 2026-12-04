//! Incremental turn projection. A nonempty, separately placed text part flushes every open
//! group (`turns::fold_with_flags`), so the messages through it form a reusable prefix.
//! Keep the uncertain suffix: a later tool can still turn its text into commentary or join
//! its thoughts/calls. Unknown edits, history replacement and detail changes rebuild it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use opencode_kit::model::{Part, Transcript};

use super::{RowContent, RowSpec};
use crate::TimelineHost;
use crate::detail::{Category, Detail, Placement};
use crate::turns::Entry;

const CHUNK: usize = 64;
const KEPT: usize = 256;

struct Chunk {
    end: usize,
    blocks: usize,
    rows: Vec<RowSpec>,
}

struct Turn {
    version: u64,
    start: usize,
    flags: (Detail, bool, bool, u32),
    chunks: Vec<Chunk>,
    last_used: u64,
}

thread_local! {
    static TURNS: RefCell<HashMap<(u64, String, String), Turn>> = RefCell::new(HashMap::new());
    static LRU_TICK: Cell<u64> = const { Cell::new(0) };
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rows<S: TimelineHost>(
    s: &S, t: &Transcript, out: &mut Vec<RowSpec>, steps: &[Entry],
    start: usize, end: usize, live: bool, detail: &Detail, script_diffs: bool, flatten: bool,
) {
    // With grouped/hidden commentary, future calls can change placement before the suffix.
    // The ordinary fold remains the authority for those turns and for unversioned hosts.
    let Some(version) = s.transcript_version(&t.session) else {
        return super::turn_rows(out, steps, start, end, live, detail, script_diffs, flatten);
    };
    if steps.len() < CHUNK || end - start != steps.len()
        || detail.placement(Category::Commentary) != Placement::Separate
    {
        return super::turn_rows(out, steps, start, end, live, detail, script_diffs, flatten);
    }
    let key = (s.transcript_source_id(), t.session.clone(), t.messages[start].id().to_owned());
    let flags = (*detail, script_diffs, flatten, crate::scroller::device_scale().to_bits());
    let mut turn = TURNS.with_borrow_mut(|cache| cache.remove(&key))
        .filter(|k| k.start == start && k.flags == flags)
        .unwrap_or(Turn { version, start, flags, chunks: Vec::new(), last_used: 0 });
    let from = if turn.version == version { end } else {
        s.transcript_changed_from(&t.session, turn.version).unwrap_or(0).min(end)
    };
    turn.chunks.truncate(turn.chunks.iter().take_while(|c| c.end <= from && c.end < end).count());
    let mut cursor = turn.chunks.last().map_or(start, |c| c.end);
    let mut blocks = turn.chunks.iter().map(|c| c.blocks).sum::<usize>();
    // Never freeze the last entry: its live text, retry/error and trailing thought placement
    // still depend on the turn's state even when the transcript version didn't move.
    let last_barrier = steps[..steps.len() - 1].iter().rposition(barrier).map(|i| start + i + 1);
    for next in cursor + 1..end {
        if (next - cursor < CHUNK && Some(next) != last_barrier) || !barrier(&steps[next - start - 1]) {
            continue;
        }
        let chunk = project(steps, start, cursor, next, blocks, true, detail, script_diffs, flatten);
        blocks += chunk.blocks;
        cursor = next;
        turn.chunks.push(chunk);
    }
    for chunk in &turn.chunks {
        append(out, chunk, end, live, true);
    }
    let tail = project(steps, start, cursor, end, blocks, live, detail, script_diffs, flatten);
    append(out, &tail, end, live, false);
    let tick = LRU_TICK.get().wrapping_add(1);
    LRU_TICK.set(tick);
    turn.version = version;
    turn.last_used = tick;
    TURNS.with_borrow_mut(|cache| {
        if cache.len() >= KEPT
            && let Some(oldest) = cache.iter().min_by_key(|(_, v)| v.last_used).map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(key, turn);
    });
}

fn barrier(entry: &Entry) -> bool {
    let Entry::Step(a) = entry else { return false };
    a.error.is_none() && a.retry.is_none()
        && matches!(a.parts.last(), Some(Part::Text { text }) if !text.trim().is_empty())
}

#[allow(clippy::too_many_arguments)]
fn project(
    steps: &[Entry], start: usize, from: usize, end: usize, blocks: usize,
    live: bool, detail: &Detail, script_diffs: bool, flatten: bool,
) -> Chunk {
    let mut rows = Vec::new();
    super::turn_rows(&mut rows, &steps[from - start..end - start], from, end, live, detail, script_diffs, flatten);
    let count = rows.iter().filter(|r| matches!(r.content, RowContent::Turn { .. } | RowContent::TurnText { .. })).count();
    for (i, row) in rows.iter_mut().enumerate() {
        match &mut row.content {
            RowContent::Turn { start: at, block, kind, loc, group, pt, .. } => {
                // Preserve full-turn coordinates and block numbers, including the fallback
                // renderer and jump-to-message behavior. Only the work is chunked.
                *at = start;
                *block += blocks;
                let by = (from - start) as u32;
                if let Some(loc) = loc { loc.entry += by; }
                if let super::TurnRowKind::Calls { script_loc: Some(sl), .. } = kind {
                    sl.entry += by;
                }
                if let Some(group) = group {
                    for loc in std::rc::Rc::make_mut(group) { loc.entry += by; }
                }
                if i == 0 && from > start { *pt = super::part_gap(Some(false), true); }
            }
            RowContent::TurnText { pt, .. } if i == 0 && from > start => {
                *pt = super::part_gap(Some(false), false);
            }
            RowContent::ToolImages { start: at, .. } => *at = start,
            _ => {}
        }
    }
    Chunk { end, blocks: count, rows }
}

fn append(out: &mut Vec<RowSpec>, chunk: &Chunk, end: usize, live: bool, prefix: bool) {
    out.extend(chunk.rows.iter().cloned().map(|mut row| {
        match &mut row.content {
            RowContent::Turn { end: to, live: running, shimmers, .. } => {
                *to = end;
                *running = live;
                *shimmers &= live;
            }
            RowContent::ToolImages { end: to, .. } => *to = end,
            RowContent::TurnText { live, .. } if prefix => {
                *live = false;
                row.streaming = false;
            }
            _ => {}
        }
        row
    }));
}
