//! Per-pass project resolution for rows, and the inbox state's heap accounting.

#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;
#[cfg(feature = "perf-monitor")]
use std::sync::Arc;

use opencode_kit::model::{Project, SessionInfo};
#[cfg(feature = "perf-monitor")]
use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;

#[cfg(feature = "perf-monitor")]
use super::model::{Archive, SidebarInboxState};
use crate::App;

/// Per-pass memoized project lookup by `(session.project, session.directory)` so multi-hundred-row
/// Inbox scans avoid repeated O(|projects|) `project_for_session` walks.
pub(super) struct ProjectResolver<'a> {
    by_id: FxHashMap<&'a str, &'a Project>,
    by_key: FxHashMap<(&'a str, &'a str), Option<&'a Project>>,
}

impl<'a> ProjectResolver<'a> {
    pub(super) fn new(s: &'a App) -> Self {
        let mut by_id = FxHashMap::with_capacity_and_hasher(s.projects.len(), Default::default());
        for p in &*s.projects {
            by_id.entry(p.id.as_str()).or_insert(p);
        }
        Self { by_id, by_key: FxHashMap::default() }
    }

    pub(super) fn resolve(&mut self, s: &'a App, info: &'a SessionInfo) -> Option<&'a Project> {
        let dir = opencode_kit::path::trim(info.directory.trim());
        if !dir.is_empty()
            && !info.project.is_empty()
            && info.project != "global"
            && let Some(&p) = self.by_id.get(info.project.as_str())
            && opencode_kit::path::same(opencode_kit::path::trim(&p.directory), dir)
        {
            return Some(p);
        }
        *self.by_key.entry((info.project.as_str(), info.directory.as_str())).or_insert_with(|| s.project_for_session(info))
    }
}

/// Approximate heap bytes owned by one [`Project`]'s string and icon buffers
/// (deduplicating shared `ProjectIcon` `Arc<str>` buffers via `seen_bytes`).
#[cfg(feature = "perf-monitor")]
pub(crate) fn project_heap_bytes(p: &Project, seen_bytes: &mut HashSet<usize>) -> usize {
    p.id.capacity()
        .saturating_add(p.name.capacity())
        .saturating_add(p.directory.capacity())
        .saturating_add(p.icon.url.heap_bytes(seen_bytes))
        .saturating_add(p.icon.override_url.heap_bytes(seen_bytes))
        .saturating_add(p.icon.color.heap_bytes(seen_bytes))
}

#[cfg(feature = "perf-monitor")]
fn server_key_bytes(k: &ServerKey, seen_bytes: &mut HashSet<usize>) -> usize {
    if seen_bytes.insert(Arc::as_ptr(&k.0).cast::<()>().addr()) { k.0.len() } else { 0 }
}

#[cfg(feature = "perf-monitor")]
impl SidebarInboxState {
    /// Approximate heap bytes retained by archived session pages and live request timestamps
    /// (deduplicating shared `ServerKey` and interned session strings via `seen_bytes`).
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>, session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize) -> usize {
        // A map's or vector's slots: `cap` entries of `each` bytes.
        let slots = |cap: usize, each: usize| cap.saturating_mul(each);
        let mut total = slots(self.archives.capacity(), size_of::<ServerKey>() + size_of::<Archive>() + 1);
        for (srv, archive) in &self.archives {
            total = total.saturating_add(server_key_bytes(srv, seen_bytes));
            total = total.saturating_add(slots(archive.list.capacity(), size_of::<SessionInfo>()));
            for s in &archive.list {
                total = total.saturating_add(session_bytes(s, seen_bytes));
            }
        }
        total = total.saturating_add(slots(self.asked.capacity(), size_of::<String>() + size_of::<i64>() + 1));
        self.asked.keys().fold(total, |a, k| a.saturating_add(k.capacity()))
    }
}
