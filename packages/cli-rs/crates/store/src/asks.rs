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

/// Every waiting request of one kind: a handful, however many sessions there are.
pub(crate) struct Pending<T> {
    list: Vec<Waiting<T>>,
    /// The read in flight per location, with what was asked and answered anywhere since it began: a read names its
    /// location as the caller spells it, and only its answer says which events are about it.
    reads: HashMap<LocationKey, Overlay<Waiting<T>>>,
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
            read.record(item.info.id(), Some(item.clone()));
        }
        let known = self.list.iter().any(|old| old.info.id() == item.info.id());
        if !known {
            self.list.push(item);
        }
        !known
    }

    /// Drops an answered request; false when it did not wait.
    pub(crate) fn remove(&mut self, id: &str) -> bool {
        for read in self.reads.values_mut() {
            read.record(id, None);
        }
        let before = self.list.len();
        self.list.retain(|item| item.info.id() != id);
        self.list.len() != before
    }

    /// Drops everything of a deleted session.
    pub(crate) fn forget(&mut self, owner: &str) {
        self.list.retain(|item| item.info.owner() != owner);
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
        let mut answer = overtook.apply(answer, |item| item.info.id())?;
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

    /// Reads the first ancestor of the waiting session `owner` that is not loaded, itself included: a view finds the
    /// request through its family, and a family read lists direct children only.
    pub(crate) fn place(&self, owner: &str, effects: &mut Vec<Effect>) {
        let root = self.root(owner);
        if owner != GLOBAL && self.session(root).is_none() {
            effects.push(Effect::Session(SessionID::from(root)));
        }
    }
}
