//! Linear-time session deletion helpers: deduplicates server-reported deleted IDs, collects
//! descendant sessions in BFS order without per-node allocations, and maintains `session_states`
//! parent-count snapshots across `missing_on_server` updates.

use std::collections::{HashMap, HashSet};

use opencode_kit::servers::ServerKey;
use rune::Tracked;

use crate::{App, Route};

const INDEX_THRESHOLD: usize = 8;

pub(super) fn deleted_ids(s: &App, server: &ServerKey, id: &str, deleted: &[String]) -> (Vec<String>, bool) {
    let mut ids = Vec::with_capacity(deleted.len().max(1));
    ids.push(id.to_owned());
    let mut seen: Option<HashSet<&str>> = None;
    for (idx, del) in deleted.iter().enumerate() {
        let is_new = match &mut seen {
            Some(set) => set.insert(del.as_str()),
            None if ids.len() > INDEX_THRESHOLD => {
                let mut set = HashSet::with_capacity(deleted.len().saturating_add(1));
                set.insert(id);
                set.extend(deleted[..idx].iter().map(String::as_str));
                let inserted = set.insert(del.as_str());
                seen = Some(set);
                inserted
            }
            None => !ids.contains(del),
        };
        if is_new {
            ids.push(del.clone());
        }
    }
    Tracked::untracked(&s.services.session_states).extend_descendants(server.as_str(), &mut ids);
    let mut open_deleted = false;
    if let Route::Session { id: open, server: on } = &*s.route && on == server {
        let chain: Vec<&str> = s.ancestors(open).collect();
        let open_root = crate::launch::saved::page_tab::root_of(s, open);
        let extra: Vec<&str> = {
            let existing: Option<HashSet<&str>> = (ids.len() > INDEX_THRESHOLD)
                .then(|| ids.iter().map(String::as_str).collect());
            let has = |cand: &str| match &existing {
                Some(set) => set.contains(cand),
                None => ids.iter().any(|d| d == cand),
            };
            let below = if has(open_root) {
                open_deleted = true;
                &chain[..]
            } else if let Some(hit) = chain.iter().rposition(|&a| has(a)) {
                open_deleted = true;
                &chain[..hit]
            } else {
                &[][..]
            };
            let mut missing = Vec::new();
            for &anc in below.iter().rev() {
                if !has(anc) && !missing.contains(&anc) {
                    missing.push(anc);
                }
            }
            missing
        };
        if !extra.is_empty() {
            ids.extend(extra.into_iter().map(str::to_owned));
            Tracked::untracked(&s.services.session_states).extend_descendants(server.as_str(), &mut ids);
        }
    }
    (ids, open_deleted)
}

pub(super) fn has_state_hit(
    states: &crate::session_state::States,
    server: &str,
    counts: Option<&HashMap<&str, usize>>,
    id: &str,
) -> bool {
    match counts {
        Some(map) => states.get(server, id).is_some() || map.contains_key(id),
        None => states.has_or_is_parent(server, id),
    }
}

pub(super) fn update_parent_counts<'a>(
    counts: &mut HashMap<&'a str, usize>,
    prev: Option<&'a str>,
    next: Option<&'a str>,
) {
    if prev == next {
        return;
    }
    if let Some(old) = prev {
        let remove = match counts.get_mut(old) {
            Some(n) if *n > 1 => {
                *n -= 1;
                false
            }
            Some(_) => true,
            None => false,
        };
        if remove {
            counts.remove(old);
        }
    }
    if let Some(new) = next {
        *counts.entry(new).or_insert(0) += 1;
    }
}

