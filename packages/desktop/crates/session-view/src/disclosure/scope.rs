//! Per-session disclosure mutation stamps and transition helpers so toggling a disclosure in
//! one tab invalidates only that session's memoized timeline region and height scan, never
//! unrelated resident tabs.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::Arc;

use rune::machine::Effects;
use rustc_hash::FxHashMap;

use super::{Disclosure, Effect, Event};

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
    owners: FxHashMap<String, Owner>,
    session_revs: FxHashMap<String, u64>,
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

    pub(super) fn retain_removed(&mut self, session: Option<&str>, removed: &[String]) {
        for key in removed {
            self.note_key(session, key, true);
        }
    }

    pub(super) fn clear(&mut self) {
        self.owners.clear();
        self.session_revs.clear();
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
        map.retain(|k, d| match d {
            Disclosure::OpeningTail { session, .. } | Disclosure::SettlingTail { session, .. }
                if !keep(session) =>
            {
                settled = true;
                if !matches!(owners.get(k), Some(Owner::Single(s)) if !keep(s)) {
                    shared_changed = true;
                }
                *d = Disclosure::Open;
                true
            }
            Disclosure::Opening { .. }
                if matches!(owners.get(k), Some(Owner::Single(s)) if !keep(s)) =>
            {
                settled = true;
                *d = Disclosure::Open;
                true
            }
            Disclosure::Shutting { default_open, .. }
                if matches!(owners.get(k), Some(Owner::Single(s)) if !keep(s)) =>
            {
                settled = true;
                snapped_masks.push(k.clone());
                if *default_open {
                    *d = Disclosure::Shut;
                    true
                } else {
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
        let slack = |len: usize, cap: usize| (len == 0 && cap > 0) || cap > len.max(16).saturating_mul(2);
        self.session_revs.keys().any(|s| !keep(s))
            || self.owners.values().any(|o| o.is_prunable(keep))
            || (has_timed && self.has_evicted_timed(keep, map))
            || slack(self.session_revs.len(), self.session_revs.capacity())
            || slack(self.owners.len(), self.owners.capacity())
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
        if self.session_revs.is_empty() {
            if self.session_revs.capacity() > 0 {
                self.session_revs.shrink_to_fit();
            }
        } else if self.session_revs.capacity() > self.session_revs.len().max(16).saturating_mul(2) {
            self.session_revs.shrink_to(self.session_revs.len());
        }
        let before_owners = self.owners.len();
        self.owners.retain(|_, o| !o.is_prunable(keep));
        if self.owners.is_empty() {
            if self.owners.capacity() > 0 {
                self.owners.shrink_to_fit();
            }
        } else if self.owners.capacity() > self.owners.len().max(16).saturating_mul(2) {
            self.owners.shrink_to(self.owners.len());
        }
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
        owners.saturating_add(revs)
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
            let from_closed = matches!(prev, None | Some(Disclosure::Shut));
            let fx = clear_replaced(prev.clone(), scope, owner, key, from_closed);
            scope.note_key(owner, key, false);
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), None);
            fx
        }
        Event::OpenFold { until } => {
            let prev = map.insert(key.to_owned(), Disclosure::Opening { until });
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
                scope.note_key(owner, key, false);
                timers.on_replace(Some(until), None);
            }
            Effects::none()
        }
        Event::OpenTail { session, until, skip, end } => {
            let sid: Arc<str> = Arc::from(session);
            scope.note_key(owner.or(Some(session)), key, false);
            let prev = map.insert(
                key.to_owned(),
                Disclosure::OpeningTail { session: Arc::clone(&sid), until, skip, end },
            );
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), Some(until));
            let mut fx = clear_replaced(prev, scope, Some(session), key, false);
            fx.push(Effect::StartTail { session: sid, group: key.to_owned() });
            fx.push(Effect::WakeAt(until));
            fx
        }
        Event::Shut { default_open: true } => {
            let prev = map.insert(key.to_owned(), Disclosure::Shut);
            let fx = clear_replaced(prev.clone(), scope, owner, key, true);
            scope.note_key(owner, key, false);
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), None);
            fx
        }
        Event::Shut { default_open: false } | Event::Forget => {
            let prev = map.remove(key);
            let fx = clear_replaced(prev.clone(), scope, owner, key, true);
            if prev.is_some() {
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
            let prev = map.insert(key.to_owned(), Disclosure::Shutting { until, default_open, skip, end });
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
            map.retain(|k, d| {
                let keep = match d {
                    Disclosure::Opening { until } if *until <= now + 1e-9 => {
                        *d = Disclosure::Open;
                        changed.push((k.clone(), false));
                        true
                    }
                    Disclosure::OpeningTail { session, until, skip, end } if *until <= now + 1e-9 => {
                        let (session, rise, skip, end) = (Arc::clone(session), until.to_bits(), *skip, *end);
                        changed.push((k.clone(), false));
                        if skip > 0 {
                            *d = Disclosure::SettlingTail { session: Arc::clone(&session), until: now + 1e-3, end };
                            effects.push(Effect::SettleTail { session, group: k.clone(), rise });
                        } else {
                            *d = Disclosure::Open;
                            effects.push(Effect::ClearTail { session, group: k.clone(), drop_contact: false });
                        }
                        true
                    }
                    Disclosure::SettlingTail { session, until, .. } if *until <= now + 1e-9 => {
                        let session = Arc::clone(session);
                        *d = Disclosure::Open;
                        changed.push((k.clone(), false));
                        effects.push(Effect::ClearTail { session, group: k.clone(), drop_contact: false });
                        true
                    }
                    Disclosure::Shutting { until, default_open, .. } if *until <= now + 1e-9 => {
                        if let Some(Owner::Single(sid)) = scope.owner_of(k) {
                            effects.push(Effect::ClearTail {
                                session: Arc::from(sid.as_str()),
                                group: k.clone(),
                                drop_contact: true,
                            });
                        }
                        changed.push((k.clone(), !*default_open));
                        if *default_open {
                            *d = Disclosure::Shut;
                            true
                        } else {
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