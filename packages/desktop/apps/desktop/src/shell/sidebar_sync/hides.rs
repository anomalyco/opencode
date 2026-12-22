//! Hidden sessions in the shared sidebar. The app's own marks (`session_menu::preferences`) stay
//! what the lists read. Comparing them with what they last were finds every edit, wherever in the
//! app it was made.

use std::collections::BTreeMap;

use opencode_kit::servers::ServerKey;
use opencode_sidebar::Hide;

use super::with_shared;
use crate::App;
use crate::session_menu::preferences;

/// The app's own marks when they were last compared.
#[derive(Default)]
pub(super) struct Known {
    marks: BTreeMap<ServerKey, BTreeMap<String, Hide>>,
    generation: u64,
    /// The version of the shared sidebar they show.
    version: u64,
}

/// Carries what was hidden or shown again here since the last time to the shared sidebar.
pub(super) fn collect(now: i64) {
    let generation = preferences::current_generation();
    with_shared(|shared| {
        if shared.hides.generation == generation {
            return;
        }
        shared.hides.generation = generation;
        let servers: Vec<ServerKey> = shared.servers.keys().cloned().collect();
        for server in servers {
            let own = preferences::hides(&server);
            // At the start there is nothing to compare with: the shared ones decide.
            if let Some(before) = shared.hides.marks.insert(server.clone(), own.clone()) {
                shared.edit_hides(&server, &before, &own, now);
            }
        }
    });
}

impl super::Shared {
    fn edit_hides(&mut self, server: &ServerKey, before: &BTreeMap<String, Hide>, own: &BTreeMap<String, Hide>, now: i64) {
        let Some(joined) = self.servers.get(server) else { return };
        let entries = joined.shown();
        let mut changes = Vec::new();
        for (id, was) in before {
            if !own.contains_key(id) && !was.ran_out(now) {
                changes.push(opencode_sidebar::unhide(&entries, id, now));
            }
        }
        for (id, &hide) in own {
            if before.get(id) != Some(&hide) {
                changes.push(opencode_sidebar::hide(&entries, id, hide, now));
            }
        }
        if !changes.is_empty() {
            self.edit(server, changes);
        }
    }
}

/// The agent replied after `since`, which ended the hide of session `id`. The caller shows it.
pub fn replied(server: &ServerKey, id: &str, since: i64) {
    with_shared(|shared| {
        // Known now, so `collect` doesn't take it for someone showing the session again.
        if let Some(marks) = shared.hides.marks.get_mut(server) {
            marks.remove(id);
        }
        let change = shared.servers.get(server).and_then(|joined| opencode_sidebar::replied(&joined.shown(), id, since));
        if let Some(change) = change {
            shared.edit(server, vec![change]);
        }
    });
}

/// The first time `server` is followed: sessions hidden here that the shared sidebar knows nothing
/// of go in as hidden.
pub(super) fn join(server: &ServerKey, now: i64) {
    let own = preferences::hides(server);
    with_shared(|shared| {
        let Some(joined) = shared.servers.get(server) else { return };
        let missing = own.into_iter().filter(|(id, hide)| !hide.ran_out(now) && !opencode_sidebar::knows_hide(&joined.copy.entries, id)).collect();
        shared.edit_hides(server, &BTreeMap::new(), &missing, now);
    });
}

/// Hides what the shared sidebar hides, for every window. Whether anything changed.
pub(super) fn follow(s: &mut App, now: i64) -> bool {
    let next = with_shared(|shared| {
        if shared.hides.version == shared.version {
            return BTreeMap::new();
        }
        shared.hides.version = shared.version;
        shared.hides.marks = shared.servers.iter().map(|(server, joined)| (server.clone(), opencode_sidebar::hides(&joined.shown(), now))).collect();
        shared.hides.marks.clone()
    });
    let mut changed = false;
    for (server, hides) in next.unwrap_or_default() {
        changed |= preferences::hides_landed(s, &server, &hides);
    }
    if changed {
        with_shared(|shared| shared.hides.generation = preferences::current_generation());
    }
    changed
}
