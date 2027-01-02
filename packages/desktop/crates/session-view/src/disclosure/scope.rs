//! Per-session disclosure mutation stamps and transition helpers so toggling a disclosure in
//! one tab invalidates only that session's memoized timeline region and height scan, never
//! unrelated resident tabs.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::ops::Bound;
use std::sync::Arc;

use opencode_ui::virtual_key::with_stack_key_parts;
use rune::machine::Effects;

use super::retain::{has_slack, shrink_map_slack, shrink_vec_slack};
use super::{DIFF_GAP_PREFIX, Disclosure, Effect, Event, entry_hash};

const SHELL_TAG: &str = ":sh:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StateKind { Open, Opening, OpeningTail, SettlingTail, Shut, Shutting }

impl StateKind {
    #[inline]
    fn of(state: &Disclosure) -> Self {
        match state {
            Disclosure::Open => Self::Open,
            Disclosure::Opening { .. } => Self::Opening,
            Disclosure::OpeningTail { .. } => Self::OpeningTail,
            Disclosure::SettlingTail { .. } => Self::SettlingTail,
            Disclosure::Shut => Self::Shut,
            Disclosure::Shutting { .. } => Self::Shutting,
        }
    }
    #[inline]
    fn is_open(self) -> bool { matches!(self, Self::Open | Self::Opening | Self::OpeningTail | Self::SettlingTail) }
    #[inline]
    fn is_shutting(self) -> bool { matches!(self, Self::Shutting) }
    #[inline]
    fn is_settling(self) -> bool { matches!(self, Self::SettlingTail) }
    #[inline]
    fn is_active(self) -> bool { !matches!(self, Self::Shut) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IndexEntry { kind: StateKind, hash: u64 }

enum ShellSlot<'a> { Single(&'a str), Multi }

#[inline]
pub(super) fn is_file_diff_key(key: &str) -> bool { !key.starts_with(DIFF_GAP_PREFIX) && key.contains("/file:") }

fn classify_shell_key(key: &str) -> Option<ShellSlot<'_>> {
    let first = key.find(SHELL_TAG)?;
    // Step past `:sh` (3 bytes) so overlapping `:sh:sh:` segments share their middle `:`.
    if key[first + SHELL_TAG.len() - 1..].contains(SHELL_TAG) {
        return Some(ShellSlot::Multi);
    }
    let sid = &key[first + SHELL_TAG.len()..];
    (!sid.is_empty()).then_some(ShellSlot::Single(sid))
}

#[inline]
fn swap_remove_key(keys: &mut Vec<String>, key: &str) {
    if let Some(pos) = keys.iter().position(|k| k.as_str() == key) { keys.swap_remove(pos); }
}

#[inline]
fn adjust_count(count: &mut usize, was: bool, now: bool) {
    if now && !was {
        *count += 1;
    } else if was && !now {
        *count = count.saturating_sub(1);
    }
}

#[inline]
fn with_prefix_parts<R>(a: &str, b: &str, c: &str, f: impl FnOnce(&str) -> R) -> R {
    if b.is_empty() && c.is_empty() { return f(a); }
    with_stack_key_parts(&[a, b, c], f)
}

/// Ordered secondary index and incremental counters kept in sync with [`super::Disclosures`].
///
/// `shell_keys` intentionally uses SipHash (`std::collections::HashMap`) because `shell_id`
/// suffixes come from server/session data; keys containing multiple `:sh:` segments (including
/// overlapping `:sh:sh:`) spill into `multi_shell_keys` so one key never causes quadratic storage.
#[derive(Clone, Debug, Default)]
pub(super) struct DisclosureIndex {
    entries: BTreeMap<String, IndexEntry>,
    shell_keys: HashMap<String, Vec<String>>,
    multi_shell_keys: Vec<String>,
    pub(super) open_count: usize,
    pub(super) shutting_count: usize,
    pub(super) active_script_files: usize,
    pub(super) settling_file_diffs: usize,
    pub(super) file_diff_stamp: u64,
}