impl App {
    /// Removes `sid` and any descendant subagents from the server's shared session data when
    /// `session.deleted` arrives over SSE. Returns `(removed_any, deleted_ids, surviving_parent)`
    /// where `deleted_ids` always begins with `sid` plus any descendants found in `self.sessions`,
    /// and `surviving_parent` is the first surviving ancestor of `sid` snapshotted before removal.
    pub(in super::super) fn apply_deleted(&mut self, sid: &str) -> (bool, Vec<String>, Option<String>) {
        let mut gone = vec![sid.to_owned()];
        let mut any_in_sessions = false;
        let sessions_len = {
            let sessions = Tracked::untracked(&self.sessions);
            if sessions.len() <= INDEX_THRESHOLD {
                let mut at = 0;
                while at < gone.len() {
                    let cur = gone[at].as_str();
                    let mut found = [0usize; INDEX_THRESHOLD];
                    let mut found_len = 0;
                    for (idx, s) in sessions.iter().enumerate() {
                        let row_id = s.id.as_str();
                        if row_id == cur {
                            any_in_sessions = true;
                        } else if s.parent.as_deref() == Some(cur) && !gone.iter().any(|g| g == row_id) {
                            found[found_len] = idx;
                            found_len += 1;
                        }
                    }
                    for &idx in &found[..found_len] {
                        let child_id = sessions[idx].id.as_str();
                        if !gone.iter().any(|g| g == child_id) {
                            gone.push(child_id.to_owned());
                        }
                    }
                    at += 1;
                }
            } else {
                let mut order: Vec<usize> = Vec::new();
                for (idx, s) in sessions.iter().enumerate() {
                    if s.id.as_str() == sid {
                        any_in_sessions = true;
                    } else if s.parent.as_deref() == Some(sid) {
                        order.push(idx);
                    }
                }
                if !order.is_empty() {
                    let mut by_parent: HashMap<&str, Vec<usize>> = HashMap::new();
                    for (idx, s) in sessions.iter().enumerate() {
                        if let Some(parent) = s.parent.as_deref() && parent != sid {
                            by_parent.entry(parent).or_default().push(idx);
                        }
                    }
                    let mut seen: HashSet<&str> = HashSet::with_capacity(order.len().saturating_add(1));
                    seen.insert(sid);
                    order.retain(|&idx| seen.insert(sessions[idx].id.as_str()));
                    let mut at = 0;
                    while at < order.len() {
                        let cur = sessions[order[at]].id.as_str();
                        if let Some(children) = by_parent.get(cur) {
                            for &idx in children {
                                if seen.insert(sessions[idx].id.as_str()) {
                                    order.push(idx);
                                }
                            }
                        }
                        at += 1;
                    }
                    any_in_sessions = true;
                    gone.reserve(order.len());
                    for idx in order {
                        gone.push(sessions[idx].id.to_string());
                    }
                }
            }
            sessions.len()
        };
        let (surviving_parent, mut removed) = {
            let gone_set: Option<HashSet<&str>> = (gone.len() > INDEX_THRESHOLD && sessions_len > INDEX_THRESHOLD)
                .then(|| gone.iter().map(String::as_str).collect());
            let is_gone = |cand: &str| match &gone_set {
                Some(set) => set.contains(cand),
                None => gone.iter().any(|g| g == cand),
            };
            let surviving_parent = self
                .ancestors(sid)
                .skip(1)
                .find(|anc| {
                    !is_gone(anc)
                        && (self.session_untracked(anc).is_some()
                            || !crate::session_state::is_missing(self, anc))
                })
                .map(str::to_owned);
            let removed = if any_in_sessions {
                let before = Tracked::untracked(&self.sessions).len();
                self.sessions.retain(|s| !is_gone(s.id.as_str()));
                Tracked::untracked(&self.sessions).len() != before
            } else {
                false
            };
            (surviving_parent, removed)
        };
        for id in &gone {
            if Tracked::untracked(&self.running).contains(id) { removed |= self.running.remove(id); }
            if Tracked::untracked(&self.inboxes).contains_key(id) { removed |= self.inboxes.remove(id).is_some(); }
        }
        (removed, gone, surviving_parent)
    }
}
