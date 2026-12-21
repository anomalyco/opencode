//! Incremental turn projection. A nonempty, separately placed text part flushes every open
//! group (`turns::fold_with_flags`), so the messages through it form an immutable reusable
//! `Rc<[RowSpec]>` prefix chunk. Mutable per-turn bounds (`end`, `live`) live on
//! [`super::Projection::turn_bounds`] so unchanged prefix chunks share across frames without
//! cloning their rows.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;

#[path = "chunks.rs"]
mod chunks;

pub use chunks::turn_rows;

use opencode_kit::model::{Message, Transcript};

use super::lru::SessionLru;
use super::span::SpanBuilder;
use super::{RowContent, RowSpec, TurnMeta};
use crate::detail::{Category, Detail, Placement};
use crate::turns::{self, Entry};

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

pub(super) struct Chunk {
    pub(super) end: usize,
    pub(super) blocks: usize,
    pub(super) rows: Rc<[RowSpec]>,
    pub(super) last_step: Option<usize>,
    pub(super) last_reply: Option<usize>,
    pub(super) aborted: bool,
    pub(super) has_idle: bool,
    pub(super) changed_files: Vec<String>,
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

fn flags_of(
    detail: &Detail,
    script_diffs: bool,
    flatten: bool,
    turn_diffs: bool,
    tiles: bool,
) -> Flags {
    (
        *detail,
        script_diffs,
        flatten,
        turn_diffs,
        tiles,
        crate::scroller::device_scale().to_bits(),
    )
}

/// Host inputs needed by incremental turn chunk caching, erased from `TimelineHost`.
pub(super) struct TurnCacheHost<'a> {
    pub(super) source_id: u64,
    pub(super) version: Option<u64>,
    pub(super) revert: Option<&'a str>,
    pub(super) stopped: bool,
    pub(super) tiles: bool,
    pub(super) changed_from: &'a dyn Fn(u64) -> Option<usize>,
}

