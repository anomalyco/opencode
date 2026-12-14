//! UI-thread timeline TLS cache byte accounting and rest/maintenance trimming.
//!
//! Shares one `seen_rc` pointer set across `projection::SESSIONS` and `turn_cache::TURNS` so
//! `Rc<[RowSpec]>`, `Rc<RowSpec>`, `Rc<Projection>`, and `Rc<[turns::Loc]>` allocations are
//! counted once with zero double-counting against `app.transcripts` or `app.pages`.

use std::collections::HashSet;
use std::rc::Rc;

use super::group_hash::SessionCache;
use super::projection::{Fill, Kept, Projection, Session};
use super::span::SpanOut;
use super::{RowContent, RowSpec, TurnDiffDetail, TurnMeta, TurnRow, TurnRowKind, TurnTailDetail};
use crate::turns;

/// Approximate UI-thread owned heap bytes retained across timeline TLS caches
/// (`projection::SESSIONS`, `turn_cache::TURNS`, `group_hash::CACHE`, `stamp_cache::CACHE`,
/// `row_height::TEXT_SCANS` + `EST_CACHE`, `turn_of::TURN_OF`, `pose::STICKY_CACHE`,
/// `parts::ABS_CACHE`, and `table_fmt::STREAM_CACHE`).
pub fn tls_cache_bytes() -> usize {
    let mut seen_rc = HashSet::new();
    super::projection::cache_bytes(&mut seen_rc)
        .saturating_add(super::turn_cache::cache_bytes(&mut seen_rc))
        .saturating_add(super::group_hash::cache_bytes())
        .saturating_add(super::stamp_cache::cache_bytes())
        .saturating_add(super::row_height::cache_bytes())
        .saturating_add(super::turn_of_cache_bytes())
        .saturating_add(super::pose::cache_bytes())
        .saturating_add(super::parts::cache_bytes())
        .saturating_add(crate::table_fmt::cache_bytes())
}

/// Trims timeline TLS caches to active session(s) (`keep_sessions`) and shrinks map capacities.
/// When `keep_sessions` is `Some(&[])` (e.g. Home), evicts every cached session.
pub(crate) fn rest_trim(keep_sessions: Option<&[&str]>, full_rest: bool) {
    let Some(kept) = super::projection::rest_trim_for(keep_sessions) else { return };
    super::group_hash::rest_trim(&kept, full_rest);
    super::stamp_cache::rest_trim(&kept, full_rest);
    super::turn_cache::rest_trim(&kept, full_rest);
    super::row_height::rest_trim(!kept.is_empty(), full_rest);
    super::rest_turn_of(&kept);
    super::pose::rest_trim(&kept);
    super::parts::rest_trim();
    crate::table_fmt::rest_trim();
}

/// Active 30-second retention: drops closed/stale sessions from per-session timeline TLS caches
/// and applies bounded non-disruptive maintenance trims to shared row-height, timestamp, table,
/// and tool byte-LRU caches while preserving all `keep_sessions` (all open tabs + sibling
/// windows) untouched for 0 ms switch.
pub(crate) fn retain_sessions(keep_sessions: &[&str]) {
    let Some(kept) = super::projection::rest_trim_for(Some(keep_sessions)) else { return };
    super::group_hash::rest_trim(&kept, false);
    super::stamp_cache::rest_trim(&kept, false);
    super::turn_cache::retain_kept(&kept);
    super::row_height::rest_trim(!kept.is_empty(), false);
    super::rest_turn_of(&kept);
    super::pose::rest_trim(&kept);
    super::parts::rest_trim();
    crate::table_fmt::rest_trim();
    crate::tools::rest_trim(Some(keep_sessions), false);
}

/// Immediately evicts closed or hibernated `session_ids` from all per-session timeline TLS caches.
pub(crate) fn forget_sessions(session_ids: &[String]) {
    if session_ids.is_empty() {
        return;
    }
    super::projection::forget_sessions(session_ids);
    super::turn_cache::forget_sessions(session_ids);
    super::group_hash::forget_sessions(session_ids);
    super::stamp_cache::forget_sessions(session_ids);
    super::forget_turn_of(session_ids);
    super::pose::forget_sessions(session_ids);
}

pub(super) fn rc_rows_bytes(chunk: &Rc<[RowSpec]>, seen_rc: &mut HashSet<usize>) -> usize {
    let ptr = Rc::as_ptr(chunk).cast::<()>() as usize;
    if !seen_rc.insert(ptr) {
        return 0;
    }
    chunk.iter().fold(
        chunk.len().saturating_mul(std::mem::size_of::<RowSpec>()),
        |acc, r| acc.saturating_add(row_spec_heap_bytes(r, seen_rc)),
    )
}

pub(super) fn rc_row_bytes(row: &Rc<RowSpec>, seen_rc: &mut HashSet<usize>) -> usize {
    let ptr = Rc::as_ptr(row) as usize;
    if !seen_rc.insert(ptr) {
        return 0;
    }
    std::mem::size_of::<RowSpec>().saturating_add(row_spec_heap_bytes(row, seen_rc))
}

pub(super) fn span_out_bytes(out: &SpanOut, seen_rc: &mut HashSet<usize>) -> usize {
    let chunks_vec = out.chunks.capacity().saturating_mul(std::mem::size_of::<Rc<[RowSpec]>>());
    let turns_vec = out.turns.capacity().saturating_mul(std::mem::size_of::<TurnMeta>());
    out.chunks
        .iter()
        .fold(chunks_vec.saturating_add(turns_vec), |acc, c| acc.saturating_add(rc_rows_bytes(c, seen_rc)))
}

