//! What pins, projects and other ordered lists in the shared sidebar have in common.

use std::collections::BTreeMap;

use opencode_kit::servers::ServerKey;
use opencode_sidebar::{Change, Fact, Item};

use super::Shared;
use crate::tabs::pins::PinRef;

pub(super) fn refs(list: &[Item]) -> Vec<PinRef> {
    list.iter().map(|item| PinRef::new(ServerKey::new(&item.server), item.id.as_str())).collect()
}

pub(super) fn pairs(sessions: &[PinRef]) -> Vec<(&str, &str)> {
    sessions.iter().map(|session| (session.server.as_str(), session.session_id.as_str())).collect()
}

impl Shared {
    /// Every server's items of a list, in the sidebar's order.
    pub(super) fn list(&self, fact: Fact) -> Vec<Item> {
        let mut list = Vec::new();
        for (server, joined) in &self.servers {
            list.extend(fact.items(server.as_str(), &joined.shown()));
        }
        opencode_sidebar::sort(&mut list);
        list
    }

    /// Puts the items of followed servers in the order of `wanted` (server and ID), adding the new
    /// ones. `list` is the list as it is.
    pub(super) fn arrange(&mut self, fact: Fact, list: &[Item], wanted: &[(&str, &str)], now: i64) {
        let wanted: Vec<(&str, &str)> = wanted.iter().copied().filter(|(server, _)| self.servers.contains_key(&ServerKey::new(server))).collect();
        let mut changes: BTreeMap<String, Vec<Change>> = BTreeMap::new();
        for item in opencode_sidebar::arrange(list, &wanted) {
            let Some(joined) = self.servers.get(&ServerKey::new(&item.server)) else { continue };
            let change = fact.put(&joined.shown(), &item.id, &item.order, now);
            changes.entry(item.server).or_default().push(change);
        }
        for (server, changes) in changes {
            self.edit(&ServerKey::new(&server), changes);
        }
    }

    /// Takes a session off `list`, if it's on it.
    pub(super) fn take_back(&mut self, fact: Fact, list: &mut Vec<Item>, session: &PinRef, now: i64) {
        let Some(at) = list.iter().position(|item| item.server == session.server.as_str() && item.id == session.session_id) else { return };
        let Some(joined) = self.servers.get(&session.server) else { return };
        let change = fact.take_back(&joined.shown(), &session.session_id, now);
        self.edit(&session.server, vec![change]);
        list.remove(at);
    }

    /// Whether `server`'s shared sidebar has `fact` about `id`, even that it was taken back.
    pub(super) fn knows(&self, server: &ServerKey, fact: Fact, id: &str) -> bool {
        self.servers.get(server).is_some_and(|joined| joined.copy.entries.contains_key(&fact.key(id)))
    }
}

/// The `shared` list as the window's, with `kept` items it doesn't hold beside the one they were
/// beside in `mine`.
pub(super) fn merge<T: Clone + PartialEq>(shared: Vec<T>, mine: &[T], kept: impl Fn(&T) -> bool) -> Vec<T> {
    let mut result = shared;
    for (at, item) in mine.iter().enumerate() {
        if result.contains(item) || !kept(item) {
            continue;
        }
        let place = |other: &T| result.iter().position(|r| r == other);
        let after = mine[..at].iter().rev().find_map(place).map(|i| i + 1);
        let before = || mine[at + 1..].iter().find_map(place);
        let index = after.or_else(before).unwrap_or(result.len());
        result.insert(index, item.clone());
    }
    result
}