impl DisclosureIndex {
    pub(super) fn set_state(&mut self, key: &str, state: &Disclosure) {
        let kind = StateKind::of(state);
        if let Some(slot) = self.entries.get_mut(key) {
            if slot.kind == kind { return; }
            let prev = *slot;
            let next = IndexEntry { kind, hash: entry_hash(key, state) };
            *slot = next;
            self.apply_delta(key, Some(prev), Some(next));
            return;
        }
        let next = IndexEntry { kind, hash: entry_hash(key, state) };
        self.entries.insert(key.to_owned(), next);
        self.apply_delta(key, None, Some(next));
    }

    fn remove(&mut self, key: &str) {
        if let Some(prev) = self.entries.remove(key) {
            self.apply_delta(key, Some(prev), None);
        }
    }

    fn apply_delta(&mut self, key: &str, prev: Option<IndexEntry>, next: Option<IndexEntry>) {
        let was_open = prev.is_some_and(|e| e.kind.is_open());
        let now_open = next.is_some_and(|e| e.kind.is_open());
        adjust_count(&mut self.open_count, was_open, now_open);
        if now_open && !was_open {
            self.add_shell_key(key);
        } else if was_open && !now_open {
            self.remove_shell_key(key);
        }
        adjust_count(&mut self.shutting_count, prev.is_some_and(|e| e.kind.is_shutting()), next.is_some_and(|e| e.kind.is_shutting()));
        if !is_file_diff_key(key) { return; }
        if let Some(old) = prev {
            self.file_diff_stamp = self.file_diff_stamp.wrapping_sub(old.hash);
        }
        if let Some(cur) = next {
            self.file_diff_stamp = self.file_diff_stamp.wrapping_add(cur.hash);
        }
        if key.contains("-file-") {
            adjust_count(&mut self.active_script_files, prev.is_some_and(|e| e.kind.is_active()), next.is_some_and(|e| e.kind.is_active()));
        }
        adjust_count(&mut self.settling_file_diffs, prev.is_some_and(|e| e.kind.is_settling()), next.is_some_and(|e| e.kind.is_settling()));
    }

    fn add_shell_key(&mut self, key: &str) {
        match classify_shell_key(key) {
            Some(ShellSlot::Single(sid)) => {
                if let Some(keys) = self.shell_keys.get_mut(sid) {
                    keys.push(key.to_owned());
                } else {
                    self.shell_keys.insert(sid.to_owned(), vec![key.to_owned()]);
                }
            }
            Some(ShellSlot::Multi) => self.multi_shell_keys.push(key.to_owned()),
            None => {}
        }
    }

