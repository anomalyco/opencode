//! Projects in the shared sidebar: where their groups were dragged to, and the closed ones. The
//! window's own (`tabs::sections`' group order, `project_state.closed`) stay what the lists read.

use opencode_kit::servers::ServerKey;
use opencode_sidebar::{Item, PROJECT_CLOSED, PROJECT_ORDER};

use super::lists::merge;
use super::with_shared;
use crate::App;
use crate::servers::runtime;
use crate::tabs::sections;

/// A project group's server and project. None for the group of sessions without a project, which
/// has no ID to share: it stays beside the group it is beside.
fn project_of(group: &str) -> Option<(&str, &str)> {
    group.strip_prefix(sections::model::GROUP)?.split_once('\0')
}

fn groups(list: &[Item]) -> Vec<String> {
    list.iter().map(|item| format!("{}{}\0{}", sections::model::GROUP, item.server, item.id)).collect()
}

fn pairs(groups: &[String]) -> Vec<(&str, &str)> {
    groups.iter().filter_map(|group| project_of(group)).collect()
}

/// The window put its project groups in another order.
pub fn projects_ordered(s: &App) {
    let order = pairs(&sections::state(s).group_order);
    with_shared(|shared| {
        let list = shared.list(PROJECT_ORDER);
        shared.arrange(PROJECT_ORDER, &list, &order, *s.now_ms);
    });
}

/// Projects of `server` closed in this app.
fn closed(s: &App, server: &ServerKey) -> Option<Vec<String>> {
    if server == runtime::active(s) {
        return Some(s.project_state.closed.to_vec());
    }
    s.checkout.with_parked_nav(server, |_, closed, _, _, _| closed.to_vec())
}

/// Projects of the server the window works against were closed, or used again. `before` were closed.
pub fn projects_closed(s: &App, before: &[String]) {
    let server = runtime::active(s);
    let after = &s.project_state.closed;
    let now = *s.now_ms;
    with_shared(|shared| {
        let Some(joined) = shared.servers.get(server) else { return };
        let entries = joined.shown();
        let mut changes = Vec::new();
        for id in before.iter().filter(|id| !after.contains(id)) {
            changes.push(PROJECT_CLOSED.take_back(&entries, id, now));
        }
        for id in after.iter().filter(|id| !before.contains(id)) {
            changes.push(PROJECT_CLOSED.set(&entries, id, now));
        }
        shared.edit(server, changes);
    });
}

/// The first time `server` is followed: what the shared sidebar doesn't know of its projects goes
/// in.
pub(super) fn join(s: &mut App, server: &ServerKey, now: i64) {
    let mine = sections::state(s).group_order.clone();
    // From storage: the window has them once the server lists its projects.
    let stored = |s: &mut App| s.live_server_ref().map(|live| live.base.clone()).map(|base| opencode_feature_projects::load_closed_projects(s, &base));
    let closed = runtime::with_server(s, server, stored).flatten().unwrap_or_default();
    with_shared(|shared| {
        let list = shared.list(PROJECT_ORDER);
        let wanted = merge(groups(&list), &mine, |group| project_of(group).is_some_and(|(of, id)| of == server.as_str() && !shared.knows(server, PROJECT_ORDER, id)));
        shared.arrange(PROJECT_ORDER, &list, &pairs(&wanted), now);

        let Some(joined) = shared.servers.get(server) else { return };
        let entries = joined.shown();
        let new = closed.iter().filter(|id| !shared.knows(server, PROJECT_CLOSED, id));
        let changes = new.map(|id| PROJECT_CLOSED.set(&entries, id, now)).collect();
        shared.edit(server, changes);
    });
}

/// Shows the shared order and closed projects in the window. Whether anything changed.
pub(super) fn follow(s: &mut App) -> bool {
    let mine = &sections::state(s).group_order;
    let followed = |group: &String| project_of(group).is_some_and(|(server, _)| with_shared(|shared| shared.servers.contains_key(&ServerKey::new(server))) == Some(true));
    let Some(list) = with_shared(|shared| shared.list(PROJECT_ORDER)) else { return false };
    let order = merge(groups(&list), mine, |group| !followed(group));
    let mut changed = sections::follow_group_order(s, order);

    let servers = with_shared(|shared| {
        let mut servers = Vec::new();
        for (server, joined) in &shared.servers {
            let ids: Vec<String> = PROJECT_CLOSED.items(server.as_str(), &joined.shown()).into_iter().map(|item| item.id).collect();
            servers.push((server.clone(), ids));
        }
        servers
    });
    for (server, ids) in servers.unwrap_or_default() {
        // The window may have no part in this server.
        let Some(mine) = closed(s, &server) else { continue };
        if mine.len() == ids.len() && ids.iter().all(|id| mine.contains(id)) {
            continue;
        }
        runtime::with_server(s, &server, |s| opencode_feature_projects::set_closed_projects(s, &ids));
        changed = true;
    }
    changed
}
