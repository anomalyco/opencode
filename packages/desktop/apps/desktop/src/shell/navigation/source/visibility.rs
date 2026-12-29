//! Plugin-owned hidden sessions stay out of navigation except inside a project group whose
//! closed-session toggle is showing hidden and archived rows inline.

use super::super::view_model::{NO_PROJECT, NavSession};
use crate::App;
use crate::plugin_host::services::session::owners;
use std::collections::HashSet;
use std::rc::Rc;

fn project_id(row: &NavSession) -> String {
    match row.project_id.as_deref() {
        Some(pid) => format!("project:{}\0{pid}", row.server.as_str()),
        None => NO_PROJECT.to_owned(),
    }
}

pub(super) fn sessions(
    s: &App,
    sessions: Vec<Rc<NavSession>>,
    show_closed: &HashSet<String>,
) -> (Vec<Rc<NavSession>>, HashSet<String>) {
    let mut visible = Vec::with_capacity(sessions.len());
    let mut closed_projects = HashSet::new();
    for mut row in sessions {
        let owner_hidden = owners::is_hidden(s, &row.id);
        let closed = owner_hidden || row.archived || row.hidden;
        if closed {
            closed_projects.insert(project_id(&row));
        }
        if owner_hidden {
            if !show_closed.contains(&project_id(&row)) {
                continue;
            }
            Rc::make_mut(&mut row).hidden = true;
        }
        if let Some(badge) = owners::badge_of(s, &row.id) {
            Rc::make_mut(&mut row).title = format!("{} [{badge}]", row.title).into_boxed_str();
        }
        visible.push(row);
    }
    (visible, closed_projects)
}
