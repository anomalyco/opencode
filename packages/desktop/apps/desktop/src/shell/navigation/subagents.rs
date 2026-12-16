//! The launch index contains roots only. Remember which parents have children, not
//! the child rows themselves: the server supplies those on open or disclosure.

use opencode_kit::servers::ServerKey;

use super::groups::nav_key;
use super::model::SubagentView;
use super::{state, state_mut};
use crate::App;

const KEY: &str = "navigation.subagents";
const LIMIT: usize = 128;
const WARM: usize = 8;

pub(crate) fn restore(s: &mut App) {
    let ns = opencode_storage::window_namespace(&s.window.id);
    let Some(value) = crate::storage::json(&ns, KEY) else { return };
    let Ok(mut rows) = serde_json::from_value::<Vec<(String, SubagentView)>>(value) else { return };
    rows.truncate(LIMIT);
    state_mut(s).subagents = rows;
}

fn save(s: &App) {
    if s.persists() {
        crate::windows::store::save_owned(&s.window, KEY, serde_json::json!(state(s).subagents));
    }
}

fn remember(s: &mut App, key: String, view: SubagentView) -> bool {
    let rows = &mut state_mut(s).subagents;
    rows.retain(|(k, _)| *k != key);
    if rows.len() == LIMIT {
        // Preview is the automatic "has children" hint. Only another explicit
        // choice can displace a fold or View all, even during a burst of creates.
        let hint = rows.iter().rposition(|(_, v)| *v == SubagentView::Preview);
        if hint.is_none() && view == SubagentView::Preview {
            return false;
        }
        rows.remove(hint.unwrap_or(LIMIT - 1));
    }
    rows.insert(0, (key, view));
    save(s);
    true
}

pub(crate) fn enabled(s: &App) -> bool {
    let settings = rune::Tracked::untracked(&s.settings);
    settings.new_navigation_enabled()
        && settings.new_navigation.mode == crate::settings::new_navigation::NavMode::Sessions
        && settings.new_navigation.subagents
}

/// An empty list from the server retires a stale disclosure. A new child must
/// not reset a previous choice, even when it arrives before the initial list.
pub(crate) fn note(s: &mut App, parent: &str, has_children: bool) -> bool {
    if !enabled(s) {
        return false;
    }
    let key = nav_key(crate::servers::runtime::active(s), parent);
    let index = state(s).subagents.iter().position(|(k, _)| *k == key);
    match (index, has_children) {
        (None, true) => remember(s, key, SubagentView::Preview),
        (Some(i), false) => {
            state_mut(s).subagents.remove(i);
            save(s);
            true
        }
        _ => false,
    }
}

pub(super) fn set(s: &mut App, key: &str, view: SubagentView) {
    remember(s, key.to_owned(), view);
    if view == SubagentView::All && let Some((server, parent)) = key.split_once('\0') {
        crate::servers::runtime::with_server_no_snap(s, &ServerKey::new(server), |s| s.list_children(parent));
    }
}

pub(crate) fn expanded<'a>(s: &'a App, server: &'a ServerKey) -> impl Iterator<Item = &'a str> {
    let nav = s.kernel.slots.try_untracked(&super::NEW_NAV).filter(|_| enabled(s));
    nav.into_iter().flat_map(|n| &n.subagents).filter_map(move |(key, view)| {
        let (owner, id) = key.split_once('\0')?;
        (*view == SubagentView::All && owner == server.as_str()).then_some(id)
    })
}

/// The foreground session already lists its children. Only warm recent explicit
/// expansions on this server; the remaining parents can be fetched on demand.
pub(crate) fn resume(s: &App, server: &ServerKey) {
    let parents = expanded(s, server).filter(|&id| {
        !matches!(&*s.route, crate::Route::Session { id: open, server: on } if on == server && open == id)
    });
    for parent in parents.take(WARM) {
        s.list_children(parent);
    }
}
