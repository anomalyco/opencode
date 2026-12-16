//! The worktree inventory behind Settings › Worktrees: each project's worktrees, the sessions
//! living in them, and the project filter's selection.

use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::path;

use super::{Filter, Target};
use crate::host::SettingsHost;

pub(super) struct Worktree {
    pub(super) project: String,
    pub(super) project_worktree: String,
    pub(super) name: String,
    pub(super) dir: String,
}

impl Worktree {
    pub(super) fn key(&self) -> String {
        path::trim(&self.dir).to_owned()
    }

    pub(super) fn target(&self, s: &dyn SettingsHost) -> Target {
        Target {
            server: s.active_server_key(),
            key: self.key(),
            directory: self.dir.clone(),
            project: self.project.clone(),
            project_worktree: self.project_worktree.clone(),
            linked: !sessions_in(s, &self.dir).is_empty(),
        }
    }
}

pub(super) fn worktrees(s: &dyn SettingsHost, only: Option<&str>) -> Vec<Worktree> {
    let server = s.active_server_key();
    let removed = &s.settings_pages().worktrees.delete.removed;
    inventory(s)
        .into_iter()
        .filter(|p| only.is_none_or(|id| p.id == id))
        .flat_map(|p| {
            let name = crate::pages::projects::name(p);
            let project_worktree = p.directory.clone();
            s.project_worktrees(&p.id, &p.directory)
                .into_iter()
                .map(move |dir| Worktree {
                    project: p.id.clone(),
                    project_worktree: project_worktree.clone(),
                    name: name.clone(),
                    dir,
                })
        })
        .filter(|w| !removed.contains(&(server.clone(), w.key())))
        .collect()
}

pub(super) fn sessions_in<'a>(s: &'a dyn SettingsHost, dir: &str) -> Vec<&'a SessionInfo> {
    let mut list: Vec<&SessionInfo> = s.sessions().iter().filter(|x| !x.is_archived() && contains(dir, &x.directory)).collect();
    list.sort_unstable_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
    list
}

pub(super) fn contains(root: &str, dir: &str) -> bool {
    let (root, dir) = (path::trim(root), path::trim(dir));
    dir == root || dir.strip_prefix(root).is_some_and(|rest| rest.starts_with(['/', '\\']))
}

fn inventory(s: &dyn SettingsHost) -> Vec<&Project> {
    let mut list: Vec<_> = s.projects().iter().collect();
    list.sort_unstable_by(|a, b| b.active.cmp(&a.active).then_with(|| a.id.cmp(&b.id)));
    list
}

pub(super) fn with_worktrees(s: &dyn SettingsHost) -> Vec<(String, String)> {
    inventory(s)
        .into_iter()
        .filter(|p| !s.project_worktrees(&p.id, &p.directory).is_empty())
        .map(|p| (p.id.clone(), crate::pages::projects::name(p)))
        .collect()
}

pub(super) fn selection(s: &dyn SettingsHost, only: Option<&str>) -> Option<String> {
    if let Some(id) = only {
        return Some(id.to_owned());
    }
    match &s.settings_pages().worktrees.filter {
        Filter::Project(id) if with_worktrees(s).iter().any(|(p, _)| p == id) => Some(id.clone()),
        _ => None,
    }
}
