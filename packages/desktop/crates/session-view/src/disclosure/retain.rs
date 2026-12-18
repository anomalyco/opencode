//! Conservative maintenance retention and owner-local heap accounting for [`super::Disclosures`].
//!
//! Runs on the 5-minute `Maintenance` / `Rest` pass: prunes closed/settled disclosures
//! ([`Disclosure::Shut`]) and settled fold-mask tracks owned exclusively by sessions outside the
//! kept set while never touching open, animating, shutting, unowned, shared (forked), or
//! kept-session disclosures.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::PoisonError;

use super::{Disclosure, Disclosures};

#[inline]
fn has_map_slack(len: usize, cap: usize) -> bool {
    (len == 0 && cap > 0) || cap > len.max(16).saturating_mul(2)
}

#[inline]
fn shrink_map_slack<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>) {
    if map.is_empty() {
        if map.capacity() > 0 {
            map.shrink_to_fit();
        }
    } else if map.capacity() > map.len().max(16).saturating_mul(2) {
        let len = map.len();
        map.shrink_to(len);
    }
}

pub(super) fn has_prunable_maintenance(d: &Disclosures, keep: &dyn Fn(&str) -> bool) -> bool {
    if d.2.has_prunable(keep, &d.0, d.3.has_timed()) || has_map_slack(d.0.len(), d.0.capacity()) {
        return true;
    }
    if d.0.iter().any(|(k, state)| {
        matches!(state, Disclosure::Shut) && d.2.owner_of(k).is_some_and(|o| o.is_prunable(keep))
    }) {
        return true;
    }
    d.1.try_lock().is_ok_and(|masks| {
        masks.has_prunable_settled(&d.0, |k| d.2.owner_of(k).is_none_or(|o| !o.is_prunable(keep)))
    })
}

pub(super) fn prune_maintenance(d: &mut Disclosures, keep: &dyn Fn(&str) -> bool) -> bool {
    let settled_timed = d.2.settle_evicted(keep, &mut d.0, &d.1, &mut d.3);
    let before_map = d.0.len();
    d.0.retain(|k, state| {
        !(matches!(state, Disclosure::Shut)
            && d.2.owner_of(k).is_some_and(|o| o.is_prunable(keep)))
    });
    let removed_map = d.0.len() != before_map;
    if removed_map {
        d.2.note_mutation();
    }
    shrink_map_slack(&mut d.0);

    let removed_masks = d
        .1
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .prune_settled(&d.0, |k| d.2.owner_of(k).is_none_or(|o| !o.is_prunable(keep)));

    let removed_scope = d.2.retain_sessions(keep);
    settled_timed || removed_map || removed_masks || removed_scope
}

pub(super) fn estimated_bytes(d: &Disclosures) -> usize {
    let map_table = d
        .0
        .capacity()
        .saturating_mul(size_of::<String>() + size_of::<Disclosure>() + 1);
    let map_entries = d.0.iter().fold(map_table, |acc, (k, state)| {
        let extra = match state {
            Disclosure::OpeningTail { session, .. } | Disclosure::SettlingTail { session, .. } => session.len(),
            Disclosure::Open | Disclosure::Opening { .. } | Disclosure::Shut | Disclosure::Shutting { .. } => 0,
        };
        acc.saturating_add(k.capacity()).saturating_add(extra)
    });
    let masks = d.1.try_lock().map_or(0, |store| store.estimated_bytes());
    let scope = d.2.estimated_bytes();
    map_entries.saturating_add(masks).saturating_add(scope)
}