/// Fast-forwards `span::project` past unchanged frozen prefix chunks starting at `start`.
/// Requires strict `c.end < from && c.end < limit` so message `cursor` itself is also unchanged
/// and still belongs to this turn.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn prefix(
    host: &TurnCacheHost<'_>,
    t: &Transcript,
    start: usize,
    limit: usize,
    detail: &Detail,
    script_diffs: bool,
    flatten: bool,
    turn_diffs: bool,
    changed_out: Option<&mut BTreeSet<String>>,
) -> Option<PrefixHit> {
    let version = host.version?;
    if detail.placement(Category::Commentary) != Placement::Separate {
        return None;
    }
    let flags = flags_of(detail, script_diffs, flatten, turn_diffs, host.tiles);
    let lookup = (
        host.source_id,
        t.session.as_str(),
        t.messages.get(start)?.id(),
    );
    TURNS.with_borrow_mut(|cache| {
        let turn = cache
            .get_mut(&lookup as &dyn TurnKey)
            .filter(|k| k.start == start && k.flags == flags)?;
        let from = if turn.version == version {
            usize::MAX
        } else {
            (host.changed_from)(turn.version).unwrap_or(0)
        };
        let keep = turn
            .chunks
            .iter()
            .take_while(|c| !c.has_idle && c.end < from && c.end < limit)
            .count();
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

/// Returns `rows` with `reply_head` cleared without mutating a shared cached chunk.
fn without_reply_head(rows: &Rc<[RowSpec]>) -> Rc<[RowSpec]> {
    if !rows.iter().any(RowSpec::is_reply_head) {
        return rows.clone();
    }
    let mut owned = rows.to_vec();
    for r in &mut owned {
        match &mut r.content {
            RowContent::Turn { detail, .. } => detail.reply_head = false,
            RowContent::TurnText { reply_head, .. } | RowContent::Error { reply_head, .. } => {
                *reply_head = false;
            }
            _ => {}
        }
    }
    owned.into()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn rows(
    host: &TurnCacheHost<'_>,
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
    allow_head: bool,
) -> bool {
    if end > start {
        out.push_turn(TurnMeta { start, end, live });
    }
    let total_len = (prefix_end - start) + steps.len();
    // With grouped/hidden commentary, future calls can change placement before the suffix.
    // The ordinary fold remains the authority for those turns and for unversioned hosts.
    let tiles = host.tiles;
    let is_reply = !matches!(t.messages.get(start), Some(Message::Note { .. }))
        && t.messages
            .get(start..end)
            .is_some_and(|ms| ms.iter().any(|m| matches!(m, Message::Assistant(_))));
    let visible = &t.messages[..t.visible_len(host.revert)];
    let stopped = end == visible.len() && host.stopped;
    let phase = turns::Phase::of(steps, live, stopped);
    let can_chunk = total_len >= CHUNK
        && end - start == total_len
        && detail.placement(Category::Commentary) == Placement::Separate;
    let Some(version) = can_chunk.then_some(host.version).flatten() else {
        let fallback;
        let all = if prefix_end > start {
            fallback = super::entries_in(visible, &t.messages[start..end], detail);
            &fallback[..]
        } else {
            steps
        };
        let lead = allow_head && is_reply;
        let before = out.pending.len();
        chunks::phase_rows(
            &t.session,
            &mut out.pending,
            all,
            start,
            end,
            phase,
            detail,
            script_diffs,
            flatten,
            tiles,
            lead,
        );
        return lead && out.pending[before..].iter().any(RowSpec::is_reply_head);
    };
    let source_id = host.source_id;
    let msg_id = t.messages[start].id();
    let lookup = (source_id, t.session.as_str(), msg_id);
    let flags = flags_of(detail, script_diffs, flatten, turn_diffs, tiles);
    let mut turn = TURNS
        .with_borrow_mut(|cache| cache.remove(&lookup as &dyn TurnKey))
        .filter(|k| k.start == start && k.flags == flags)
        .unwrap_or_else(|| Turn {
            version,
            start,
            flags,
            chunks: Vec::new(),
        });
    let from = if turn.version == version {
        usize::MAX
    } else {
        (host.changed_from)(turn.version).unwrap_or(0)
    };
    turn.chunks.truncate(
        turn.chunks
            .iter()
            .take_while(|c| c.end <= from && c.end < end)
            .count(),
    );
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
        .rposition(chunks::barrier)
        .map(|i| cursor + i + 1);
    for next in cursor + 1..end {
        if (next - cursor < CHUNK && Some(next) != last_barrier)
            || !chunks::barrier(&slice_entries[next - slice_base - 1])
        {
            continue;
        }
        let chunk = chunks::project_chunk(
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
            is_reply && blocks == 0,
        );
        blocks += chunk.blocks;
        cursor = next;
        turn.chunks.push(chunk);
    }
    let lead = allow_head && is_reply;
    let chunk_head = lead
        && turn
            .chunks
            .iter()
            .any(|c| c.rows.iter().any(RowSpec::is_reply_head));
    if let Some(first) = turn.chunks.iter().find_map(|c| c.rows.first()) {
        out.flush_pending(t, Some(first));
        for chunk in &turn.chunks {
            if !chunk.rows.is_empty() {
                let rows = if allow_head {
                    chunk.rows.clone()
                } else {
                    without_reply_head(&chunk.rows)
                };
                out.push_chunk(rows);
            }
        }
    }
    let tail_before = out.pending.len();
    chunks::project_tail(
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
        lead && blocks == 0,
    );
    let tail_head = lead
        && !chunk_head
        && out.pending[tail_before..].iter().any(RowSpec::is_reply_head);
    turn.version = version;
    let key = OwnedTurnKey(source_id, t.session.clone(), msg_id.to_owned());
    super::lru::ensure_rest_hook();
    TURNS.with_borrow_mut(|cache| {
        cache.insert_or_evict(key, turn);
    });
    chunk_head || tail_head
}

const INDEX_THRESHOLD: usize = 16;

fn retain_kept_in(m: &mut SessionLru<OwnedTurnKey, Turn, KEPT>, kept: &[(u64, String)]) {
    let kept_set: Option<HashSet<(u64, &str)>> =
        (kept.len() > INDEX_THRESHOLD && m.iter().nth(1).is_some())
            .then(|| kept.iter().map(|(src, id)| (*src, id.as_str())).collect());
    m.retain_and_shrink(|k, _| match &kept_set {
        Some(set) => set.contains(&(k.0, k.1.as_str())),
        None => kept.iter().any(|(src, id)| *src == k.0 && id == &k.1),
    });
}

pub(super) fn rest_trim(kept: &[(u64, String)], full_rest: bool) {
    TURNS.with(|cell| {
        let Ok(mut m) = cell.try_borrow_mut() else {
            return;
        };
        if kept.is_empty() {
            m.trim_to(0);
            return;
        }
        retain_kept_in(&mut m, kept);
        let per_session = if full_rest { REST_KEPT } else { REST_KEPT * 2 };
        m.trim_to(per_session.saturating_mul(kept.len().max(1)));
    });
}

pub(super) fn retain_kept(kept: &[(u64, String)]) {
    TURNS.with(|cell| {
        let Ok(mut m) = cell.try_borrow_mut() else {
            return;
        };
        if kept.is_empty() {
            m.trim_to(0);
        } else {
            retain_kept_in(&mut m, kept);
        }
    });
}

pub(super) fn forget_sessions(ids: &[String]) {
    TURNS.with(|cell| {
        let Ok(mut m) = cell.try_borrow_mut() else {
            return;
        };
        let id_set: Option<HashSet<&str>> =
            (ids.len() > INDEX_THRESHOLD && m.iter().nth(1).is_some())
                .then(|| ids.iter().map(String::as_str).collect());
        m.retain_and_shrink(|k, _| match &id_set {
            Some(set) => !set.contains(k.1.as_str()),
            None => !ids.iter().any(|id| id == &k.1),
        });
    });
}

pub(super) fn cache_bytes(seen_rc: &mut std::collections::HashSet<usize>) -> usize {
    TURNS.with(|cell| {
        cell.try_borrow().map_or(0, |m| {
            m.table_bytes()
                .saturating_add(m.iter().fold(0usize, |acc, (k, t)| {
                    let chunks = t.chunks.iter().fold(
                        t.chunks
                            .capacity()
                            .saturating_mul(std::mem::size_of::<Chunk>()),
                        |a, c| {
                            let files = c.changed_files.iter().fold(
                                c.changed_files
                                    .capacity()
                                    .saturating_mul(std::mem::size_of::<String>()),
                                |f, s| f.saturating_add(s.capacity()),
                            );
                            a.saturating_add(super::tls::rc_rows_bytes(&c.rows, seen_rc))
                                .saturating_add(files)
                        },
                    );
                    acc.saturating_add(k.1.capacity())
                        .saturating_add(k.2.capacity())
                        .saturating_add(chunks)
                }))
        })
    })
}
