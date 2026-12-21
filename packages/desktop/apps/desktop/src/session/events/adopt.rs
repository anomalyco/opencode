//! `worktree.resolved`: the server identified a folder's repository and moved the sessions it
//! owned to that project. Loaded sessions follow in place with `Worktree.adopt`
//! (`packages/schema/src/worktree.ts`), as `packages/client/src/solid/data.ts` does, so no session
//! is read again unless its adopted project's folder isn't known here. `SessionInfo` keeps no
//! `subpath`, so only `project` changes.

use rune::Tracked;
use serde_json::Value;

use crate::App;

impl App {
    /// Moves the loaded sessions `data` adopts into its project. True when any moved.
    pub(super) fn apply_worktree_resolved(&mut self, data: &Value) -> bool {
        let (Some(project), Some(root), Some(previous)) =
            (data["projectID"].as_str(), data["directory"].as_str(), data["previous"].as_str())
        else {
            return false;
        };
        let adopted = |id: &str| data["adopted"].as_array().is_some_and(|a| a.iter().any(|v| v == id));
        let root = normalize(root);
        let windows = is_windows(&root);
        let root = if windows { root.to_lowercase() } else { root };
        let projects = Tracked::untracked(&self.projects);
        let (mut moved, mut unplaced) = (Vec::new(), Vec::new());
        for (idx, info) in Tracked::untracked(&self.sessions).iter().enumerate() {
            if info.workspace_id().is_some() || info.project == project {
                continue;
            }
            let explicit = adopted(info.project.as_str());
            if !explicit && info.project != previous && info.project != "global" {
                continue;
            }
            // An adopted project's sessions sit in its own folder, not the session's.
            let directory = if explicit {
                let Some(p) = projects.iter().find(|p| p.id == info.project.as_str()) else {
                    unplaced.push(info.id.to_string());
                    continue;
                };
                p.directory.as_str()
            } else {
                info.directory.as_str()
            };
            let directory = normalize(directory);
            let directory = if windows { directory.to_lowercase() } else { directory };
            if directory == root || directory.strip_prefix(root.as_str()).is_some_and(|rest| rest.starts_with('/')) {
                moved.push(idx);
            }
        }
        for id in &unplaced {
            self.fetch_info(id);
        }
        if moved.is_empty() {
            return false;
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