    fn remove_shell_key(&mut self, key: &str) {
        match classify_shell_key(key) {
            Some(ShellSlot::Single(sid)) => {
                let empty = self.shell_keys.get_mut(sid).is_some_and(|keys| {
                    swap_remove_key(keys, key);
                    keys.is_empty()
                });
                if empty {
                    self.shell_keys.remove(sid);
                    if self.shell_keys.is_empty() { shrink_map_slack(&mut self.shell_keys); }
                }
            }
            Some(ShellSlot::Multi) => {
                swap_remove_key(&mut self.multi_shell_keys, key);
                if self.multi_shell_keys.is_empty() { shrink_vec_slack(&mut self.multi_shell_keys); }
            }
            None => {}
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.shell_keys.clear();
        shrink_map_slack(&mut self.shell_keys);
        self.multi_shell_keys.clear();
        shrink_vec_slack(&mut self.multi_shell_keys);
        (self.open_count, self.shutting_count, self.active_script_files, self.settling_file_diffs, self.file_diff_stamp) = (0, 0, 0, 0, 0);
    }

    fn prefix_range<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = (&'a String, &'a IndexEntry)> {
        self.entries
            .range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
            .take_while(move |(k, _)| k.starts_with(prefix))
    }

    pub(super) fn stamp_parts(&self, a: &str, b: &str, c: &str) -> u64 {
        if self.entries.is_empty() { return 0; }
        with_prefix_parts(a, b, c, |p| self.prefix_range(p).fold(0u64, |sum, (_, e)| sum.wrapping_add(e.hash)))
    }

    pub(super) fn any_shutting_parts(&self, a: &str, b: &str, c: &str) -> bool {
        if self.shutting_count == 0 { return false; }
        with_prefix_parts(a, b, c, |p| self.prefix_range(p).any(|(_, e)| e.kind.is_shutting()))
    }

    pub(super) fn any_settling_file_diff_parts(&self, a: &str, b: &str, c: &str) -> bool {
        if self.settling_file_diffs == 0 { return false; }
        with_prefix_parts(a, b, c, |p| self.prefix_range(p).any(|(k, e)| e.kind.is_settling() && is_file_diff_key(k)))
    }

    pub(super) fn has_open_prefix_parts(&self, a: &str, b: &str, c: &str) -> bool {
        if self.open_count == 0 { return false; }
        with_prefix_parts(a, b, c, |p| self.prefix_range(p).any(|(_, e)| e.kind.is_open()))
    }

    pub(super) fn any_open_shell_key(&self, shell_id: &str, mut pred: impl FnMut(&str) -> bool) -> bool {
        if shell_id.is_empty() || (self.shell_keys.is_empty() && self.multi_shell_keys.is_empty()) {
            return false;
        }
        if let Some(keys) = self.shell_keys.get(shell_id)
            && keys.iter().any(|k| pred(k.as_str()))
        {
            return true;
        }
        self.multi_shell_keys
            .iter()
            .any(|k| k.strip_suffix(shell_id).is_some_and(|head| head.ends_with(SHELL_TAG)) && pred(k.as_str()))
    }

    fn has_slack(&self) -> bool {
        has_slack(self.shell_keys.len(), self.shell_keys.capacity(), 16)
            || self.shell_keys.values().any(|keys| has_slack(keys.len(), keys.capacity(), 4))
            || has_slack(self.multi_shell_keys.len(), self.multi_shell_keys.capacity(), 4)
    }

    fn shrink_slack(&mut self) {
        for keys in self.shell_keys.values_mut() {
            shrink_vec_slack(keys);
        }
        shrink_map_slack(&mut self.shell_keys);
        shrink_vec_slack(&mut self.multi_shell_keys);
    }

    fn estimated_bytes(&self) -> usize {
        let entries_base = self.entries.len().saturating_mul(size_of::<String>() + size_of::<IndexEntry>());
        let entries = self.entries.keys().fold(entries_base, |acc, k| acc.saturating_add(k.capacity()));
        let shell_base = self.shell_keys.capacity().saturating_mul(size_of::<String>() + size_of::<Vec<String>>() + 1);
        let shell = self.shell_keys.iter().fold(shell_base, |acc, (sid, keys)| {
            let vec_base = keys.capacity().saturating_mul(size_of::<String>());
            let vec_bytes = keys.iter().fold(vec_base, |v, k| v.saturating_add(k.capacity()));
            acc.saturating_add(sid.capacity()).saturating_add(vec_bytes)
        });
        let multi_base = self.multi_shell_keys.capacity().saturating_mul(size_of::<String>());
        let multi = self.multi_shell_keys.iter().fold(multi_base, |acc, k| acc.saturating_add(k.capacity()));
        entries.saturating_add(shell).saturating_add(multi)
    }
}

/// Ownership of a disclosure key for per-session memo isolation and maintenance pruning.
///
/// Forked sessions share `tool:{id}` / `c-*` keys; touching a key under a second distinct
/// session promotes it to [`Owner::Shared`] so closing one session never prunes the other's
/// explicit override.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Owner {
    Single(String),
    Shared,
}

