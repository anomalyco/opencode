//! Maintenance reclamation for [`super::NewWorktree`]: prunes closed draft tab entries, unknown
//! server project inventories/refresh markers, and stale closed branch-picker buffers while
//! keeping every live draft tab ID, known server project ID, active directory, and open picker
//! untouched.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use rune::TextEdit;

use super::{NewWorktree, typeahead};

fn map_has_slack<K, V>(map: &HashMap<K, V>) -> bool {
    (map.is_empty() && map.capacity() > 0) || map.capacity() > map.len().max(16).saturating_mul(2)
}

fn shrink_map<K: Eq + Hash, V>(map: &mut HashMap<K, V>) -> bool {
    if map.is_empty() {
        if map.capacity() > 0 {
            map.shrink_to_fit();
            return true;
        }
        return false;
    }
    if map.capacity() > map.len().max(16).saturating_mul(2) {
        let len = map.len();
        map.shrink_to(len);
        return true;
    }
    false
}

fn set_has_slack<T>(set: &HashSet<T>) -> bool {
    (set.is_empty() && set.capacity() > 0) || set.capacity() > set.len().max(16).saturating_mul(2)
}

fn shrink_set<T: Eq + Hash>(set: &mut HashSet<T>) -> bool {
    if set.is_empty() {
        if set.capacity() > 0 {
            set.shrink_to_fit();
            return true;
        }
        return false;
    }
    if set.capacity() > set.len().max(16).saturating_mul(2) {
        let len = set.len();
        set.shrink_to(len);
        return true;
    }
    false
}

fn keep_refreshed(
    srv: &str,
    target: &str,
    keep_server: &dyn Fn(&str) -> bool,
    keep_project: &dyn Fn(&str) -> bool,
    keep_dir: &dyn Fn(&str) -> bool,
) -> bool {
    if !keep_server(srv) {
        return false;
    }
    match target.strip_prefix("list:") {
        Some(pid) => keep_project(pid),
        None => keep_project(target) || keep_dir(target),
    }
}

impl NewWorktree {
    /// Untracked pre-check whether maintenance pruning would drop closed draft IDs, unknown
    /// project inventories/refresh markers, stale closed picker state, or oversized capacity.
    pub fn has_prunable(
        &self,
        keep_draft: &dyn Fn(&str) -> bool,
        keep_project: &dyn Fn(&str) -> bool,
        keep_server: &dyn Fn(&str) -> bool,
        keep_dir: &dyn Fn(&str) -> bool,
    ) -> bool {
        let picker_stale = !self.picker.is_open()
            && (!self.picker.typeahead.is_empty()
                || self.picker.search.text.capacity() > 0
                || if self.picker.directory.is_empty() {
                    self.picker.directory.capacity() > 0 || self.picker.listed.is_some()
                } else {
                    !keep_dir(&self.picker.directory)
                });
        picker_stale
            || map_has_slack(&self.drafts)
            || map_has_slack(&self.listed)
            || map_has_slack(&self.managed)
            || map_has_slack(&self.existing)
            || set_has_slack(&self.refreshed)
            || self.drafts.keys().any(|id| !keep_draft(id))
            || self.listed.keys().any(|pid| !keep_project(pid))
            || self.managed.keys().any(|pid| !keep_project(pid))
            || self.existing.keys().any(|pid| !keep_project(pid))
            || self.refreshed.iter().any(|(srv, target)| {
                !keep_refreshed(srv, target, keep_server, keep_project, keep_dir)
            })
    }

    /// Prunes closed draft tab entries, unknown server project inventories/refresh markers, and
    /// stale closed branch-picker caches, then shrinks oversized hash tables.
    pub fn prune_maintenance(
        &mut self,
        keep_draft: &dyn Fn(&str) -> bool,
        keep_project: &dyn Fn(&str) -> bool,
        keep_server: &dyn Fn(&str) -> bool,
        keep_dir: &dyn Fn(&str) -> bool,
    ) -> bool {
        let before = self.drafts.len()
            + self.listed.len()
            + self.managed.len()
            + self.existing.len()
            + self.refreshed.len();
        self.drafts.retain(|id, _| keep_draft(id));
        self.listed.retain(|pid, _| keep_project(pid));
        self.managed.retain(|pid, _| keep_project(pid));
        self.existing.retain(|pid, _| keep_project(pid));
        self.refreshed.retain(|(srv, target)| {
            keep_refreshed(srv, target, keep_server, keep_project, keep_dir)
        });
        let mut picker_changed = false;
        if !self.picker.is_open() {
            if !self.picker.typeahead.is_empty() {
                let _ = self.picker.typeahead.step(typeahead::Event::Closed);
                picker_changed = true;
            }
            if self.picker.search.text.capacity() > 0 {
                self.picker.search = TextEdit::new("");
                picker_changed = true;
            }
            let drop_dir = if self.picker.directory.is_empty() {
                self.picker.directory.capacity() > 0 || self.picker.listed.is_some()
            } else {
                !keep_dir(&self.picker.directory)
            };
            if drop_dir {
                self.picker.listed = None;
                self.picker.directory = String::new();
                picker_changed = true;
            }
        }
        let shrunk = shrink_map(&mut self.drafts)
            | shrink_map(&mut self.listed)
            | shrink_map(&mut self.managed)
            | shrink_map(&mut self.existing)
            | shrink_set(&mut self.refreshed);
        let after = self.drafts.len()
            + self.listed.len()
            + self.managed.len()
            + self.existing.len()
            + self.refreshed.len();
        after != before || picker_changed || shrunk
    }
}
