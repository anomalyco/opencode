//! What waits for an answer: permission requests and forms. The server keeps both in memory by location, and one call
//! lists a location's, so the store keeps them the same way: one read covers every session that ever ran there, and
//! events keep it current until the connection drops.

use std::collections::HashMap;

use indexmap::IndexSet;
use opencode_api::generated::*;

use crate::core::{Asks, Effect, Ticket};
use crate::forms::GLOBAL;
use crate::location::Location;
use crate::reads::{LocationKey, ReadKey};
use crate::state::{Overlay, State};

/// A request that waits for an answer, and the location that holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct Waiting<T> {
    pub info: T,
    pub location: Location,
}

pub(crate) trait Ask: Clone {
    fn id(&self) -> &str;
    /// The session that asks, or [`GLOBAL`].
    fn owner(&self) -> &str;
}

impl Ask for PermissionRequest {
    fn id(&self) -> &str {
        &self.id.0
    }

    fn owner(&self) -> &str {
        self.session_id.as_str()
    }
}

impl Ask for FormInfo {
    fn id(&self) -> &str {
        &self.id.0
    }

    fn owner(&self) -> &str {
        &self.session_id
    }
}

/// Every waiting request of one kind: a handful, however many sessions there are. A request is known by its location
/// and ID: callers choose IDs, so two worktrees may each hold one under the same ID.
pub(crate) struct Pending<T> {
    list: Vec<Waiting<T>>,
    /// The read in flight per location, with what was asked and answered anywhere since it began, by [`key`]: a read
    /// names its location as the caller spells it, and only its answer says which events are about it.
    reads: HashMap<LocationKey, Overlay<Waiting<T>>>,
}

/// How an overlay names a request: its location and ID.
fn key(location: &Location, id: &str) -> String {
    format!("{}{id}", location.key())
}

fn is<T: Ask>(item: &Waiting<T>, location: &Location, id: &str) -> bool {
    item.location == *location && item.info.id() == id
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Self { list: Vec::new(), reads: HashMap::new() }
    }
}

impl<T: Ask> Pending<T> {
    pub(crate) fn of<'a>(&'a self, owner: &str) -> impl Iterator<Item = &'a Waiting<T>> {
        self.list.iter().filter(move |item| item.info.owner() == owner)
    }

    /// The sessions that wait.
    pub(crate) fn sessions(&self) -> IndexSet<&str> {
        self.list.iter().map(|item| item.info.owner()).filter(|owner| *owner != GLOBAL).collect()
    }

    /// Adds what an event asked; false when it waits already.
    pub(crate) fn add(&mut self, item: Waiting<T>) -> bool {
        for read in self.reads.values_mut() {
            read.record(&key(&item.location, item.info.id()), Some(item.clone()));
        }
        let known = self.list.iter().any(|old| is(old, &item.location, item.info.id()));
        if !known {
            self.list.push(item);
        }
        !known
    }

    /// Drops an answered request; false when it did not wait.
    pub(crate) fn remove(&mut self, location: &Location, id: &str) -> bool {
        for read in self.reads.values_mut() {
            read.record(&key(location, id), None);
        }
        let before = self.list.len();
        self.list.retain(|item| !is(item, location, id));
        self.list.len() != before
    }

    /// Where the request `id` of `owner` waits, when the event that settles it names no location.
    pub(crate) fn location(&self, owner: &str, id: &str) -> Option<&Location> {
        let found = self.list.iter().find(|item| item.info.owner() == owner && item.info.id() == id);
        found.map(|item| &item.location)
    }

    /// Drops everything of a deleted session.
    pub(crate) fn forget(&mut self, owner: &str) {
        self.list.retain(|item| item.info.owner() != owner);
    }

    /// Drops what `owner` asked anywhere but `directory`, where it moved: also from the answers of reads in flight.
    pub(crate) fn relocate(&mut self, owner: &str, directory: &str) {
        let moved: Vec<String> = self
            .list
            .iter()
            .filter(|item| item.info.owner() == owner && item.location.directory != directory)
            .map(|item| key(&item.location, item.info.id()))
            .collect();
        for read in self.reads.values_mut() {
            moved.iter().for_each(|moved| read.record(moved, None));
        }
        self.list.retain(|item| item.info.owner() != owner || item.location.directory == directory);
    }

    fn begin(&mut self, at: LocationKey, ticket: u64) {
        self.reads.insert(at, Overlay::new(ticket));
    }

    /// Ends the read `ticket` of `at`: what overtook it, while that read is still the current one.
    pub(crate) fn end(&mut self, at: LocationKey, ticket: u64) -> Option<Overlay<Waiting<T>>> {
        Overlay::take(&mut self.reads, &at, ticket)
    }

    /// Replaces what waits at `location` with the answer to its read and what overtook it, without the owners that are
    /// `gone`. The owners of what waited and waits there; `None` when the overlay overflowed.
    pub(crate) fn publish(
        &mut self,
        overtook: Overlay<Waiting<T>>,
        location: &Location,
        answer: Vec<T>,
        gone: impl Fn(&str) -> bool,
    ) -> Option<IndexSet<String>> {
        let answer = answer.into_iter().map(|info| Waiting { info, location: location.clone() }).collect();
        let mut answer = overtook.apply(answer, |item| key(&item.location, item.info.id()))?;
        answer.retain(|item| item.location == *location && !gone(item.info.owner()));
        let here = self.list.iter().filter(|item| item.location == *location);
        let owners = here.chain(&answer).map(|item| item.info.owner().to_owned()).collect();
        self.list.retain(|item| item.location != *location);
        self.list.append(&mut answer);
        Some(owners)
    }
}