impl Owner {
    /// Whether this key belongs exclusively to one session outside `keep` (never true for
    /// [`Owner::Shared`]).
    #[inline]
    pub(super) fn is_prunable(&self, keep: &dyn Fn(&str) -> bool) -> bool {
        matches!(self, Self::Single(sid) if !keep(sid))
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct SessionScope {
    owners: HashMap<String, Owner>,
    session_revs: HashMap<String, u64>,
    pub(super) index: DisclosureIndex,
    global_rev: u64,
    all_rev: u64,
}

impl SessionScope {
    #[inline]
    pub(super) fn note_mutation(&mut self) {
        self.all_rev = self.all_rev.wrapping_add(1);
    }

    #[inline]
    fn bump_global(&mut self) {
        self.global_rev = self.global_rev.wrapping_add(1);
        self.note_mutation();
    }

    #[inline]
    fn bump_session(&mut self, sid: &str) {
        self.note_mutation();
        if let Some(rev) = self.session_revs.get_mut(sid) {
            *rev = rev.wrapping_add(1);
        } else {
            self.session_revs.insert(sid.to_owned(), 1);
        }
    }

    pub(super) fn note_key(&mut self, session: Option<&str>, key: &str, removed: bool) {
        match session {
            Some(sid) => {
                self.bump_session(sid);
                if removed {
                    match self.owners.remove(key) {
                        Some(Owner::Single(prev)) if prev != sid => self.bump_session(&prev),
                        Some(Owner::Shared) => self.bump_global(),
                        _ => {}
                    }
                } else {
                    match self.owners.get_mut(key) {
                        Some(Owner::Shared) => self.bump_global(),
                        Some(owner) => {
                            if matches!(owner, Owner::Single(prev) if prev != sid)
                                && let Owner::Single(old) = std::mem::replace(owner, Owner::Shared)
                            {
                                self.bump_session(&old);
                            }
                        }
                        None => {
                            self.owners.insert(key.to_owned(), Owner::Single(sid.to_owned()));
                        }
                    }
                }
            }
            None => {
                let owner = if removed {
                    self.owners.remove(key)
                } else {
                    self.owners.get(key).cloned()
                };
                match owner {
                    Some(Owner::Single(sid)) => self.bump_session(&sid),
                    Some(Owner::Shared) | None => self.bump_global(),
                }
            }
        }
    }

    pub(super) fn note_global(&mut self) {
        self.bump_global();
    }

    pub(super) fn prune_shut(&mut self, map: &mut HashMap<String, Disclosure>, keep: &dyn Fn(&str) -> bool) -> bool {
        let before = map.len();
        let owners = &self.owners;
        let index = &mut self.index;
        map.retain(|k, state| {
            if matches!(state, Disclosure::Shut) && owners.get(k).is_some_and(|o| o.is_prunable(keep)) {
                index.remove(k);
                return false;
            }
            true
        });
        map.len() != before
    }

    pub(super) fn retain_removed(&mut self, session: Option<&str>, removed: &[String]) {
        for key in removed {
            self.index.remove(key);
            self.note_key(session, key, true);
        }
        self.index.shrink_slack();
    }

    pub(super) fn clear(&mut self) {
        self.owners.clear();
        self.session_revs.clear();
        self.index.clear();
        self.bump_global();
    }

    #[inline]
    pub(super) fn stamp(&self, session: &str) -> (u64, u64) {
        (self.global_rev, self.session_revs.get(session).copied().unwrap_or(0))
    }

    #[inline]
    pub(super) fn mutation_rev(&self) -> u64 {
        self.all_rev
    }

    #[inline]
    pub(super) fn owner_of(&self, key: &str) -> Option<&Owner> {
        self.owners.get(key)
    }

    fn has_evicted_timed(&self, keep: &dyn Fn(&str) -> bool, map: &HashMap<String, Disclosure>) -> bool {
        map.iter().any(|(k, d)| match d {
            Disclosure::OpeningTail { session, .. } | Disclosure::SettlingTail { session, .. } => !keep(session),
            Disclosure::Opening { .. } | Disclosure::Shutting { .. } => matches!(self.owners.get(k), Some(Owner::Single(s)) if !keep(s)),
            Disclosure::Open | Disclosure::Shut => false,
        })
    }

    pub(super) fn has_session(&self, session: &str, map: &HashMap<String, Disclosure>, has_timed: bool) -> bool {
        self.session_revs.contains_key(session)
            || self.owners.iter().any(|(k, o)| {
                matches!(o, Owner::Single(s) if s == session)
                    && !matches!(map.get(k), Some(Disclosure::Shut))
            })
            || (has_timed && self.has_evicted_timed(&|s| s != session, map))
    }

    /// Settles in-flight `OpeningTail`/`SettlingTail`/`Shutting` disclosures owned by sessions
    /// outside `keep` so closing or hibernating a tab never leaves live timers or orphan `Shut` keys.
    pub(super) fn settle_evicted(
        &mut self,
        keep: &dyn Fn(&str) -> bool,
        map: &mut HashMap<String, Disclosure>,
        masks: &crate::fold::FoldMaskMap,
        timers: &mut super::timers::Timers,
    ) -> bool {
        if !timers.has_timed() {
            return false;
        }
        let (mut settled, mut shared_changed) = (false, false);
        let mut snapped_masks: Vec<String> = Vec::new();
        let owners = &self.owners;
        let index = &mut self.index;
        map.retain(|k, d| match d {
            Disclosure::OpeningTail { session, .. } | Disclosure::SettlingTail { session, .. }
                if !keep(session) =>
            {
                settled = true;
                if !matches!(owners.get(k), Some(Owner::Single(s)) if !keep(s)) {
                    shared_changed = true;
                }
                *d = Disclosure::Open;
                index.set_state(k, d);
                true
            }
            Disclosure::Opening { .. }
                if matches!(owners.get(k), Some(Owner::Single(s)) if !keep(s)) =>
            {
                settled = true;
                *d = Disclosure::Open;
                index.set_state(k, d);
                true
            }
            Disclosure::Shutting { default_open, .. }
                if matches!(owners.get(k), Some(Owner::Single(s)) if !keep(s)) =>
            {
                settled = true;
                snapped_masks.push(k.clone());
                if *default_open {
                    *d = Disclosure::Shut;
                    index.set_state(k, d);
                    true
                } else {
                    index.remove(k);
                    false
                }
            }
            _ => true,
        });
        if !settled {
            return false;
        }
        if shared_changed {
            self.bump_global();
        } else {
            self.note_mutation();
        }
        if !snapped_masks.is_empty() {
            let mut store = masks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for k in &snapped_masks {
                store.set(k, true, false);
            }
        }
        if map.is_empty() && map.capacity() > 0 {
            map.shrink_to_fit();
        }
        self.index.shrink_slack();
        timers.recompute(map);
        true
    }

    /// Drops `session`'s revision entry and non-`Shut` single-owner tags immediately on tab close,
    /// settling any in-flight animations and retaining `Shut` ownership tags until 5-minute
    /// `Maintenance` / `Rest` so `Disclosures::prune_maintenance` can reclaim closed disclosures.
    pub(super) fn forget_session(
        &mut self,
        session: &str,
        map: &mut HashMap<String, Disclosure>,
        masks: &crate::fold::FoldMaskMap,
        timers: &mut super::timers::Timers,
    ) {
        self.settle_evicted(&|s| s != session, map, masks, timers);
        let removed_rev = self.session_revs.remove(session).is_some();
        let before_owners = self.owners.len();
        self.owners.retain(|k, o| {
            !matches!(o, Owner::Single(s) if s == session)
                || matches!(map.get(k), Some(Disclosure::Shut))
        });
        if removed_rev && self.session_revs.is_empty() {
            self.session_revs.shrink_to_fit();
        }
        if self.owners.len() != before_owners && self.owners.is_empty() {
            self.owners.shrink_to_fit();
        }
    }

    pub(super) fn has_prunable(
        &self,
        keep: &dyn Fn(&str) -> bool,
        map: &HashMap<String, Disclosure>,
        has_timed: bool,
    ) -> bool {
        self.session_revs.keys().any(|s| !keep(s))
            || self.owners.values().any(|o| o.is_prunable(keep))
            || (has_timed && self.has_evicted_timed(keep, map))
            || has_slack(self.session_revs.len(), self.session_revs.capacity(), 16)
            || has_slack(self.owners.len(), self.owners.capacity(), 16)
            || self.index.has_slack()
    }

    pub(super) fn retain_sessions_with(
        &mut self,
        keep: &dyn Fn(&str) -> bool,
        map: &mut HashMap<String, Disclosure>,
        masks: &crate::fold::FoldMaskMap,
        timers: &mut super::timers::Timers,
    ) -> bool {
        let settled = self.settle_evicted(keep, map, masks, timers);
        self.retain_sessions(keep) || settled
    }

    pub(super) fn retain_sessions(&mut self, keep: &dyn Fn(&str) -> bool) -> bool {
        let before_revs = self.session_revs.len();
        self.session_revs.retain(|s, _| keep(s));
        shrink_map_slack(&mut self.session_revs);
        let before_owners = self.owners.len();
        self.owners.retain(|_, o| !o.is_prunable(keep));
        shrink_map_slack(&mut self.owners);
        self.index.shrink_slack();
        self.session_revs.len() != before_revs || self.owners.len() != before_owners
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        let owners_table = self
            .owners
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<Owner>() + 1);
        let owners = self.owners.iter().fold(owners_table, |acc, (k, o)| {
            let owner_cap = match o {
                Owner::Single(s) => s.capacity(),
                Owner::Shared => 0,
            };
            acc.saturating_add(k.capacity()).saturating_add(owner_cap)
        });
        let revs_table = self
            .session_revs
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<u64>() + 1);
        let revs = self
            .session_revs
            .keys()
            .fold(revs_table, |acc, k| acc.saturating_add(k.capacity()));
        owners.saturating_add(revs).saturating_add(self.index.estimated_bytes())
    }
}

