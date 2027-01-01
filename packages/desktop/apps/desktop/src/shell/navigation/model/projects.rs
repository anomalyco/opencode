use std::rc::Rc;

use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use opencode_servers::home::same_directory_cow;
use rustc_hash::FxHashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavProject {
    pub server: ServerKey,
    pub id: Rc<str>,
    pub group: Rc<ProjectGroup>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<NavProject>() <= 48);

#[derive(Debug, PartialEq, Eq)]
pub struct ProjectGroup {
    pub id: Rc<str>,
    pub name: Rc<str>,
}

impl NavProject {
    pub(in crate::shell::navigation) fn for_server(
        server: &ServerKey,
        projects: &[Project],
    ) -> Rc<[Self]> {
        let has_own_id = |p: &Project| !p.id.is_empty() && p.id != "global";
        // Close already acts on a folder. Use its lowest project ID for a header that stays
        // stable across activity changes and still works with saved section keys.
        let mut by_directory = FxHashMap::default();
        for p in projects
            .iter()
            .filter(|p| has_own_id(p) && !p.directory.is_empty())
        {
            let group = by_directory
                .entry(same_directory_cow(&p.directory))
                .or_insert(p);
            if p.id < group.id {
                *group = p;
            }
        }
        let mut groups = FxHashMap::default();
        projects
            .iter()
            .map(|p| {
                let representative = if has_own_id(p) {
                    by_directory
                        .get(&same_directory_cow(&p.directory))
                        .copied()
                        .unwrap_or(p)
                } else {
                    p
                };
                let group = groups
                    .entry((&representative.id, &representative.directory))
                    .or_insert_with(|| {
                        Rc::new(ProjectGroup {
                            id: Rc::from(representative.id.as_str()),
                            name: Rc::from(representative.name.as_str()),
                        })
                    });
                let id = if p.id == representative.id {
                    Rc::clone(&group.id)
                } else {
                    Rc::from(p.id.as_str())
                };
                Self {
                    server: server.clone(),
                    id,
                    group: Rc::clone(group),
                }
            })
            .collect()
    }
}
