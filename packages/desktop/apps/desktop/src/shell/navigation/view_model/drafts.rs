//! Group-by-Project draft placement: project-bound drafts join their project's group.

use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;

use super::{DraftRow, NavProject};

pub(super) struct ProjectDraftBucket {
    pub(super) server: ServerKey,
    pub(super) project_id: String,
    pub(super) name: String,
    pub(super) drafts: Vec<DraftRow>,
}

pub(super) fn split_project_drafts(
    drafts: Vec<DraftRow>,
    projects: &[NavProject],
) -> (Vec<DraftRow>, FxHashMap<String, ProjectDraftBucket>) {
    let mut top = Vec::new();
    let mut buckets = FxHashMap::default();
    for row in drafts {
        let project = row
            .draft
            .project_id
            .as_deref()
            .and_then(|pid| projects.iter().find(|p| p.server == row.draft.server && &*p.id == pid));
        if let (Some(pid), Some(project)) = (row.draft.project_id.as_deref(), project) {
            let id = format!("project:{}\0{}", row.draft.server.as_str(), pid);
            buckets
                .entry(id)
                .or_insert_with(|| ProjectDraftBucket {
                    server: row.draft.server.clone(),
                    project_id: pid.to_owned(),
                    name: project.name.to_string(),
                    drafts: Vec::new(),
                })
                .drafts
                .push(row);
        } else {
            top.push(row);
        }
    }
    (top, buckets)
}
