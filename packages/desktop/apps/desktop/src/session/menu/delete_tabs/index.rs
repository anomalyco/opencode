//! SipHash-backed lookup indexes for bulk tab deletion, pending-delete merging, and tab restore.

use std::collections::{HashMap, HashSet};

use opencode_kit::servers::ServerKey;

use crate::App;
use crate::tabs::{ClosedGroup, ClosedTab, Tab, TabKind};

/// Minimum batch size before building a SipHash lookup set or map instead of scanning inline.
pub(super) const INDEX_THRESHOLD: usize = 8;

/// Zero-allocation string membership check for small slices, upgraded to SipHash for bulk lists.
pub(super) enum StrLookup<'a> {
    Slice(&'a [String]),
    Set(HashSet<&'a str>),
}

impl<'a> StrLookup<'a> {
    pub(super) fn new(ids: &'a [String]) -> Self {
        if ids.len() > INDEX_THRESHOLD {
            Self::Set(ids.iter().map(String::as_str).collect())
        } else {
            Self::Slice(ids)
        }
    }

    pub(super) fn for_len(ids: &'a [String], target_len: usize) -> Self {
        if ids.len() > INDEX_THRESHOLD && target_len > INDEX_THRESHOLD {
            Self::Set(ids.iter().map(String::as_str).collect())
        } else {
            Self::Slice(ids)
        }
    }

    pub(super) fn contains(&self, value: &str) -> bool {
        match self {
            Self::Slice(ids) => ids.iter().any(|id| id.as_str() == value),
            Self::Set(set) => set.contains(value),
        }
    }
}

/// Pre-batch tab strip and section membership snapshot captured before any tab in a delete batch
/// is removed so every detached tab records its true original index, section membership, and
/// right-hand neighbor UIDs for arrival-order-independent restoration.
pub(super) struct BatchSnapshot {
    uids: Vec<String>,
    groups: Vec<(String, ClosedGroup, Vec<String>)>,
    uid_pos: HashMap<String, usize>,
    group_pos: HashMap<String, usize>,
}

impl BatchSnapshot {
    pub(super) fn capture(s: &App, indexed: bool) -> Self {
        let uids: Vec<String> = s.tabs.iter().map(Tab::uid).collect();
        let groups: Vec<(String, ClosedGroup, Vec<String>)> = uids
            .iter()
            .enumerate()
            .filter_map(|(pos, uid)| {
                let group = crate::tabs::sections::closed_membership(s, uid)?;
                let group_after = crate::tabs::sections::state(s)
                    .doc
                    .get(&group.id)
                    .map(|sec| sec.members.get(group.member_index + 1..).unwrap_or(&[]).to_vec())
                    .unwrap_or_else(|| uids[pos + 1..].to_vec());
                Some((uid.clone(), group, group_after))
            })
            .collect();
        let mut uid_pos = HashMap::new();
        let mut group_pos = HashMap::new();
        if indexed && uids.len() > INDEX_THRESHOLD {
            uid_pos.reserve(uids.len());
            for (pos, uid) in uids.iter().enumerate() {
                uid_pos.entry(uid.clone()).or_insert(pos);
            }
            if groups.len() > INDEX_THRESHOLD {
                group_pos.reserve(groups.len());
                for (pos, (uid, _, _)) in groups.iter().enumerate() {
                    group_pos.entry(uid.clone()).or_insert(pos);
                }
            }
        }
        Self { uids, groups, uid_pos, group_pos }
    }

    pub(super) fn position_and_after(&self, uid: &str) -> Option<(usize, &[String])> {
        let pos = if self.uid_pos.is_empty() {
            self.uids.iter().position(|u| u == uid)?
        } else {
            *self.uid_pos.get(uid)?
        };
        Some((pos, &self.uids[pos + 1..]))
    }

    pub(super) fn group_of(&self, uid: &str) -> Option<(&ClosedGroup, &[String])> {
        let entry = if self.group_pos.is_empty() {
            self.groups.iter().find(|(u, _, _)| u == uid)?
        } else {
            &self.groups[*self.group_pos.get(uid)?]
        };
        Some((&entry.1, entry.2.as_slice()))
    }
}

/// Returns whether any session tab in `tabs` belongs to `(server, id)`.
pub(super) fn has_session_tab(tabs: &[Tab], server: &ServerKey, id: &str) -> bool {
    tabs.iter().any(|t| t.kind == TabKind::Session && t.is(server, id))
}

/// Computes the insertion index for a detached tab: right before the earliest tab in `after_uids`
/// currently present in `tabs`, falling back to `orig_index.min(tabs.len())`.
pub(super) fn anchored_insert_index(tabs: &[Tab], after_uids: &[String], orig_index: usize) -> usize {
    if tabs.len() > INDEX_THRESHOLD && after_uids.len() > INDEX_THRESHOLD {
        let mut positions: HashMap<&str, usize> = HashMap::with_capacity(tabs.len());
        for (pos, tab) in tabs.iter().enumerate() {
            positions.entry(tab.uid_str()).or_insert(pos);
        }
        for after in after_uids {
            if let Some(&pos) = positions.get(after.as_str()) {
                return pos;
            }
        }
        return orig_index.min(tabs.len());
    }
    for after in after_uids {
        if let Some(pos) = tabs.iter().position(|t| t.uid_eq(after)) {
            return pos;
        }
    }
    orig_index.min(tabs.len())
}

/// Computes the member insertion index within a section's live `members` UID list: right before
/// the earliest UID in `after_uids` currently present, falling back to
/// `orig_member_index.min(members.len())`.
pub(super) fn anchored_uid_index(
    members: &[String],
    after_uids: &[String],
    orig_member_index: usize,
    indexed: bool,
) -> usize {
    if indexed && members.len() > INDEX_THRESHOLD && after_uids.len() > INDEX_THRESHOLD {
        let mut positions: HashMap<&str, usize> = HashMap::with_capacity(members.len());
        for (pos, member) in members.iter().enumerate() {
            positions.entry(member.as_str()).or_insert(pos);
        }
        for after in after_uids {
            if let Some(&pos) = positions.get(after.as_str()) {
                return pos;
            }
        }
        return orig_member_index.min(members.len());
    }
    for after in after_uids {
        if let Some(pos) = members.iter().position(|m| m == after) {
            return pos;
        }
    }
    orig_member_index.min(members.len())
}

struct TabMergeIndex<'a> {
    sessions: HashSet<(&'a ServerKey, &'a str)>,
    uid_pos: HashMap<&'a str, usize>,
}

