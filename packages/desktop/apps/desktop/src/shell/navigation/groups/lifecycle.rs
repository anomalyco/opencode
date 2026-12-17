//! Only confirmed session deletions remove saved manual ranks.
use rustc_hash::FxHashSet;

use super::{App, ServerKey, nav_key, update, without_empty};
use crate::shell::navigation::NavState;

pub(crate) fn prune_deleted(s: &mut App, server: &ServerKey, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let enabled = s.settings.new_navigation.enabled;
    update(s, |doc| {
        let keys: FxHashSet<_> = ids.iter().map(|id| nav_key(server, id)).collect();
        let left: Vec<_> = keys.iter().filter_map(|key| doc.membership.remove(key)).collect();
        let before = doc.order.len();
        if enabled {
            doc.order.retain(|key| !keys.contains(key));
        }
        if left.is_empty() {
            return before != doc.order.len();
        }
        doc.groups = without_empty(std::mem::take(&mut doc.groups), &doc.membership, &left);
        true
    });
}

/// A filtered-out section can still have members. Only prune against the stored groups.
pub(super) fn prune_sections(nav: &mut NavState) {
    let groups = &nav.groups.doc.groups;
    let keep = |key: &str| {
        key.strip_prefix("group:")
            .or_else(|| key.strip_prefix("tabgroup:"))
            .is_none_or(|id| groups.iter().any(|g| g.id == id))
    };
    if nav.collapsed.iter().any(|key| !keep(key)) {
        nav.collapsed.retain(|key| keep(key));
    }
    if nav.expanded.keys().any(|key| !keep(key)) {
        nav.expanded.retain(|key, _| keep(key));
    }
}
