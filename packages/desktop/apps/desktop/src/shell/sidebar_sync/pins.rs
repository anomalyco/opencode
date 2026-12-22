//! Pinned sessions in the shared sidebar. The window's own list (`tabs::pins`) stays what rows and
//! menus read; this carries its edits to the shared one, and the shared one's changes to it.

use opencode_kit::servers::ServerKey;
use opencode_sidebar::{Item, PIN};

use super::lists::merge;
use super::with_shared;
use crate::App;
use crate::tabs::pins::{self, PinRef};

fn pinned(s: &App) -> Vec<PinRef> {
    pins::state(s).doc.refs().cloned().collect()
}

fn refs(list: &[Item]) -> Vec<PinRef> {
    list.iter().map(|item| PinRef::new(ServerKey::new(&item.server), item.id.as_str())).collect()
}

fn pairs(pins: &[PinRef]) -> Vec<(&str, &str)> {
    pins.iter().map(|pin| (pin.server.as_str(), pin.session_id.as_str())).collect()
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
        let mut list = shared.list(PIN);
        for pin in before {
            if after.contains(pin) {
                continue;
            }
            let Some(joined) = shared.servers.get(&pin.server) else { continue };
            let change = PIN.take_back(&joined.shown(), &pin.session_id, now);
            shared.edit(&pin.server, vec![change]);
            list.retain(|item| item.server != pin.server.as_str() || item.id != pin.session_id);
        }
        shared.arrange(PIN, &list, &pairs(&after), now);
    });
}

/// The first time `server` is followed: pins of it that the shared sidebar knows nothing of go in.
/// One that another app unpinned stays unpinned.
pub(super) fn join(s: &App, server: &ServerKey, now: i64) {
    let mine = pinned(s);
    with_shared(|shared| {
        let list = shared.list(PIN);
        let wanted = merge(refs(&list), &mine, |pin| pin.server == *server && !shared.knows(server, PIN, &pin.session_id));
        shared.arrange(PIN, &list, &pairs(&wanted), now);
    });
}

/// Shows the shared pins in the window. Pins of a server that isn't followed stay, in place.
/// Whether anything changed.
pub(super) fn follow(s: &mut App) -> bool {
    let mine = pinned(s);
    let next = with_shared(|shared| (!shared.servers.is_empty()).then(|| merge(refs(&shared.list(PIN)), &mine, |pin| !shared.servers.contains_key(&pin.server))));
    let Some(Some(next)) = next else { return false };
    pins::follow(s, next)
}