fn clear_replaced(
    prev: Option<Disclosure>,
    scope: &SessionScope,
    owner: Option<&str>,
    key: &str,
    drop_contact: bool,
) -> Effects<Effect> {
    let session = match prev {
        Some(Disclosure::OpeningTail { session, .. } | Disclosure::SettlingTail { session, .. }) => Some(session),
        _ if drop_contact || matches!(prev, Some(Disclosure::Shutting { .. })) => owner
            .map(Arc::from)
            .or_else(|| match scope.owner_of(key) {
                Some(Owner::Single(sid)) => Some(Arc::from(sid.as_str())),
                _ => None,
            }),
        _ => None,
    };
    match session {
        Some(session) => Effects::one(Effect::ClearTail { session, group: key.to_owned(), drop_contact }),
        None => Effects::none(),
    }
}

fn settle_opening_tail(
    k: &str,
    d: &mut Disclosure,
    now: f64,
    index: &mut DisclosureIndex,
    effects: &mut Effects<Effect>,
) -> Option<(f64, Option<f64>)> {
    let Disclosure::OpeningTail { session, until, skip, end } = d else { return None };
    let (session, old_until, rise, skip, end) = (Arc::clone(session), *until, until.to_bits(), *skip, *end);
    let next_due = (skip > 0).then_some(now + 1e-3);
    if let Some(settle_until) = next_due {
        *d = Disclosure::SettlingTail { session: Arc::clone(&session), until: settle_until, end };
        effects.push(Effect::SettleTail { session, group: k.to_owned(), rise });
    } else {
        *d = Disclosure::Open;
        effects.push(Effect::ClearTail { session, group: k.to_owned(), drop_contact: false });
    }
    index.set_state(k, d);
    Some((old_until, next_due))
}

