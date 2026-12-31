//! Server listing reconciliation (`refit`), initial bind, sidecar move, and window-close teardown.

#![forbid(unsafe_code)]

use std::collections::HashSet;

use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;

use super::super::host::ServerRuntimeHost;
use super::{INDEX_THRESHOLD, Listed, Listing, Meta, key_index, listed, new_half, own_server, set_sidecar};

/// The listing changed: halves of servers no longer listed, or listed anew, go (their tabs stay,
/// as Desktop keeps a tab while its server is away); listed servers the window has no half of
/// get one.
pub(super) fn refit(host: &mut dyn ServerRuntimeHost) -> bool {
    // A server signed out has no connection: windows hold an offline half of it.
    let listed: Vec<Listed> = listed().into_iter().filter(|l| !l.signed_out).collect();
    let listed_idx = (listed.len() > INDEX_THRESHOLD).then(|| key_index(&listed, |l| l.key.clone()));
    let find_listed = |key: &ServerKey| match &listed_idx {
        Some(map) => map.get(key).and_then(|&idx| listed.get(idx)),
        None => listed.iter().find(|l| l.key == *key),
    };
    let stale = |key: &ServerKey, meta: &Meta| match find_listed(key) {
        Some(l) => {
            meta.base != l.server.base
                || meta.auth.as_deref() != l.server.auth_header()
                || matches!(meta.listing, Listing::Listed(a) if a != l.attempt)
        }
        None => meta.listing != Listing::Unlisted,
    };
    let gone: Vec<(ServerKey, String)> = host
        .checkout()
        .slot
        .parked
        .iter()
        .filter(|(k, m, _)| stale(k, m))
        .map(|(k, m, _)| (k.clone(), m.base.clone()))
        .collect();
    let mut changed = !gone.is_empty();
    for (key, old_base) in gone {
        host.leave_server_peer(&key);
        {
            let checkout = host.checkout_mut();
            checkout.slot.parked.retain(|(k, ..)| *k != key);
            checkout.state_untracked().snap_stamps.forget(&key);
        }
        let _ = super::snap::prune_closed_for_server(host, &key);
        host.forget_parked_server(&key, &old_base);
    }
    let key = host.checkout().slot.active.clone();
    let probing_own = key.is_sidecar()
        && !super::super::local_server_disabled()
        && host.launch_is_probing(key.as_str());
    let active_stale = stale(&key, &host.checkout().slot.meta);
    let deferred = probing_own && active_stale;
    if !probing_own && active_stale {
        let old_base = host.checkout().slot.meta.base.clone();
        // The same server under a new listing (it signed us out, moved, or took us back): what the
        // window read of it stays on screen in the new half, rather than blanking until it reloads.
        let kept = host.peer_reading();
        host.peer_leave_and_touch_server();
        let (meta, mut half) = new_half(host, &key, false);
        half.swap(host);
        host.peer_keep_reading(kept);
        host.clear_launch_shown_read();
        {
            let checkout = host.checkout_mut();
            checkout.slot.meta = meta;
            checkout.state_untracked().snap_stamps.forget(&key);
        }
        host.peer_enter();
        host.forget_server_caches(&key, &old_base);
        changed = true;
    }
    if !deferred
        && let Some(l) = find_listed(&key)
        && host.checkout().slot.meta.listing != Listing::Listed(l.attempt)
    {
        host.checkout_mut().slot.meta.listing = Listing::Listed(l.attempt);
        changed = true;
    }
    let mut parked_keys: Option<HashSet<ServerKey>> = {
        let parked = &host.checkout().slot.parked;
        (listed.len() > 1 && (listed.len() > INDEX_THRESHOLD || parked.len() > INDEX_THRESHOLD)).then(|| {
            let mut set = HashSet::with_capacity(parked.len().max(listed.len()));
            set.extend(parked.iter().map(|(k, ..)| k.clone()));
            set
        })
    };
    for l in &listed {
        #[cfg(target_arch = "wasm32")]
        if !l.key.is_sidecar()
            && listed
                .iter()
                .any(|o| o.key.is_sidecar() && super::super::registry::same_server_endpoint(&o.server, &l.server))
        {
            continue;
        }
        let missing = {
            let slot = &host.checkout().slot;
            l.key != slot.active
                && match &parked_keys {
                    Some(set) => !set.contains(&l.key),
                    None => !slot.parked.iter().any(|(k, ..)| *k == l.key),
                }
        };
        if missing {
            let (meta, mut half) = new_half(host, &l.key, true);
            half.park_media();
            host.checkout_mut().slot.parked.push((l.key.clone(), meta, half));
            host.restore_saved_list(&l.key);
            if let Some(set) = &mut parked_keys {
                set.insert(l.key.clone());
            }
            changed = true;
        }
    }
    for (k, meta, _) in &mut host.checkout_mut().slot.parked {
        if let Some(l) = find_listed(k) && meta.listing != Listing::Listed(l.attempt) {
            meta.listing = Listing::Listed(l.attempt);
            changed = true;
        }
    }
    if !deferred || changed {
        host.checkout().touch();
    }
    !deferred
}

fn apply_server_meta(host: &mut dyn ServerRuntimeHost, server: &Server) {
    let checkout = host.checkout_mut();
    checkout.slot.meta.base = server.base.clone();
    checkout.slot.meta.auth = server.auth_header().map(str::to_owned);
    checkout.touch();
}

/// The window starts on the app's own server (`App::load_live`): `server`, or where an earlier
/// window's launch found it.
pub(in super::super) fn bind_host(host: &mut dyn ServerRuntimeHost, server: Server) -> Server {
    let server = own_server().unwrap_or(server);
    apply_server_meta(host, &server);
    set_sidecar(&server);
    server
}

/// The app's own server moved (`service.json` named another port): the checked-out half follows
/// it without starting again.
pub(in super::super) fn moved_host(host: &mut dyn ServerRuntimeHost, server: &Server) {
    if host.checkout().slot.active.is_sidecar() {
        apply_server_meta(host, server);
    }
    set_sidecar(server);
}

/// The window closes: it leaves every server's copy, which the other windows and the runtime keep.
pub(in super::super) fn leave_all_host(host: &mut dyn ServerRuntimeHost) {
    let keys = host.checkout().keys();
    for key in keys {
        host.leave_server_peer(&key);
    }
}