impl<'a> TabMergeIndex<'a> {
    fn new(initial: &'a [Tab], extra: usize) -> Self {
        let cap = initial.len().saturating_add(extra);
        let mut sessions = HashSet::with_capacity(cap);
        let mut uid_pos = HashMap::with_capacity(cap);
        for (pos, tab) in initial.iter().enumerate() {
            if tab.kind == TabKind::Session {
                sessions.insert((&tab.server, tab.id.as_str()));
            }
            uid_pos.entry(tab.uid_str()).or_insert(pos);
        }
        Self { sessions, uid_pos }
    }

    fn has_session(&self, server: &'a ServerKey, id: &'a str) -> bool {
        self.sessions.contains(&(server, id))
    }

    fn insert_index(&self, after_uids: &[String], orig_index: usize, len: usize) -> usize {
        for after in after_uids {
            if let Some(&pos) = self.uid_pos.get(after.as_str()) {
                return pos;
            }
        }
        orig_index.min(len)
    }

    fn record_insert(&mut self, at: usize, tab: &'a Tab) {
        for pos in self.uid_pos.values_mut() {
            if *pos >= at {
                *pos += 1;
            }
        }
        self.uid_pos.entry(tab.uid_str()).and_modify(|p| *p = (*p).min(at)).or_insert(at);
        if tab.kind == TabKind::Session {
            self.sessions.insert((&tab.server, tab.id.as_str()));
        }
    }
}

/// Merges `pending` detached tabs in reverse order into `current` at their anchored positions,
/// skipping sessions already open. Uses a borrowed SipHash index for multi-tab merges beyond
/// `INDEX_THRESHOLD` and keeps single-tab merges free of hash-map allocations.
pub(super) fn merge_pending_tabs<'a>(
    current: &'a [Tab],
    pending: &[(&'a ClosedTab, &'a [String])],
) -> Vec<Tab> {
    let mut merged = Vec::with_capacity(current.len().saturating_add(pending.len()));
    merged.extend_from_slice(current);
    let mut index = (pending.len() > 1
        && (pending.len() > INDEX_THRESHOLD || current.len() > INDEX_THRESHOLD))
        .then(|| TabMergeIndex::new(current, pending.len()));
    for &(entry, after_uids) in pending.iter().rev() {
        let already = match &index {
            Some(idx) => idx.has_session(&entry.tab.server, entry.tab.id.as_str()),
            None => has_session_tab(&merged, &entry.tab.server, &entry.tab.id),
        };
        if !already {
            let at = match &index {
                Some(idx) => idx.insert_index(after_uids, entry.index, merged.len()),
                None => anchored_insert_index(&merged, after_uids, entry.index),
            };
            merged.insert(at, entry.tab.clone());
            if let Some(idx) = &mut index {
                idx.record_insert(at, &entry.tab);
            }
        }
    }
    merged
}

