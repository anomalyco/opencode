//! Per-session disclosure mutation stamps and transition helpers so toggling a disclosure in
//! one tab invalidates only that session's memoized timeline region and height scan, never
//! unrelated resident tabs.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::Arc;

use rune::machine::Effects;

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
    owners: HashMap<String, Owner>,
    session_revs: HashMap<String, u64>,
    global_rev: u64,
}

impl SessionScope {
    #[inline]
    fn bump_session(&mut self, sid: &str) {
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
                        Some(Owner::Shared) => {
                            self.global_rev = self.global_rev.wrapping_add(1);
                        }
                        _ => {}
                    }
                } else {
                    match self.owners.get_mut(key) {
                        Some(Owner::Shared) => {
                            self.global_rev = self.global_rev.wrapping_add(1);
                        }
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
                    Some(Owner::Shared) | None => {
                        self.global_rev = self.global_rev.wrapping_add(1);
                    }
                }
            }
        }
    }

    pub(super) fn note_global(&mut self) {
        self.global_rev = self.global_rev.wrapping_add(1);
    }

    pub(super) fn retain_removed(&mut self, session: Option<&str>, removed: &[String]) {
        for key in removed {
            self.note_key(session, key, true);
        }
    }

    pub(super) fn clear(&mut self) {
        self.owners.clear();
        self.session_revs.clear();
        self.global_rev = self.global_rev.wrapping_add(1);
    }

    #[inline]
    pub(super) fn stamp(&self, session: &str) -> (u64, u64) {
        (self.global_rev, self.session_revs.get(session).copied().unwrap_or(0))
    }

    #[inline]
    pub(super) fn owner_of(&self, key: &str) -> Option<&Owner> {
        self.owners.get(key)
    }

    pub(super) fn has_session(&self, session: &str, map: &HashMap<String, Disclosure>) -> bool {
        self.session_revs.contains_key(session)
            || self.owners.iter().any(|(k, o)| {
                matches!(o, Owner::Single(s) if s == session)
                    && !matches!(map.get(k), Some(Disclosure::Shut))
            })
    }

    /// Drops `session`'s revision entry and non-`Shut` single-owner tags immediately on tab close,
    /// retaining `Shut` ownership tags until 5-minute `Maintenance` / `Rest` so
    /// `Disclosures::prune_maintenance` can reclaim closed disclosures for evicted sessions.
    pub(super) fn forget_session(&mut self, session: &str, map: &HashMap<String, Disclosure>) {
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

    pub(super) fn has_prunable(&self, keep: &dyn Fn(&str) -> bool) -> bool {
        let slack = |len: usize, cap: usize| (len == 0 && cap > 0) || cap > len.max(16).saturating_mul(2);
        self.session_revs.keys().any(|s| !keep(s))
            || self.owners.values().any(|o| o.is_prunable(keep))
            || slack(self.session_revs.len(), self.session_revs.capacity())
            || slack(self.owners.len(), self.owners.capacity())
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

fn clear_replaced(prev: Option<Disclosure>, key: &str) -> Effects<Effect> {
    match prev {
        Some(Disclosure::OpeningTail { session, .. }) => {
            Effects::one(Effect::ClearTail { session, group: key.to_owned() })
        }
        _ => Effects::none(),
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
            scope.note_key(owner, key, false);
            let prev = map.insert(key.to_owned(), Disclosure::Open);
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), None);
            clear_replaced(prev, key)
        }
        Event::OpenTail { session, until, skip } => {
            scope.note_key(owner.or(Some(session)), key, false);
            let prev = map.insert(
                key.to_owned(),
                Disclosure::OpeningTail { session: Arc::from(session), until, skip },
            );
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), Some(until));
            let mut fx = clear_replaced(prev, key);
            fx.push(Effect::WakeAt(until));
            fx
        }
        Event::Shut { default_open: true } => {
            scope.note_key(owner, key, false);
            let prev = map.insert(key.to_owned(), Disclosure::Shut);
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), None);
            clear_replaced(prev, key)
        }
        Event::Shut { default_open: false } | Event::Forget => {
            let prev = map.remove(key);
            if prev.is_some() {
                scope.note_key(owner, key, true);
                timers.on_replace(prev.as_ref().and_then(Disclosure::due), None);
            }
            clear_replaced(prev, key)
        }
        Event::Fold { until, default_open } => {
            let skip = match map.get(key) {
                Some(Disclosure::OpeningTail { skip, .. } | Disclosure::Shutting { skip, .. }) => *skip,
                _ => 0,
            };
            scope.note_key(owner, key, false);
            let prev = map.insert(key.to_owned(), Disclosure::Shutting { until, default_open, skip });
            timers.on_replace(prev.as_ref().and_then(Disclosure::due), Some(until));
            let mut fx = clear_replaced(prev, key);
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
                    Disclosure::OpeningTail { session, until, skip } if *until <= now + 1e-9 => {
                        let (session, rise, skip) = (Arc::clone(session), until.to_bits(), *skip);
                        changed.push((k.clone(), false));
                        if skip > 0 {
                            *d = Disclosure::SettlingTail { until: now + 1e-3 };
                            effects.push(Effect::SettleTail { session, group: k.clone(), rise });
                        } else {
                            *d = Disclosure::Open;
                            effects.push(Effect::ClearTail { session, group: k.clone() });
                        }
                        true
                    }
                    Disclosure::SettlingTail { until } if *until <= now + 1e-9 => {
                        *d = Disclosure::Open;
                        changed.push((k.clone(), false));
                        true
                    }
                    Disclosure::Shutting { until, default_open, .. } if *until <= now + 1e-9 => {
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