impl State {
    /// Begins a read of the permission requests or forms of `ticket`'s location.
    pub(crate) fn begin_asks(&mut self, ticket: Ticket) -> Asks {
        let at = match ticket.key {
            ReadKey::Permissions(at) => {
                self.permissions.begin(at, ticket.token);
                at
            }
            ReadKey::Forms(at) => {
                self.forms.begin(at, ticket.token);
                at
            }
            _ => unreachable!("a read of what waits"),
        };
        Asks { ticket, at, location: self.read_location(at), started: self.deletion_epoch }
    }

    /// Where an event asked. The server names the location of every request.
    pub(crate) fn asked_at(&self, location: Option<&LocationRef>, owner: &str) -> Location {
        let known = || self.session(owner).map(|info| Location::from(&info.location));
        location.map(Location::from).or_else(known).unwrap_or_else(|| self.default_location().clone())
    }

    /// Where a settled request waited: the event's location, else where the store holds it, else where its owner is.
    pub(crate) fn settled_at<T: Ask>(
        &self,
        pending: &Pending<T>,
        location: Option<Location>,
        owner: &str,
        id: &str,
    ) -> Location {
        location.or_else(|| pending.location(owner, id).cloned()).unwrap_or_else(|| self.asked_at(None, owner))
    }

    /// Reads the first ancestor of the waiting session `owner` that is not loaded, itself included: a view finds the
    /// request through its family, and a family read lists direct children only.
    pub(crate) fn place(&self, owner: &str, effects: &mut Vec<Effect>) {
        let root = self.root(owner);
        if owner != GLOBAL && self.session(root).is_none() {
            effects.push(Effect::Session(SessionID::from(root)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Worktrees may hold requests under one ID: answering one keeps the other, and a moved session drops its own.
    #[test]
    fn requests_are_known_by_location_and_id() {
        let ask = |at: &str, owner: &str| {
            let info =
                PermissionRequest { id: PermissionID("per".into()), session_id: owner.into(), ..Default::default() };
            Waiting { info, location: Location::new(at) }
        };
        let mut pending = Pending::default();
        assert!(pending.add(ask("/a", "ses_a")) && pending.add(ask("/b", "ses_b")));
        assert!(pending.remove(&Location::new("/a"), "per") && pending.of("ses_b").count() == 1);
        pending.relocate("ses_b", "/c");
        assert_eq!(pending.of("ses_b").count(), 0);
    }
}
