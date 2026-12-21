//! Directory listing requests and reconciliation of their results across bound sessions.

use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use opencode_search::path_index::{direct_dir_children, remove_dir_subtree};
use rune::Tx;
use rune::time::Instant;

use super::{DirBinding, DirKey, PackedPaths, mutate_shared_sets, pack_or_empty};
use crate::tree_machine::{RevealEvent, TreeReveal, ancestors};
use crate::{
    DirBatch, FilesHost, FilesPane, SessionFiles, TreeLoad, TreeLoadEffect, TreeLoadEvent,
    TreeRefresh, TreeRefreshEffect, TreeRefreshEvent,
};

fn parent_of(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn merge_ok_batches(
    known_files: &mut Arc<PackedPaths>,
    known_dirs: &mut Arc<BTreeSet<String>>,
    listed_dirs: &mut BTreeSet<String>,
    ok_batches: Vec<(String, Vec<(String, bool)>)>,
    record_listed: bool,
) -> (bool, bool, Vec<String>) {
    let (mut d_chg, mut f_chg, mut removed) = (false, false, Vec::new());
    for (rel_dir, entries) in ok_batches {
        if record_listed {
            listed_dirs.insert(rel_dir.clone());
        }
        let (dc, fc, rem) = merge_into_sets(known_files, known_dirs, listed_dirs, &rel_dir, entries);
        d_chg |= dc;
        f_chg |= fc;
        removed.extend(rem);
    }
    (d_chg, f_chg, removed)
}

/// Merges one successfully listed directory's direct children into `(files, dirs, listed)`,
/// rebuilding `known_files` / mutating `known_dirs` only when their entries actually differ.
/// Compares direct children in ascending UTF-8 order by seeking past nested subtrees rather than
/// scanning the full catalog. Returns `(dirs_changed, files_changed, removed_dirs)`.
fn merge_into_sets(
    known_files: &mut Arc<PackedPaths>,
    known_dirs: &mut Arc<BTreeSet<String>>,
    listed_dirs_set: &mut BTreeSet<String>,
    rel_dir: &str,
    entries: Vec<(String, bool)>,
) -> (bool, bool, Vec<String>) {
    let mut listed_files: BTreeSet<&str> = BTreeSet::new();
    let mut listed_dirs: BTreeSet<&str> = BTreeSet::new();
    for (path, is_dir) in &entries {
        if *is_dir {
            listed_dirs.insert(path.as_str());
        } else {
            listed_files.insert(path.as_str());
        }
    }
    let files_diff = known_files.direct_children(rel_dir).ne(listed_files.iter().copied());
    let dirs_diff = direct_dir_children(known_dirs, rel_dir).ne(listed_dirs.iter().copied());
    if !files_diff && !dirs_diff {
        return (false, false, Vec::new());
    }
    let mut removed_dirs = Vec::new();
    let mut dirs_changed = false;
    if dirs_diff {
        let dirs_mut = Arc::make_mut(known_dirs);
        removed_dirs.extend(
            direct_dir_children(dirs_mut, rel_dir)
                .filter(|d| !listed_dirs.contains(d))
                .map(str::to_owned),
        );
        for dead in &removed_dirs {
            dirs_changed |= remove_dir_subtree(dirs_mut, dead);
            remove_dir_subtree(listed_dirs_set, dead);
        }
        for path in &listed_dirs {
            if !dirs_mut.contains(*path) {
                dirs_changed |= dirs_mut.insert((*path).to_owned());
            }
        }
    }
    let mut files_changed = false;
    if files_diff || !removed_dirs.is_empty() {
        let dead_prefixes: Vec<String> = removed_dirs.iter().map(|d| format!("{d}/")).collect();
        if files_diff || dead_prefixes.iter().any(|p| known_files.has_prefix(p)) {
            let keep = |f: &str| {
                (parent_of(f) != rel_dir || listed_files.contains(f))
                    && !dead_prefixes.iter().any(|p| f.starts_with(p))
            };
            if let Some(next) = known_files.merge_sorted(keep, listed_files.iter().copied()) {
                *known_files = pack_or_empty(next);
                files_changed = true;
            }
        }
    }
    (dirs_changed, files_changed, removed_dirs)
}

fn prune_removed_from_session(ws: &mut SessionFiles, removed_dirs: &[String]) -> bool {
    let mut expanded_changed = false;
    for dead in removed_dirs {
        remove_dir_subtree(&mut ws.listed_dirs, dead);
        expanded_changed |= remove_dir_subtree(&mut ws.expanded_dirs, dead);
    }
    expanded_changed
}

/// Binds `session_id` to `(server_base, directory)`, hydrating immediately from any sibling tab's
/// ready [`super::SharedDir`] or stepping `tree_load` and returning the fresh batch generation to spawn.
pub(crate) fn prepare_root_load(
    pane: &mut FilesPane,
    session_id: &str,
    server_base: &str,
    directory: &str,
    event: TreeLoadEvent,
) -> Option<u64> {
    let dir_key = DirKey::live(server_base, directory);
    if pane.bind_session_dir(session_id, dir_key) {
        let ws = pane.sessions.entry(session_id.to_owned()).or_default();
        if !ws.tree_load.is_ready() {
            ws.tree_load.step(TreeLoadEvent::Loaded);
            ws.rebuild_tree();
        }
        return None;
    }
    let ws = pane.sessions.entry(session_id.to_owned()).or_default();
    let effective = match event {
        TreeLoadEvent::Poll(now) if ws.tree_load.is_idle() => TreeLoadEvent::RequestLive(now),
        other => other,
    };
    if ws.tree_load.step(effective) == TreeLoadEffect::FetchRoot {
        ws.tree_load_gen = ws.tree_load_gen.wrapping_add(1).max(1);
        Some(ws.tree_load_gen)
    } else {
        None
    }
}

/// Applies a completed [`DirBatch`] onto its session and mirrors the single shared catalog and
/// [`super::PathIndex`] across every other open tab bound to the same `(server, directory)`.
pub(crate) fn apply_dir_batch(host: &mut dyn FilesHost, batch: DirBatch, tx: &mut Tx) -> bool {
    let has_root = batch.results.iter().any(|(rel, _)| rel.is_empty());
    // Reject obsolete replies if the session switched servers or workspace directory in flight,
    // releasing any matching in-flight load/refresh slot so the tree can never stick on Loading.
    if let Some(ref batch_key) = batch.dir_key {
        let current_key = host
            .session_live_dir_key(&batch.session_id)
            .filter(|(base, dir)| !base.is_empty() && !dir.is_empty())
            .map(|(base, dir)| DirKey::live(&base, &dir));
        if current_key.as_ref() != Some(batch_key) {
            let (rel_load, rel_ref) = host.files().sessions.get(&batch.session_id).map_or((false, false), |ws| (
                !batch.is_refresh && has_root && batch.generation != 0
                    && batch.generation == ws.tree_load_gen && matches!(ws.tree_load, TreeLoad::Loading { .. }),
                batch.is_refresh && batch.generation != 0 && batch.generation == ws.tree_refresh_gen
                    && matches!(ws.tree_refresh, TreeRefresh::Running { .. } | TreeRefresh::RunningStale { .. }),
            ));
            if let Some(ws) = (rel_load || rel_ref).then(|| host.files_mut().sessions.get_mut(&batch.session_id)).flatten() {
                if rel_load { ws.tree_load.step(TreeLoadEvent::CancelLoading); }
                if rel_ref { ws.tree_refresh.step(TreeRefreshEvent::Cancel); }
            }
            if rel_load && current_key.is_some()
                && host.session_directory(&batch.session_id).is_some_and(|d| !d.is_empty())
                && host.files_tree_shown_for(&batch.session_id)
            {
                crate::ops::ensure_workspace_files(host, &batch.session_id);
                if host.files().sessions.get(&batch.session_id).is_some_and(|w| w.tree_load.is_ready()) {
                    tx.instant();
                    return true;
                }
            }
            return false;
        }
    }
    let now = Instant::now();
    let has_failed_root = batch
        .results
        .iter()
        .any(|(rel, entries)| rel.is_empty() && entries.is_none());
    let tree_shown = host.files_tree_shown_for(&batch.session_id);
    let tree_visible = has_failed_root && tree_shown;
    let pane = host.files_mut();
    if !pane.sessions.contains_key(&batch.session_id) {
        return false;
    }
    if let Some(key) = batch.dir_key {
        pane.bind_session_dir(&batch.session_id, key);
    }
    let waker = pane.waker.clone();
    let shared_rc = pane
        .sessions
        .get(&batch.session_id)
        .and_then(|ws| ws.dir_binding.shared_rc());

    let mut root_succeeded = false;
    let mut root_failed = false;
    let mut failed_dirs = Vec::new();
    let mut succeeded_dirs: Vec<String> = Vec::new();
    let mut ok_batches: Vec<(String, Vec<(String, bool)>)> = Vec::new();
    for (rel_dir, maybe_entries) in batch.results {
        match maybe_entries {
            None => {
                if rel_dir.is_empty() {
                    root_failed = true;
                } else {
                    failed_dirs.push(rel_dir);
                }
            }
            Some(entries) => {
                if rel_dir.is_empty() {
                    root_succeeded = true;
                }
                succeeded_dirs.push(rel_dir.clone());
                ok_batches.push((rel_dir, entries));
            }
        }
    }

    let (siblings, dirs_changed, files_changed, all_removed) = if ok_batches.is_empty() {
        (vec![batch.session_id.clone()], false, false, Vec::new())
    } else if let Some(rc) = shared_rc {
        let union_expanded: HashSet<String> = if batch.is_refresh && root_succeeded {
            pane.sessions
                .values()
                .filter(|ws| matches!(&ws.dir_binding, DirBinding::Shared(d) if Rc::ptr_eq(d, &rc)))
                .flat_map(|ws| ws.expanded_dirs.iter().cloned())
                .collect()
        } else {
            HashSet::new()
        };
        let (siblings, (d_chg, f_chg, removed)) = mutate_shared_sets(pane, &rc, |d| {
            let out = merge_ok_batches(&mut d.known_files, &mut d.known_dirs, &mut d.listed_dirs, ok_batches, true);
            if batch.is_refresh && root_succeeded {
                d.listed_dirs.retain(|dir| dir.is_empty() || union_expanded.contains(dir));
            }
            if out.1 {
                d.reindex(waker.as_ref());
            }
            out
        });
        (siblings, d_chg, f_chg, removed)
    } else {
        let Some(ws) = pane.sessions.get_mut(&batch.session_id) else { return false };
        let (d_chg, f_chg, removed) = merge_ok_batches(&mut ws.known_files, &mut ws.known_dirs, &mut ws.listed_dirs, ok_batches, false);
        if f_chg {
            ws.reindex(waker.as_ref());
        }
        (vec![batch.session_id.clone()], d_chg, f_chg, removed)
    };

    let mut wake_delay = None;
    let origin_clean_refresh = if batch.is_refresh {
        if let Some(ws) = pane.sessions.get_mut(&batch.session_id)
            && batch.generation != 0
            && batch.generation == ws.tree_refresh_gen
        {
            match ws.tree_refresh.step(TreeRefreshEvent::Finished(now)) {
                TreeRefreshEffect::WakeAfter(d) => {
                    if tree_shown {
                        wake_delay = Some(d);
                    } else {
                        ws.tree_refresh.step(TreeRefreshEvent::MarkStale);
                    }
                    false
                }
                _ => root_succeeded,
            }
        } else {
            false
        }
    } else {
        false
    };

    let mut any_tree_changed = false;
    let mut any_became_failed = false;
    let succeeded_set: HashSet<&str> = succeeded_dirs.iter().map(String::as_str).collect();
    for sid in siblings {
        let is_origin = sid == batch.session_id;
        let Some(ws) = pane.sessions.get_mut(&sid) else {
            continue;
        };
        let mut newly_listed = false;
        for rel in &succeeded_dirs {
            newly_listed |= ws.listed_dirs.insert(rel.clone());
        }
        let expanded_changed = prune_removed_from_session(ws, &all_removed);
        let mut became_ready = false;
        if root_succeeded && !ws.tree_load.is_ready() {
            ws.tree_load.step(TreeLoadEvent::Loaded);
            became_ready = true;
        }
        if is_origin
            && !batch.is_refresh
            && root_failed
            && batch.generation != 0
            && batch.generation == ws.tree_load_gen
            && !ws.tree_load.is_ready()
        {
            let was_failed = ws.tree_load.is_failed();
            let event = if batch.missing_location { TreeLoadEvent::MissingLocation } else { TreeLoadEvent::Failed(now) };
            if let TreeLoadEffect::WakeAfter(d) = ws.tree_load.step(event)
                && tree_visible
            {
                wake_delay = Some(wake_delay.map_or(d, |cur| cur.min(d)));
            }
            any_became_failed |= !was_failed && ws.tree_load.is_failed();
        }
        if batch.is_refresh && root_succeeded {
            ws.listed_dirs.retain(|d| d.is_empty() || ws.expanded_dirs.contains(d));
        }
        if !is_origin
            && origin_clean_refresh
            && ws.expanded_dirs.iter().all(|e| succeeded_set.contains(e.as_str()))
        {
            // Sibling tab's entire visible tree was just refreshed cleanly (no trailing stale
            // refresh pending on origin): reset `Stale` to `Cooldown` to skip redundant rescans.
            ws.tree_refresh.step(TreeRefreshEvent::Synced(now));
        }
        let rebuild = became_ready
            || (ws.tree_load.is_ready()
                && (dirs_changed || files_changed || expanded_changed || (is_origin && newly_listed)));
        if rebuild {
            ws.rebuild_tree();
            any_tree_changed = true;
        }
        // Only a listing of the relevant parent can establish that a path is
        // missing. This also covers empty listings that didn't change the tree.
        if let Some(path) = ws.reveal.path() {
            let missing = ancestors(path).any(|child| {
                let parent = parent_of(child);
                if is_origin && failed_dirs.iter().any(|d| d == parent) { return true; }
                if !succeeded_set.contains(parent) { return false; }
                if child == path && !matches!(ws.reveal, TreeReveal::Directory(_)) {
                    return !ws.known_files.contains(child);
                }
                !ws.known_dirs.contains(child)
            });
            if missing {
                ws.reveal.step(RevealEvent::Cancel);
            }
        }
    }
    if let Some(d) = wake_delay {
        tx.wake_after(d);
    }
    if any_tree_changed || any_became_failed {
        tx.instant();
        return true;
    }
    false
}

/// Clears stale negative `/api/fs/list` cache entries on `location.shutdown` and `session.moved`.
/// On `session.moved`, triggers a single bounded recovery load/refresh when the moved session is
/// the currently visible Files tree in `Failed` or stale same-directory state; on shutdown, marks
/// matching trees stale (or resets off-screen failed loads) without issuing eager requests that
/// would immediately re-boot an evicted idle location.
pub(crate) fn on_location_event(
    host: &mut dyn FilesHost,
    ty: &str,
    data: &serde_json::Value,
    event_sid: &str,
    ev_dir: Option<&str>,
) {
    let Some(base) = host.live_server().map(|s| s.base.clone()) else { return };
    if ty == "session.moved" {
        let Some(dir) = data["location"]["directory"].as_str().filter(|d| !d.is_empty()) else { return };
        opencode_kit::servers::fs::invalidate_dir(&base, dir, "");
        let moved_sid = (!event_sid.is_empty())
            .then_some(event_sid)
            .or_else(|| data["sessionID"].as_str().filter(|s| !s.is_empty()));
        if let Some(sid) = moved_sid
            && host.files_tree_shown_for(sid)
            && host
                .session_directory(sid)
                .filter(|s| !s.is_empty())
                .is_some_and(|s| opencode_kit::path::same_directory(s, dir))
            && host.files_untracked().sessions.get(sid).is_some_and(|ws| {
                ws.tree_load.is_failed()
                    || (ws.tree_load.is_ready() && matches!(ws.tree_refresh, TreeRefresh::Stale))
            })
        {
            crate::ops::refresh_workspace_tree(host, sid, true);
        }
        return;
    }
    let Some(dir) = ev_dir.filter(|d| !d.is_empty()) else { return };
    opencode_kit::servers::fs::invalidate_dir(&base, dir, "");
    let candidates: Vec<(String, bool)> = host
        .files_untracked()
        .sessions
        .iter()
        .filter_map(|(sid, ws)| {
            let needs_stale = ws.tree_load.is_ready()
                && !matches!(ws.tree_refresh, TreeRefresh::Stale | TreeRefresh::RunningStale { .. });
            let is_failed = ws.tree_load.is_failed();
            if !(needs_stale || is_failed) {
                return None;
            }
            let sdir = host.session_directory(sid).filter(|d| !d.is_empty())?;
            (ws.matches_live_dir(&base, sdir) && opencode_kit::path::same_directory(sdir, dir))
                .then(|| (sid.clone(), is_failed))
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    let pending: Vec<(String, bool)> = candidates
        .into_iter()
        .filter(|(sid, failed)| !*failed || !host.files_tree_shown_for(sid))
        .collect();
    if pending.is_empty() {
        return;
    }
    let pane = host.files_mut();
    for (sid, failed) in pending {
        let Some(ws) = pane.sessions.get_mut(&sid) else { continue };
        if failed {
            ws.tree_load.step(TreeLoadEvent::ResetFailed);
        } else {
            ws.tree_refresh.step(TreeRefreshEvent::MarkStale);
        }
    }
}