pub(super) fn step_map(
    map: &mut HashMap<String, Disclosure>,
    scope: &mut SessionScope,
    timers: &mut super::timers::Timers,
    owner: Option<&str>,
    key: &str,
    event: Event<'_>,
) -> Effects<Effect> {
    match event {
        Event::Open => {
            let prev = map.insert(key.to_owned(), Disclosure::Open);
            scope.index.set_state(key, &Disclosure::Open);
            let from_closed = matches!(prev, None | Some(Disclosure::Shut));
            let fx = clear_replaced(prev.clone(), scope, owner, key, from_closed);
            scope.note_key(owner, key, false);
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), None);
            fx
        }
        Event::OpenFold { until } => {
            let next = Disclosure::Opening { until };
            scope.index.set_state(key, &next);
            let prev = map.insert(key.to_owned(), next);
            let from_closed = matches!(prev, None | Some(Disclosure::Shut));
            let mut fx = clear_replaced(prev.clone(), scope, owner, key, from_closed);
            scope.note_key(owner, key, false);
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), Some(until));
            fx.push(Effect::WakeAt(until));
            fx
        }
        Event::SettleOpen => {
            if let Some(entry) = map.get_mut(key)
                && let Disclosure::Opening { until } = *entry
            {
                *entry = Disclosure::Open;
                scope.index.set_state(key, entry);
                scope.note_key(owner, key, false);
                timers.on_replace(Some(until), None);
            }
            Effects::none()
        }
        Event::OpenTail { session, until, skip, end } => {
            let sid: Arc<str> = Arc::from(session);
            scope.note_key(owner.or(Some(session)), key, false);
            let next = Disclosure::OpeningTail { session: Arc::clone(&sid), until, skip, end };
            scope.index.set_state(key, &next);
            let prev = map.insert(key.to_owned(), next);
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), Some(until));
            let mut fx = clear_replaced(prev, scope, Some(session), key, false);
            if !is_file_diff_key(key) {
                fx.push(Effect::StartTail { session: sid, group: key.to_owned() });
            }
            fx.push(Effect::WakeAt(until));
            fx
        }
        Event::SettleTail { now } => {
            let mut fx = Effects::none();
            if let Some(entry) = map.get_mut(key)
                && let Some((old_until, next_due)) = settle_opening_tail(key, entry, now, &mut scope.index, &mut fx)
            {
                scope.note_key(owner, key, false);
                timers.on_replace(Some(old_until), next_due);
                if let Some(due) = next_due {
                    fx.push(Effect::WakeAt(due));
                }
            }
            fx
        }
        Event::Shut { default_open: true } => {
            let prev = map.insert(key.to_owned(), Disclosure::Shut);
            scope.index.set_state(key, &Disclosure::Shut);
            let fx = clear_replaced(prev.clone(), scope, owner, key, true);
            scope.note_key(owner, key, false);
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), None);
            fx
        }
        Event::Shut { default_open: false } | Event::Forget => {
            let prev = map.remove(key);
            let fx = clear_replaced(prev.clone(), scope, owner, key, true);
            if prev.is_some() {
                scope.index.remove(key);
                scope.note_key(owner, key, true);
                timers.on_replace(prev.as_ref().and_then(Disclosure::due), None);
            }
            fx
        }
        Event::Fold { until, default_open } => {
            let (skip, end) = match map.get(key) {
                Some(Disclosure::OpeningTail { skip, end, .. } | Disclosure::Shutting { skip, end, .. }) => (*skip, *end),
                _ => (0, 0),
            };
            let next = Disclosure::Shutting { until, default_open, skip, end };
            scope.index.set_state(key, &next);
            let prev = map.insert(key.to_owned(), next);
            let mut fx = clear_replaced(prev.clone(), scope, owner, key, false);
            scope.note_key(owner, key, false);
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), Some(until));
            fx.push(Effect::WakeAt(until));
            fx
        }
        Event::Tick { now } => {
            let mut effects = Effects::none();
            let mut changed: Vec<(String, bool)> = Vec::new();
            let mut remaining_timed = 0usize;
            let mut next_due: Option<f64> = None;
            let owners = &scope.owners;
            let index = &mut scope.index;
            map.retain(|k, d| {
                let keep = match d {
                    Disclosure::Opening { until } if *until <= now + 1e-9 => {
                        *d = Disclosure::Open;
                        index.set_state(k, d);
                        changed.push((k.clone(), false));
                        true
                    }
                    Disclosure::OpeningTail { until, .. } if *until <= now + 1e-9 => {
                        changed.push((k.clone(), false));
                        settle_opening_tail(k, d, now, index, &mut effects);
                        true
                    }
                    Disclosure::SettlingTail { session, until, .. } if *until <= now + 1e-9 => {
                        let session = Arc::clone(session);
                        *d = Disclosure::Open;
                        index.set_state(k, d);
                        changed.push((k.clone(), false));
                        effects.push(Effect::ClearTail { session, group: k.clone(), drop_contact: false });
                        true
                    }
                    Disclosure::Shutting { until, default_open, .. } if *until <= now + 1e-9 => {
                        if let Some(Owner::Single(sid)) = owners.get(k) {
                            effects.push(Effect::ClearTail {
                                session: Arc::from(sid.as_str()),
                                group: k.clone(),
                                drop_contact: true,
                            });
                        }
                        changed.push((k.clone(), !*default_open));
                        if *default_open {
                            *d = Disclosure::Shut;
                            index.set_state(k, d);
                            true
                        } else {
                            index.remove(k);
                            false
                        }
                    }
                    _ => true,
                };
                if keep && let Some(due) = d.due() {
                    remaining_timed += 1;
                    next_due = Some(next_due.map_or(due, |cur| cur.min(due)));
                }
                keep
            });
            timers.set_exact(remaining_timed, next_due);
            for (k, removed) in changed {
                scope.note_key(None, &k, removed);
            }
            if let Some(due) = next_due {
                effects.push(Effect::WakeAt(due));
            }
            effects
        }
    }
}