/// Owned SipHash index tracking open session tabs and earliest UID positions while restoring
/// deleted tabs into `App::tabs`.
pub(super) struct RestoreTabIndex {
    sessions: HashMap<ServerKey, HashSet<String>>,
    uid_pos: HashMap<String, usize>,
}

impl RestoreTabIndex {
    pub(super) fn for_restore(initial: &[Tab], pending_len: usize) -> Option<Self> {
        if pending_len <= 1 || (pending_len <= INDEX_THRESHOLD && initial.len() <= INDEX_THRESHOLD) {
            return None;
        }
        let mut sessions: HashMap<ServerKey, HashSet<String>> = HashMap::new();
        let mut uid_pos = HashMap::with_capacity(initial.len().saturating_add(pending_len));
        for (pos, tab) in initial.iter().enumerate() {
            if tab.kind == TabKind::Session {
                sessions.entry(tab.server.clone()).or_default().insert(tab.id.clone());
            }
            uid_pos.entry(tab.uid()).or_insert(pos);
        }
        Some(Self { sessions, uid_pos })
    }

    pub(super) fn has_session(&self, server: &ServerKey, id: &str) -> bool {
        self.sessions.get(server).is_some_and(|ids| ids.contains(id))
    }

    pub(super) fn insert_index(&self, after_uids: &[String], orig_index: usize, len: usize) -> usize {
        for after in after_uids {
            if let Some(&pos) = self.uid_pos.get(after.as_str()) {
                return pos;
            }
        }
        orig_index.min(len)
    }

    pub(super) fn record_insert(&mut self, at: usize, tab: &Tab, uid: &str) {
        for pos in self.uid_pos.values_mut() {
            if *pos >= at {
                *pos += 1;
            }
        }
        self.uid_pos.entry(uid.to_owned()).and_modify(|p| *p = (*p).min(at)).or_insert(at);
        if tab.kind == TabKind::Session {
            self.sessions.entry(tab.server.clone()).or_default().insert(tab.id.clone());
        }
    }

    pub(super) fn refresh_positions(&mut self, tabs: &[Tab], tab: &Tab) {
        self.uid_pos.clear();
        for (pos, item) in tabs.iter().enumerate() {
            self.uid_pos.entry(item.uid()).or_insert(pos);
        }
        if tab.kind == TabKind::Session {
            self.sessions.entry(tab.server.clone()).or_default().insert(tab.id.clone());
        }
    }
}

/// Owned SipHash index of remaining non-draft open tabs whose session ID appears in `gone`.
pub(super) struct RemainingOpenTabs {
    by_server: HashMap<ServerKey, HashSet<String>>,
    by_id: HashSet<String>,
}

impl RemainingOpenTabs {
    pub(super) fn for_closed(tabs: &[Tab], closed_len: usize, gone: &StrLookup<'_>) -> Option<Self> {
        if closed_len <= INDEX_THRESHOLD || tabs.len() <= INDEX_THRESHOLD {
            return None;
        }
        let mut by_server: HashMap<ServerKey, HashSet<String>> = HashMap::new();
        let mut by_id = HashSet::new();
        for tab in tabs {
            if !tab.is_draft() && gone.contains(&tab.id) {
                by_server.entry(tab.server.clone()).or_default().insert(tab.id.clone());
                by_id.insert(tab.id.clone());
            }
        }
        Some(Self { by_server, by_id })
    }

    pub(super) fn has_on_server(&self, server: &ServerKey, id: &str) -> bool {
        self.by_server.get(server).is_some_and(|ids| ids.contains(id))
    }

    pub(super) fn has_any(&self, id: &str) -> bool {
        self.by_id.contains(id)
    }
}

/// Drops `sids` from the side-panel slot when any entry matches, leaving the slot untouched
/// otherwise so `Tracked` invalidations stay unchanged on sessions without side panels.
pub(super) fn prune_side_sessions(s: &mut App, sids: &[String]) {
    let Some(side) = s.kernel.slots.try_untracked(&crate::panels::SIDE) else {
        return;
    };
    let lookup = StrLookup::for_len(sids, side.closed_order.len().saturating_add(side.adding.len()));
    let has_match = sids
        .iter()
        .any(|sid| side.sessions.contains_key(sid) || side.shared_mounted.contains(sid))
        || side.closed_order.iter().any(|id| lookup.contains(id))
        || side.adding.iter().any(|n| lookup.contains(&n.session_id));
    if !has_match {
        return;
    }
    let side = s.kernel.slots.get_mut(&crate::panels::SIDE);
    for sid in sids {
        side.sessions.remove(sid);
        side.shared_mounted.remove(sid);
    }
    side.closed_order.retain(|id| !lookup.contains(id));
    side.adding.retain(|n| !lookup.contains(&n.session_id));
}
