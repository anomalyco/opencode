//! Pinned sessions in the shared sidebar. The window's own list (`tabs::pins`) stays what rows and
//! menus read; this carries its edits to the shared one, and the shared one's changes to it.

use std::collections::BTreeMap;

use opencode_kit::servers::ServerKey;
use opencode_sidebar::{Change, Item};

use super::{Joined, Shared, with_shared};
use crate::App;
use crate::tabs::pins::{self, PinRef};

const FACT: &str = "pin";

impl Shared {
    /// Every server's pinned sessions, in the sidebar's order.
    fn pins(&self) -> Vec<Item> {
        let mut list = Vec::new();
        for (server, joined) in &self.servers {
            list.extend(opencode_sidebar::items(server.as_str(), &joined.shown(), FACT));
        }
        opencode_sidebar::sort(&mut list);
        list
    }

    /// Puts the sessions of followed servers in the order of `wanted`, pinning the new ones.
    fn arrange_pins(&mut self, list: &[Item], wanted: &[PinRef], now: i64) {
        let wanted: Vec<(&str, &str)> = wanted.iter().filter(|r| self.servers.contains_key(&r.server)).map(|r| (r.server.as_str(), r.session_id.as_str())).collect();
        let mut changes: BTreeMap<String, Vec<Change>> = BTreeMap::new();
        for item in opencode_sidebar::arrange(list, &wanted) {
            let Some(joined) = self.servers.get(&ServerKey::new(&item.server)) else { continue };
            let change = opencode_sidebar::put(&joined.shown(), &item.id, FACT, &item.order, now);
            changes.entry(item.server).or_default().push(change);
        }
        for (server, changes) in changes {
            self.edit(&ServerKey::new(&server), changes);
        }
    }
}

fn pinned(s: &App) -> Vec<PinRef> {
    pins::state(s).doc.refs().cloned().collect()
}

/// The shared pins as the window's, with `kept` ones it doesn't hold beside the pin they were
/// beside in `mine`.
fn merge(shared: &[Item], mine: &[PinRef], kept: impl Fn(&PinRef) -> bool) -> Vec<PinRef> {
    let mut result: Vec<PinRef> = shared.iter().map(|item| PinRef::new(ServerKey::new(&item.server), item.id.as_str())).collect();
    for (at, pin) in mine.iter().enumerate() {
        if result.contains(pin) || !kept(pin) {
            continue;
        }
        let place = |other: &PinRef| result.iter().position(|r| r == other);
        let after = mine[..at].iter().rev().find_map(place).map(|i| i + 1);
        let before = || mine[at + 1..].iter().find_map(place);
        let index = after.or_else(before).unwrap_or(result.len());
        result.insert(index, pin.clone());
    }
    result
}

/// The window is about to change its pins: the ones it has now, up to date. None when they don't
/// sync.
pub fn before(s: &mut App) -> Option<Vec<PinRef>> {
    super::follow(s);
    with_shared(|_| ())?;
    Some(pinned(s))
}

/// The window changed its pins, which were `before`.
pub fn changed(s: &App, before: &[PinRef]) {
    let after = pinned(s);
    let now = *s.now_ms;
    with_shared(|shared| {
        let mut list = shared.pins();
        for pin in before {
            if after.contains(pin) {
                continue;
            }
            let Some(joined) = shared.servers.get(&pin.server) else { continue };
            let change = opencode_sidebar::take_back(&joined.shown(), &pin.session_id, FACT, now);
            shared.edit(&pin.server, vec![change]);
            list.retain(|item| item.server != pin.server.as_str() || item.id != pin.session_id);
        }
        shared.arrange_pins(&list, &after, now);
    });
}

/// The first time `server` is followed: pins of it that the shared sidebar knows nothing of go in.
/// One that another app unpinned stays unpinned.
pub(super) fn join(s: &mut App, server: ServerKey, now: i64) {
    // The window's stored pins may not be read yet.
    s.hydrate_deferred_launch();
    let mine = pinned(s);
    with_shared(|shared| {
        let Some(copy) = shared.links.iter().find(|l| l.key == server).and_then(|l| l.space.copy()) else { return };
        let copy = copy.clone();
        let unknown = |pin: &PinRef| pin.server == server && !copy.entries.contains_key(&opencode_sidebar::session_key(&pin.session_id, FACT));
        let missing: Vec<PinRef> = mine.iter().filter(|pin| unknown(pin)).cloned().collect();
        shared.servers.insert(server.clone(), Joined { copy, waiting: Vec::new() });
        shared.version += 1;
        let list = shared.pins();
        let wanted = merge(&list, &mine, |pin| missing.contains(pin));
        shared.arrange_pins(&list, &wanted, now);
    });
}

/// Shows the shared pins in the window. Pins of a server that isn't followed stay, in place.
/// Whether anything changed.
pub(super) fn follow(s: &mut App) -> bool {
    // As in `join`: pins not read yet would be lost.
    s.hydrate_deferred_launch();
    let mine = pinned(s);
    let next = with_shared(|shared| (!shared.servers.is_empty()).then(|| merge(&shared.pins(), &mine, |pin| !shared.servers.contains_key(&pin.server))));
    let Some(Some(next)) = next else { return false };
    pins::follow(s, next)
}