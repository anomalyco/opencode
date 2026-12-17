//! Server listing reconciliation (`refit`), initial bind, sidecar move, and window-close teardown.

#![forbid(unsafe_code)]

use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;

use super::{Listed, Listing, Meta, listed, new_half, own_server, set_sidecar, with_server};
use crate::App;
use crate::windows::peer;

/// The listing changed: halves of servers no longer listed, or listed anew, go (their tabs stay,
/// as Desktop keeps a tab while its server is away); listed servers the window has no half of
/// get one.
pub(super) fn refit(s: &mut App) -> bool {
    // A server signed out has no connection: windows hold an offline half of it.
    let listed: Vec<Listed> = listed().into_iter().filter(|l| !l.signed_out).collect();
    let stale = |key: &ServerKey, meta: &Meta| match listed.iter().find(|l| l.key == *key) {
        Some(l) => {
            meta.base != l.server.base
                || meta.auth.as_deref() != l.server.auth_header()
                || matches!(meta.listing, Listing::Listed(a) if a != l.attempt)
        }
        None => meta.listing != Listing::Unlisted,
    };
    let gone: Vec<(ServerKey, String)> = s
        .checkout
        .slot
        .parked
        .iter()
        .filter(|(k, m, _)| stale(k, m))
        .map(|(k, m, _)| (k.clone(), m.base.clone()))
        .collect();
    let mut changed = !gone.is_empty();
    for (key, old_base) in gone {
        with_server(s, &key, peer::leave_server);
        s.checkout.slot.parked.retain(|(k, ..)| *k != key);
        s.checkout.state_untracked().snap_stamps.forget(&key);
        let _ = super::snap::prune_closed_for_server(s, &key);
        s.launch.forget(key.as_str());
        s.services.server_links.forget(key.as_str());
        s.forget_server_caches(&key, &old_base);
    }
    let key = s.checkout.slot.active.clone();
    let probing_own = key.is_sidecar()
        && !super::super::local_server_disabled()
        && matches!(
            s.launch.phase(key.as_str()),
            Some(crate::launch::Phase::Probing { .. })
        );
    let active_stale = stale(&key, &s.checkout.slot.meta);
    let deferred = probing_own && active_stale;
    if !probing_own && active_stale {
        let old_base = s.checkout.slot.meta.base.clone();
        // The same server under a new listing (it signed us out, moved, or took us back): what the
        // window read of it stays on screen in the new half, rather than blanking until it reloads.
        let kept = peer::reading(s);
        peer::leave_and_touch_server(s);
        let (meta, mut half) = new_half(s, &key, false);
        half.swap(s);
        peer::keep_reading(s, kept);
        s.launch.shown_read = None;
        s.checkout.slot.meta = meta;
        s.checkout.state_untracked().snap_stamps.forget(&key);
        peer::enter(s);
        s.forget_server_caches(&key, &old_base);
        changed = true;
    }
    if !deferred
        && let Some(l) = listed.iter().find(|l| l.key == key)
        && s.checkout.slot.meta.listing != Listing::Listed(l.attempt)
    {
        s.checkout.slot.meta.listing = Listing::Listed(l.attempt);
        changed = true;
    }
    for l in &listed {
        #[cfg(target_arch = "wasm32")]
        if !l.key.is_sidecar()
            && listed
                .iter()
                .any(|o| o.key.is_sidecar() && super::super::registry::same_server_endpoint(&o.server, &l.server))
        {
            continue;
        }
        if l.key != s.checkout.slot.active && !s.checkout.slot.parked.iter().any(|(k, ..)| *k == l.key) {
            let (meta, mut half) = new_half(s, &l.key, true);
            half.media.park();
            s.checkout.slot.parked.push((l.key.clone(), meta, half));
            changed = true;
        }
    }
    for (k, meta, _) in &mut s.checkout.slot.parked {
        if let Some(l) = listed.iter().find(|l| l.key == *k) && meta.listing != Listing::Listed(l.attempt) {
            meta.listing = Listing::Listed(l.attempt);
            changed = true;
        }
    }
    if !deferred || changed {
        s.checkout.touch();
    }
    !deferred
}

fn apply_server_meta(s: &mut App, server: &Server) {
    s.checkout.slot.meta.base = server.base.clone();
    s.checkout.slot.meta.auth = server.auth_header().map(str::to_owned);
    s.checkout.touch();
}

/// The window starts on the app's own server (`App::load_live`): `server`, or where an earlier
/// window's launch found it.
pub fn bind(s: &mut App, server: Server) -> Server {
    let server = own_server().unwrap_or(server);
    apply_server_meta(s, &server);
    set_sidecar(&server);
    server
}

/// The app's own server moved (`service.json` named another port): the checked-out half follows
/// it without starting again.
pub fn moved(s: &mut App, server: &Server) {
    if s.checkout.slot.active.is_sidecar() {
        apply_server_meta(s, server);
    }
    set_sidecar(server);
}

/// The window closes: it leaves every server's copy, which the other windows and the runtime keep.
pub fn leave_all(s: &mut App) {
    for key in s.checkout.keys() {
        with_server(s, &key, peer::leave_server);
    }
}