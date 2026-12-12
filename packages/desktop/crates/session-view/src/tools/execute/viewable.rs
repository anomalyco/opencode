//! Index the execute calls whose code can be viewed in a session.

use std::cell::RefCell;

use opencode_kit::model::ToolStatus;

use crate::TimelineHost;
use crate::tools::details::assistant_parts;

/// Sessions whose viewable `execute` call-id index stays warm (matches `projection::KEPT` on
/// native desktop).
#[cfg(not(target_arch = "wasm32"))]
const VIEWABLE_KEPT: usize = 32;
#[cfg(target_arch = "wasm32")]
const VIEWABLE_KEPT: usize = 4;
/// `(source, session)`, transcript version, and the viewable `execute` call ids: frozen
/// `Box<str>` ids in an `FxHashSet` (call ids come from the app's own server).
type ViewableEntry = ((u64, String), u64, rustc_hash::FxHashSet<Box<str>>);

thread_local! {
    static VIEWABLE: RefCell<Vec<ViewableEntry>> = const { RefCell::new(Vec::new()) };
    static VIEWABLE_REST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn is_viewable_execute(part: &opencode_kit::model::Part) -> Option<&str> {
    match part {
        opencode_kit::model::Part::Tool(t)
            if t.name == "execute" && t.status != ToolStatus::Pending && t.payload.summary().input.has_code =>
        {
            Some(&t.id)
        }
        _ => None,
    }
}

pub(in crate::tools) fn viewable_rest_trim(keep_sessions: Option<&[&str]>) {
    VIEWABLE.with(|cell| {
        let Ok(mut c) = cell.try_borrow_mut() else { return };
        match keep_sessions {
            Some([]) => c.clear(),
            Some(ids) => {
                c.retain_mut(|((_, sid), _, set)| {
                    let keep = ids.contains(&sid.as_str());
                    if keep && set.capacity() > set.len().max(16).saturating_mul(2) {
                        set.shrink_to(set.len());
                    }
                    keep
                });
            }
            None => {
                if c.len() > VIEWABLE_KEPT {
                    let drop_n = c.len() - VIEWABLE_KEPT;
                    c.drain(..drop_n);
                }
            }
        }
        c.shrink_to_fit();
    });
}

pub(in crate::tools) fn forget_viewable_sessions(ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    VIEWABLE.with(|cell| {
        let Ok(mut c) = cell.try_borrow_mut() else { return };
        let before = c.len();
        c.retain(|((_, sid), _, _)| !ids.iter().any(|id| id == sid));
        if c.len() < before {
            c.shrink_to_fit();
        }
    });
}

pub(in crate::tools) fn viewable_cache_bytes() -> usize {
    VIEWABLE.with(|cell| {
        cell.try_borrow().map_or(0, |v| {
            v.iter().fold(v.capacity().saturating_mul(std::mem::size_of::<ViewableEntry>()), |acc, ((_, sid), _, set)| {
                let set_bytes = set
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Box<str>>() + 1)
                    .saturating_add(set.iter().fold(0usize, |a, s| a.saturating_add(s.len())));
                acc.saturating_add(sid.capacity()).saturating_add(set_bytes)
            })
        })
    })
}

/// Whether parent `execute` call `id` has finished streaming non-empty code (`canViewExecuteCode`,
/// `packages/session-ui/src/timeline-next/tools/script.tsx:52-56`, `opencode#67515`).
/// Indexed once per `(source_id, session, transcript_version)` so groups with dozens of flattened
/// Code Mode calls pay `O(1)` per lookup instead of `O(calls × messages)`.
pub(in crate::tools) fn can_view_code<S: TimelineHost>(s: &S, session: &str, id: &str) -> bool {
    const KEPT: usize = VIEWABLE_KEPT;
    VIEWABLE_REST.with(|d| {
        if !d.get() {
            d.set(true);
            rune::register_thread_rest_hook(|| viewable_rest_trim(None));
        }
    });
    let source = s.transcript_source_id();
    let Some(ver) = s.transcript_version(session).filter(|_| source != 0) else {
        return s.with_transcript(session, |t| assistant_parts(t).any(|p| is_viewable_execute(p) == Some(id))).unwrap_or(false);
    };
    if let Some(hit) = VIEWABLE.with_borrow_mut(|cache| {
        let pos = cache.iter().position(|((src, sid), _, _)| *src == source && sid == session)?;
        if cache[pos].1 == ver {
            let hit = cache[pos].2.contains(id);
            // Most recent last: one in-place rotation instead of a `remove` + `push` pair.
            cache[pos..].rotate_left(1);
            return Some(hit);
        }
        cache.remove(pos);
        None
    }) {
        return hit;
    }
    let Some(ids) = s.with_transcript(session, |t| {
        assistant_parts(t).filter_map(is_viewable_execute).map(Box::<str>::from).collect::<rustc_hash::FxHashSet<_>>()
    }) else {
        return false;
    };
    let hit = ids.contains(id);
    VIEWABLE.with_borrow_mut(|cache| {
        cache.retain(|((src, sid), _, _)| !(*src == source && sid == session));
        if cache.len() >= KEPT {
            cache.remove(0);
        }
        cache.push(((source, session.to_owned()), ver, ids));
    });
    hit
}
