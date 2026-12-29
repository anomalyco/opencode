//! Plugin-owned hidden sessions stay out of navigation except inside a project group whose
//! closed-session toggle is showing hidden and archived rows inline.

use super::super::view_model::{NO_PROJECT, NavSession};
use crate::App;
use crate::plugin_host::services::session::owners;
use std::collections::HashSet;
use std::rc::Rc;

pub(super) fn sessions(s: &App, sessions: Vec<Rc<NavSession>>, show_closed: &HashSet<String>) -> Vec<Rc<NavSession>> {
    let mut visible = Vec::with_capacity(sessions.len());
    for mut row in sessions {
        if owners::is_hidden(s, &row.id) {
            let shown = match row.project_id.as_deref() {
                Some(pid) => show_closed.contains(&format!("project:{}\0{pid}", row.server.as_str())),
                None => show_closed.contains(NO_PROJECT),
            };
            if !shown {
                continue;
            }
            Rc::make_mut(&mut row).hidden = true;
        }
        if let Some(badge) = owners::badge_of(s, &row.id) {
            Rc::make_mut(&mut row).title = format!("{} [{badge}]", row.title).into_boxed_str();
        }
        visible.push(row);
    }
    visible
}
