//! Per-window section state: collapsed sections and Show more steps.
//!
//! Stored beside the window's other navigation stores (`navigation.subagents`), so each window
//! remembers its own view independently. Group-membership keys are pruned by
//! `groups::lifecycle::prune_sections` on group updates; this module only validates and bounds
//! the saved tables and notices changes made through `NavState`'s shared tables.
//!
//! Mutation detection keeps the last-seen shared `Rc` table handles: any `Shared` mutation
//! copies on write while a handle is held, so a pointer comparison is O(1) per frame with no
//! hashing or extra view invalidations. While the experiment is off, the saved state stays
//! dormant on disk; switching it on restores that state before any save can overwrite it.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use serde::Deserialize;

use super::model;
use super::{state, state_mut};
use crate::App;

const KEY: &str = "navigation.sections";
/// Bounds for one window's saved view state: enough for every project/server/date/status/group
/// section a list can show without letting a malformed file grow the saved map without limit.
const MAX_ENTRIES: usize = 512;
/// Show more counts past the date sections' whole-list expansion only waste memory.
const MAX_EXPANDED: usize = 64;

#[derive(Deserialize, Default)]
struct Saved {
    #[serde(default)]
    collapsed: BTreeMap<String, bool>,
    #[serde(default)]
    expanded: BTreeMap<String, usize>,
}

struct LastSeen {
    collapsed: Rc<HashSet<String>>,
    expanded: Rc<HashMap<String, usize>>,
}

/// Cheap change tracker stored in `NavState`; interior mutability lets the shell poll update the
/// last-seen handles without `state_mut` or a `NEW_NAV` version bump.
pub(crate) struct Tracker {
    last: RefCell<Option<LastSeen>>,
    active: Cell<bool>,
    pending: Cell<bool>,
}

impl Default for Tracker {
    fn default() -> Self {
        Self { last: RefCell::new(None), active: Cell::new(false), pending: Cell::new(false) }
    }
}

impl Tracker {
    fn remember(&self, collapsed: Rc<HashSet<String>>, expanded: Rc<HashMap<String, usize>>) {
        *self.last.borrow_mut() = Some(LastSeen { collapsed, expanded });
        self.pending.set(false);
    }

    fn deactivate(&self) {
        if self.active.replace(false) {
            self.pending.set(false);
            *self.last.borrow_mut() = None;
        }
    }

    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = size_of::<Self>();
        if let Some(last) = self.last.borrow().as_ref() {
            total = total
                .saturating_add(collapsed_rc_bytes(&last.collapsed, seen_bytes))
                .saturating_add(expanded_rc_bytes(&last.expanded, seen_bytes));
        }
        total
    }
}

fn enabled(s: &App) -> bool {
    s.settings.new_navigation.enabled
}

fn snapshot(s: &App) -> serde_json::Value {
    let nav = state(s);
    let collapsed: BTreeMap<&str, bool> = nav.collapsed.iter().map(|id| (id.as_str(), true)).collect();
    let expanded: BTreeMap<&str, usize> = nav.expanded.iter().map(|(id, count)| (id.as_str(), *count)).collect();
    serde_json::json!({ "collapsed": collapsed, "expanded": expanded })
}

fn remember_current(s: &App) {
    let (collapsed, expanded) = (state(s).collapsed.share(), state(s).expanded.share());
    state(s).sections_tracker.remember(collapsed, expanded);
}

/// Restores this window's collapsed sections and Show more counts when the experiment is enabled.
/// While off, no storage is read or cleared so a previously saved experimental view stays dormant
/// across restarts; switching on later calls restore again. Invalid/empty entries and excessive
/// counts are dropped, and the cleaned shape is saved on the next poll.
pub(crate) fn restore(s: &mut App) {
    if !enabled(s) {
        state(s).sections_tracker.deactivate();
        return;
    }
    let ns = opencode_storage::window_namespace(&s.window.id);
    let value = crate::storage::json(&ns, KEY);
    let Some(value) = value else {
        remember_current(s);
        state(s).sections_tracker.active.set(true);
        return;
    };
    let Ok(saved) = Saved::deserialize(&value) else {
        remember_current(s);
        state(s).sections_tracker.active.set(true);
        state(s).sections_tracker.pending.set(true);
        return;
    };
    let mut collapsed: HashSet<String> = HashSet::new();
    let mut expanded: HashMap<String, usize> = HashMap::new();
    let mut dirty = false;
    for (id, on) in saved.collapsed {
        if on && !id.is_empty() && collapsed.len() < MAX_ENTRIES {
            collapsed.insert(id);
        } else {
            dirty = true;
        }
    }
    for (id, count) in saved.expanded {
        let count = count.min(MAX_EXPANDED);
        if count > 0 && !id.is_empty() && expanded.len() < MAX_ENTRIES {
            expanded.insert(id, count);
        } else {
            dirty = true;
        }
    }
    {
        let nav = state_mut(s);
        nav.collapsed = model::Shared::new(collapsed);
        nav.expanded = model::Shared::new(expanded);
    }
    remember_current(s);
    let tracker = &state(s).sections_tracker;
    tracker.active.set(true);
    tracker.pending.set(dirty);
}

/// Autosaves section state when a shared table's handle changed since the last write, and
/// restores dormant saved state when the experiment turns on. While off it neither reads nor
/// writes, preserving the saved view across restarts and off-to-on switches.
pub(crate) fn poll(s: &mut App) {
    if !enabled(s) {
        state(s).sections_tracker.deactivate();
        return;
    }
    if !state(s).sections_tracker.active.get() {
        restore(s);
        super::groups::reconcile(s);
        return;
    }
    let collapsed = state(s).collapsed.share();
    let expanded = state(s).expanded.share();
    let changed = {
        let tracker = &state(s).sections_tracker;
        let same = tracker.last.borrow().as_ref().is_some_and(|last| {
            Rc::ptr_eq(&last.collapsed, &collapsed) && Rc::ptr_eq(&last.expanded, &expanded)
        });
        tracker.pending.get() || !same
    };
    if !changed {
        return;
    }
    let value = snapshot(s);
    if s.persists() {
        crate::windows::store::save_owned(&s.window, KEY, value);
    }
    state(s).sections_tracker.remember(collapsed, expanded);
}

/// Approximate heap bytes for a shared collapsed-sections set (`perf-monitor` breakdown).
#[cfg(feature = "perf-monitor")]
pub(crate) fn collapsed_rc_bytes(set: &Rc<HashSet<String>>, seen_bytes: &mut HashSet<usize>) -> usize {
    if !seen_bytes.insert(Rc::as_ptr(set).addr()) {
        return 0;
    }
    let mut total = size_of::<HashSet<String>>().saturating_add(set.capacity().saturating_mul(size_of::<String>() + 1));
    for key in set.iter() {
        total = total.saturating_add(key.capacity());
    }
    total
}

/// Approximate heap bytes for a shared expanded-sections map (`perf-monitor` breakdown).
#[cfg(feature = "perf-monitor")]
pub(crate) fn expanded_rc_bytes(map: &Rc<HashMap<String, usize>>, seen_bytes: &mut HashSet<usize>) -> usize {
    if !seen_bytes.insert(Rc::as_ptr(map).addr()) {
        return 0;
    }
    let mut total = size_of::<HashMap<String, usize>>()
        .saturating_add(map.capacity().saturating_mul(size_of::<String>() + size_of::<usize>() + 1));
    for key in map.keys() {
        total = total.saturating_add(key.capacity());
    }
    total
}
