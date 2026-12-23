//! Hidden sessions in the shared sidebar. The app's own marks (`session_menu::preferences`) stay
//! what the lists read; this carries their edits to the shared ones, and the shared ones' changes
//! back.

use opencode_kit::servers::ServerKey;

use super::with_shared;
use crate::App;
use crate::session_menu::preferences;

/// Session `id` was hidden here, or shown again.
pub fn changed(s: &App, server: &ServerKey, id: &str) {
    let hide = preferences::hides(server).remove(id);
    let now = *s.now_ms;
    with_shared(|shared| {
        let Some(joined) = shared.servers.get(server) else { return };
        let entries = joined.shown();
        let change = match hide {
            Some(hide) => opencode_sidebar::hide(&entries, id, hide, now),
            None => opencode_sidebar::unhide(&entries, id, now),
        };
        shared.edit(server, vec![change]);
    });
}

/// The agent replied after `since`, which ended the hide of session `id`. The caller shows it.
pub fn replied(server: &ServerKey, id: &str, since: i64) {
    with_shared(|shared| {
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
        let entries = joined.shown();
        let missing = own.into_iter().filter(|(id, hide)| !hide.ran_out(now) && !opencode_sidebar::knows_hide(&entries, id));
        let changes = missing.map(|(id, hide)| opencode_sidebar::hide(&entries, &id, hide, now)).collect();
        shared.edit(server, changes);
    });
}

/// Hides what the shared sidebar hides. Whether anything changed.
pub(super) fn follow(s: &mut App, now: i64) -> bool {
    let servers = with_shared(|shared| {
        let hides = |(server, joined): (&ServerKey, &super::Joined)| (server.clone(), opencode_sidebar::hides(&joined.shown(), now));
        shared.servers.iter().map(hides).collect::<Vec<_>>()
    });
    let mut changed = false;
    for (server, hides) in servers.unwrap_or_default() {
        changed |= preferences::hides_landed(s, &server, &hides);
    }
    changed
}