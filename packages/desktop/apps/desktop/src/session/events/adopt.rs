//! `worktree.resolved`: the server identified a folder's repository and moved the sessions it
//! owned to that project. Loaded sessions follow in place with `Worktree.adopt`
//! (`packages/schema/src/worktree.ts`), as `packages/client/src/solid/data.ts` does, so no session
//! is read again unless its adopted project's folder isn't known here. `SessionInfo` keeps no
//! `subpath`, so only `project` changes.

use std::collections::HashMap;

use rune::Tracked;
use serde_json::Value;

use crate::App;

impl App {
    /// Moves the loaded sessions `data` adopts into its project. True when any moved.
    pub(super) fn apply_worktree_resolved(&mut self, data: &Value) -> bool {
        const LINEAR_THRESHOLD: usize = 8;
        let (Some(project), Some(root), Some(previous)) =
            (data["projectID"].as_str(), data["directory"].as_str(), data["previous"].as_str())
        else {
            return false;
        };
        let adopted_closed = if Tracked::untracked(&self.project_state.closed).is_empty() {
            false
        } else {
            let mut old_ids = vec![previous];
            if let Some(arr) = data["adopted"].as_array() {
                old_ids.extend(arr.iter().filter_map(Value::as_str));
            }
            self.adopt_closed_project_ids(project, &old_ids)
        };
        if Tracked::untracked(&self.sessions).is_empty() {
            return adopted_closed;
        }
        let root = normalize(root);
        let windows = is_windows(&root);
        let root = if windows { root.to_lowercase() } else { root };
        let matches_root = |dir: &str| {
            let dir = normalize(dir);
            let dir = if windows { dir.to_lowercase() } else { dir };
            dir == root || dir.strip_prefix(root.as_str()).is_some_and(|rest| rest.starts_with('/'))
        };
        let (moved, unplaced) = {
            let sessions = Tracked::untracked(&self.sessions);
            let adopted_raw = data["adopted"].as_array().map(Vec::as_slice).unwrap_or_default();
            let projects = Tracked::untracked(&self.projects);
            // Maps each adopted project ID to `Some(matches_root)` from its first matching
            // entry in `projects`, or `None` when unloaded. Empty `adopted` stays unallocated
            // because sessions under `previous` or `"global"` still require scanning.
            let adopted_index: Option<HashMap<&str, Option<bool>>> = (!adopted_raw.is_empty()
                && sessions.len() > 1
                && (adopted_raw.len() > LINEAR_THRESHOLD
                    || projects.len() > LINEAR_THRESHOLD
                    || sessions.len() > LINEAR_THRESHOLD))
                .then(|| {
                    let mut map: HashMap<&str, Option<bool>> = HashMap::with_capacity(adopted_raw.len());
                    for id in adopted_raw.iter().filter_map(Value::as_str) {
                        map.insert(id, None);
                    }
                    if !map.is_empty() {
                        for p in projects {
                            if let Some(slot) = map.get_mut(p.id.as_str())
                                && slot.is_none()
                            {
                                *slot = Some(matches_root(p.directory.as_str()));
                            }
                        }
                    }
                    map
                });
            let mut dir_cache: Option<HashMap<&str, bool>> = None;
            let (mut moved, mut unplaced) = (Vec::new(), Vec::new());
            for (idx, info) in sessions.iter().enumerate() {
                if info.workspace_id().is_some() || info.project == project {
                    continue;
                }
                let explicit = if let Some(index) = &adopted_index {
                    index.get(info.project.as_str()).copied()
                } else if adopted_raw.iter().any(|v| v == info.project.as_str()) {
                    Some(
                        projects
                            .iter()
                            .find(|p| p.id == info.project.as_str())
                            .map(|p| matches_root(p.directory.as_str())),
                    )
                } else {
                    None
                };
                // An adopted project's sessions sit in its own folder, not the session's.
                let matched = match explicit {
                    Some(Some(matched)) => matched,
                    Some(None) => {
                        unplaced.push(info.id.to_string());
                        continue;
                    }
                    None => {
                        if info.project != previous && info.project != "global" {
                            continue;
                        }
                        let dir = info.directory.as_str();
                        if let Some(cache) = &mut dir_cache {
                            *cache.entry(dir).or_insert_with(|| matches_root(dir))
                        } else if sessions.len() > LINEAR_THRESHOLD {
                            let matched = matches_root(dir);
                            let mut cache = HashMap::new();
                            cache.insert(dir, matched);
                            dir_cache = Some(cache);
                            matched
                        } else {
                            matches_root(dir)
                        }
                    }
                };
                if matched {
                    moved.push(idx);
                }
            }
            (moved, unplaced)
        };
        for id in &unplaced {
            self.fetch_info(id);
        }
        if moved.is_empty() {
            return adopted_closed;
        }
        let project = opencode_kit::model::intern_project(project);
        for idx in moved {
            self.sessions[idx].project = project.clone();
        }
        true
    }
}

/// `Worktree.adopt`'s `normalize`: forward slashes, no empty or `.` segments, `..` applied.
fn normalize(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 1);
    for segment in value.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => out.truncate(out.rfind('/').unwrap_or(0)),
            segment => {
                out.push('/');
                out.push_str(segment);
            }
        }
    }
    out
}

/// A normalized drive path (`/C:/...`), compared without case.
fn is_windows(root: &str) -> bool {
    matches!(root.as_bytes(), [b'/', drive, b':', ..] if drive.is_ascii_alphabetic())
}