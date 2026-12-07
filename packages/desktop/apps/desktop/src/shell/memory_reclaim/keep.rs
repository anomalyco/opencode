//! Per-server liveness predicate and candidate-collection helpers for `memory_reclaim`.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::Tracked;

use crate::{App, Route, files, windows};

/// Borrowed per-server liveness predicate that avoids rebuilding `Catalog` or cloning
/// unreferenced subagent session IDs during periodic 30 s sweeps.
pub(super) struct ServerKeep<'a> {
    shown: HashSet<&'a str>,
    starts: &'a crate::new_session::Starts,
    sessions_tracked: &'a Tracked<Vec<SessionInfo>>,
    sessions: &'a [SessionInfo],
    catalog: Option<&'a crate::session_catalog::Catalog>,
    parents: OnceCell<HashMap<&'a str, Option<&'a str>>>,
}

impl<'a> ServerKeep<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        srv: &ServerKey, tabs: &'a [crate::tabs::Tab], route: &'a Route,
        opening: Option<&'a crate::session_pages::Opening>, running: &'a HashSet<String>,
        other_shown: &'a [String], starts: &'a crate::new_session::Starts,
        sessions_tracked: &'a Tracked<Vec<SessionInfo>>, catalog: Option<&'a crate::session_catalog::Catalog>,
    ) -> Self {
        let route_id = match route { Route::Session { server, id } if server == srv => Some(id.as_str()), _ => None };
        let open_id = opening.and_then(|o| match &o.from { Route::Session { server, id } if server == srv => Some(id.as_str()), _ => None });
        let shown = tabs.iter().filter(|t| !t.is_draft() && t.server == *srv).map(|t| t.id.as_str())
            .chain(route_id).chain(open_id)
            .chain(running.iter().map(String::as_str))
            .chain(other_shown.iter().map(String::as_str))
            .collect();
        Self { shown, starts, sessions_tracked, sessions: Tracked::untracked(sessions_tracked), catalog, parents: OnceCell::new() }
    }

    fn parent_of(&self, id: &str) -> Option<&'a str> {
        if self.sessions.len() < crate::session_catalog::THRESHOLD {
            return self.sessions.iter().find(|s| s.id == id)?.parent.as_deref();
        }
        if let Some(hit) = self.catalog.and_then(|c| c.lookup_cached_index(self.sessions_tracked, id)) {
            return hit.and_then(|i| self.sessions[i].parent.as_deref());
        }
        let map = self.parents.get_or_init(|| {
            let mut m = HashMap::with_capacity(self.sessions.len());
            for s in self.sessions { m.entry(s.id.as_str()).or_insert(s.parent.as_deref()); }
            m
        });
        map.get(id).copied().flatten()
    }

    fn has_shown_ancestor<'s>(&self, mut cur: &'s str, max_steps: usize) -> bool where 'a: 's {
        for _ in 0..max_steps {
            if self.shown.contains(cur) { return true; }
            let Some(parent) = self.parent_of(cur) else { return false };
            cur = parent;
        }
        false
    }

    pub(super) fn is_kept(&self, id: &str) -> bool {
        self.starts.has(id) || (!self.shown.is_empty() && self.has_shown_ancestor(id, 33))
    }

    fn is_session_kept(&self, sess: &SessionInfo) -> bool {
        self.starts.has(&sess.id) || (!self.shown.is_empty() && (
            self.shown.contains(sess.id.as_str())
                || sess.parent.as_deref().is_some_and(|p| self.has_shown_ancestor(p, 32))
        ))
    }

    pub(super) fn extend_all(&self, kept_ids: &mut HashSet<String>, mut keep_dirs: Option<&mut HashSet<String>>) {
        if self.shown.is_empty() && self.starts.is_empty() { return; }
        for &id in &self.shown {
            if !kept_ids.contains(id) { kept_ids.insert(id.to_owned()); }
        }
        let mut seen_raw_dirs: HashSet<&str> = HashSet::new();
        for sess in self.sessions {
            if !self.is_session_kept(sess) { continue; }
            if !kept_ids.contains(sess.id.as_str()) { kept_ids.insert(sess.id.clone()); }
            if let Some(dirs) = keep_dirs.as_deref_mut() && seen_raw_dirs.insert(sess.directory.as_str()) {
                let d = crate::review::dir_key(&sess.directory);
                if !d.is_empty() { dirs.insert(d); }
            }
        }
    }
}

pub(super) fn collect_active_candidates(s: &App) -> HashSet<String> {
    let mut out = HashSet::new();
    if let Some(r) = s.kernel.slots.try_untracked(&crate::review::REVIEW) { out.extend(r.sessions.keys().cloned()); }
    if let Some(f) = s.kernel.slots.try_untracked(&files::FILES) {
        for id in f.sessions.keys() { if !out.contains(id) { out.insert(id.clone()); } }
    }
    crate::plugin_host::PluginHostFeature::collect_cache_session_ids(s, &mut out);
    out
}

pub(super) fn collect_all_kept(s: &mut App, keys: &[ServerKey], need_dirs: bool) -> (HashSet<String>, HashSet<String>) {
    let (mut kept_ids, mut keep_dirs) = (HashSet::new(), HashSet::new());
    for key in keys {
        let _ = crate::servers::runtime::with_server_no_snap(s, key, |s| {
            let srv = crate::servers::runtime::active(s).clone();
            let other = windows::other_windows_shown(&Tracked::untracked(&s.window).id, &srv);
            let keep = ServerKeep::new(
                &srv, Tracked::untracked(&s.tabs), Tracked::untracked(&s.route),
                Tracked::untracked(&s.opening).as_ref(), Tracked::untracked(&s.running), &other,
                Tracked::untracked(&s.queue.starts), &s.sessions,
                s.kernel.slots.try_untracked(&crate::session_catalog::CATALOG),
            );
            keep.extend_all(&mut kept_ids, need_dirs.then_some(&mut keep_dirs));
        });
    }
    (kept_ids, keep_dirs)
}

pub(super) fn stale_slot_keys(s: &App, kept: &HashSet<String>) -> (Vec<String>, Vec<String>) {
    let review_gone = s.kernel.slots.try_untracked(&crate::review::REVIEW)
        .map_or_else(Vec::new, |r| r.sessions.keys().filter(|id| !kept.contains(*id)).cloned().collect());
    let files_gone = s.kernel.slots.try_untracked(&files::FILES)
        .map_or_else(Vec::new, |f| f.sessions.keys().filter(|id| !kept.contains(*id)).cloned().collect());
    (review_gone, files_gone)
}