pub(super) fn projection_bytes(p: &Rc<Projection>, seen_rc: &mut HashSet<usize>) -> usize {
    let ptr = Rc::as_ptr(p) as usize;
    if !seen_rc.insert(ptr) {
        return 0;
    }
    let mut total = std::mem::size_of::<Projection>()
        .saturating_add(p.spans.capacity().saturating_mul(std::mem::size_of::<Rc<[RowSpec]>>()))
        .saturating_add(p.starts.capacity().saturating_mul(std::mem::size_of::<usize>()))
        .saturating_add(p.seams.capacity().saturating_mul(std::mem::size_of::<(usize, Rc<RowSpec>)>()))
        .saturating_add(p.turns.capacity().saturating_mul(std::mem::size_of::<TurnMeta>()));
    for chunk in &p.spans {
        total = total.saturating_add(rc_rows_bytes(chunk, seen_rc));
    }
    for (_, row) in &p.seams {
        total = total.saturating_add(rc_row_bytes(row, seen_rc));
    }
    total
}

pub(super) fn session_bytes(s: &Session, seen_rc: &mut HashSet<usize>) -> usize {
    let mut total = s.global.revert.as_ref().map_or(0, String::capacity)
        .saturating_add(s.tail.queued.as_ref().map_or(0, String::capacity))
        .saturating_add(s.top.as_ref().map_or(0, String::capacity))
        .saturating_add(s.newest_shapes.capacity().saturating_mul(std::mem::size_of::<u64>()))
        .saturating_add(s.spans.capacity().saturating_mul(std::mem::size_of::<Kept>()))
        .saturating_add(span_out_bytes(&s.newest.1, seen_rc))
        .saturating_add(projection_bytes(&s.rows, seen_rc));
    for k in &s.spans {
        total = total.saturating_add(span_out_bytes(&k.out, seen_rc));
    }
    if let Fill::Climbing { spans, .. } = &s.fill {
        total = total.saturating_add(spans.capacity().saturating_mul(std::mem::size_of::<Kept>()));
        for k in spans {
            total = total.saturating_add(span_out_bytes(&k.out, seen_rc));
        }
    }
    total
}

pub(super) fn group_hash_entry_bytes(sc: &SessionCache) -> usize {
    sc.first_id.as_ref().map_or(0, String::capacity)
        .saturating_add(sc.last_id.as_ref().map_or(0, String::capacity))
        .saturating_add(sc.per_msg.capacity().saturating_mul(std::mem::size_of::<Option<u64>>()))
        .saturating_add(sc.per_msg_detail.capacity().saturating_mul(std::mem::size_of::<Option<u64>>()))
        .saturating_add(sc.part_detail.table_bytes())
        .saturating_add(sc.plans.bytes())
        .saturating_add(sc.ranges.capacity().saturating_mul(std::mem::size_of::<(usize, usize, bool)>() + std::mem::size_of::<u64>() + 1))
        .saturating_add(sc.detail_ranges.capacity().saturating_mul(std::mem::size_of::<(usize, usize)>() + std::mem::size_of::<u64>() + 1))
}

fn rc_locs_bytes(group: &Rc<[turns::Loc]>, seen_rc: &mut HashSet<usize>) -> usize {
    let ptr = Rc::as_ptr(group).cast::<()>() as usize;
    if !seen_rc.insert(ptr) {
        return 0;
    }
    group.len().saturating_mul(std::mem::size_of::<turns::Loc>())
}

fn row_spec_heap_bytes(r: &RowSpec, seen_rc: &mut HashSet<usize>) -> usize {
    let content = match &r.content {
        RowContent::Pending { id, .. } | RowContent::UserImages { id, .. } => id.capacity(),
        RowContent::PendingNotice(s, _, _) => s.len(),
        RowContent::Turn { detail, .. } => {
            let kind = match &detail.kind {
                TurnRowKind::Group { group, fold, .. } => {
                    let bytes = if seen_rc.insert(Rc::as_ptr(group) as usize) {
                        std::mem::size_of::<super::GroupLocs>() + std::mem::size_of_val(&group[..])
                    } else { 0 };
                    bytes.saturating_add(fold.as_deref().map_or(0, str::len))
                }
                TurnRowKind::Events { group }
                | TurnRowKind::Thought { group, .. }
                | TurnRowKind::Calls { group, .. } => rc_locs_bytes(group, seen_rc),
                TurnRowKind::Fallback { fold } => fold.as_deref().map_or(0, str::len),
                TurnRowKind::Subagent { .. } | TurnRowKind::Question { .. } | TurnRowKind::Secret { .. } => 0,
            };
            std::mem::size_of::<TurnRow>().saturating_add(kind)
        }
        RowContent::TurnTail { detail, .. } => {
            std::mem::size_of::<TurnTailDetail>().saturating_add(detail.run.len())
        }
        RowContent::ToolImages { tools, .. } => tools
            .iter()
            .fold(tools.len().saturating_mul(std::mem::size_of::<String>()), |a, s| a.saturating_add(s.capacity())),
        RowContent::TurnDiff { from, detail } => from
            .len()
            .saturating_add(std::mem::size_of::<TurnDiffDetail>())
            .saturating_add(detail.files.len().saturating_mul(std::mem::size_of::<String>()))
            .saturating_add(detail.files.iter().fold(0usize, |a, s| a.saturating_add(s.capacity()))),
        RowContent::Gap { .. }
        | RowContent::User { .. }
        | RowContent::PendingFooter
        | RowContent::Notice { .. }
        | RowContent::Error { .. }
        | RowContent::Compaction { .. }
        | RowContent::CompactionQueued(_)
        | RowContent::TurnDivider(_)
        | RowContent::TurnText { .. }
        | RowContent::TurnFooter { .. } => 0,
    };
    r.key.capacity().saturating_add(content)
}
