//! Cross-window shown-session and active-server tracking so one window's memory sweeps or
//! background list trims never evict sessions or truncate servers live in a sibling window
//! (including Home, Draft tabs, Settings per-server pages, and open session tabs).

#[cfg(not(target_arch = "wasm32"))]
use super::{OPEN, life};
use crate::App;

/// Records the `(server, session_id)` entries and active servers this window holds in its open
/// tabs (including drafts), active route, and foreground Home/Settings server (plus its `Pages`
/// prefetch cache handle), so another window's `App::rest` or background list trim never evicts
/// sessions or truncates servers live here (no-op on single-window `wasm32`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn sync_shown(_s: &App) {}

/// Records the `(server, session_id)` entries and active servers this window holds in its open
/// tabs (including drafts), active route, and foreground Home/Settings server (plus its `Pages`
/// prefetch cache handle), so another window's `App::rest` or background list trim never evicts
/// sessions or truncates servers live here.
#[cfg(not(target_arch = "wasm32"))]
pub fn sync_shown(s: &App) {
    if s.window.id.is_empty() {
        return;
    }
    use std::hash::{DefaultHasher, Hash, Hasher};
    let desired = crate::servers::runtime::desired(s);
    let checked_out = s.checkout.active_untracked();
    let mut h = DefaultHasher::new();
    rune::Tracked::version(&s.tabs).hash(&mut h);
    rune::Tracked::version(&s.route).hash(&mut h);
    desired.as_str().hash(&mut h);
    checked_out.as_str().hash(&mut h);
    let stamp = h.finish().max(1);
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let Some(w) = o.iter_mut().find(|w| w.id == s.window.id) else {
            return;
        };
        w.reported = true;
        w.settings_open = s.settings_open() || s.window.is_settings();
        if !crate::servers::runtime::same_cache_refs(s, &w.pages) {
            w.pages = crate::servers::runtime::all_cache_refs(s);
        }
        if w.shown_stamp == stamp {
            return;
        }
        w.shown_stamp = stamp;
        w.shown.clear();
        w.servers.clear();
        let push_server = |servers: &mut Vec<opencode_kit::servers::ServerKey>,
                           srv: &opencode_kit::servers::ServerKey| {
            if !servers
                .iter()
                .any(|k| crate::servers::runtime::same_peer_key(k, srv))
            {
                servers.push(srv.clone());
            }
        };
        push_server(&mut w.servers, &desired);
        push_server(&mut w.servers, checked_out);
        for t in s.tabs.iter() {
            push_server(&mut w.servers, &t.server);
            if !t.is_draft() {
                w.shown.push((t.server.clone(), t.id.clone()));
            }
        }
        if let crate::Route::Session { server, id } = &*s.route {
            push_server(&mut w.servers, server);
            if !w.shown.iter().any(|(srv, sid)| srv == server && sid == id) {
                w.shown.push((server.clone(), id.clone()));
            }
        }
    });
}

/// True when Settings (either inline or the dedicated popped-out Settings window) is currently
/// open in `s` or any other live window in this process.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn any_window_settings_open(s: &App) -> bool {
    s.settings_open() || s.window.is_settings()
}

/// True when Settings (either inline or the dedicated popped-out Settings window) is currently
/// open in `s` or any other live window in this process.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn any_window_settings_open(s: &App) -> bool {
    s.settings_open()
        || s.window.is_settings()
        || OPEN.with(|o| {
            o.borrow()
                .iter()
                .any(|w| w.life != life::Life::Kept && (w.life.is_settings() || w.settings_open))
        })
}

/// True when any other open window was registered but has not yet completed its first turn and
/// reported its shown tabs/route.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn any_other_window_unreported(_exclude_id: &str) -> bool {
    false
}

/// True when any other open window was registered but has not yet completed its first turn and
/// reported its shown tabs/route.
#[cfg(not(target_arch = "wasm32"))]
pub fn any_other_window_unreported(exclude_id: &str) -> bool {
    OPEN.with(|o| o.borrow().iter().any(|w| w.id != exclude_id && !w.reported))
}

/// Every session id open in a tab or active route of any OTHER open window on `server`.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn other_windows_shown(
    _exclude_id: &str,
    _server: &opencode_kit::servers::ServerKey,
) -> Vec<String> {
    Vec::new()
}

/// Every session id open in a tab or active route of any OTHER open window on `server`.
#[cfg(not(target_arch = "wasm32"))]
pub fn other_windows_shown(
    exclude_id: &str,
    server: &opencode_kit::servers::ServerKey,
) -> Vec<String> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id)
            .flat_map(|w| {
                w.shown
                    .iter()
                    .filter(|(srv, _)| srv == server)
                    .map(|(_, sid)| sid.clone())
            })
            .collect()
    })
}

/// Whether any OTHER live window besides `exclude_id` currently references `server` in its open
/// tabs (including drafts), active route, Home/Settings foreground server, or checked-out server.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn other_windows_use_server(
    _exclude_id: &str,
    _server: &opencode_kit::servers::ServerKey,
) -> bool {
    false
}

/// Whether any OTHER live window besides `exclude_id` currently references `server` in its open
/// tabs (including drafts), active route, Home/Settings foreground server, or checked-out server.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn other_windows_use_server(
    exclude_id: &str,
    server: &opencode_kit::servers::ServerKey,
) -> bool {
    OPEN.with(|o| {
        o.borrow().iter().any(|w| {
            w.id != exclude_id
                && w.life != life::Life::Kept
                && (w
                    .servers
                    .iter()
                    .any(|srv| crate::servers::runtime::same_peer_key(srv, server))
                    || w.shown
                        .iter()
                        .any(|(srv, _)| crate::servers::runtime::same_peer_key(srv, server)))
        })
    })
}

/// Every session id open in a tab or active route of any OTHER live window, across all servers.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn other_windows_all_shown(_exclude_id: &str) -> Vec<String> {
    Vec::new()
}

/// Every session id open in a tab or active route of any OTHER live window, across all servers.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn other_windows_all_shown(exclude_id: &str) -> Vec<String> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && w.life != life::Life::Kept)
            .flat_map(|w| w.shown.iter().map(|(_, sid)| sid.clone()))
            .collect()
    })
}

/// Every server key whose tab or active route in any live window currently shows `session`.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn session_shown_servers(_session: &str) -> Vec<opencode_kit::servers::ServerKey> {
    Vec::new()
}

/// Every server key whose tab or active route in any live window currently shows `session`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn session_shown_servers(session: &str) -> Vec<opencode_kit::servers::ServerKey> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.life != life::Life::Kept)
            .flat_map(|w| w.shown.iter())
            .filter(|(_, sid)| sid == session)
            .map(|(srv, _)| srv.clone())
            .collect()
    })
}

/// Every `(server, session_id)` open in a tab or active route of any OTHER live window.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn other_windows_all_shown_scoped(
    _exclude_id: &str,
) -> Vec<(opencode_kit::servers::ServerKey, String)> {
    Vec::new()
}

/// Every `(server, session_id)` open in a tab or active route of any OTHER live window.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn other_windows_all_shown_scoped(
    exclude_id: &str,
) -> Vec<(opencode_kit::servers::ServerKey, String)> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && w.life != life::Life::Kept)
            .flat_map(|w| w.shown.iter().cloned())
            .collect()
    })
}

/// Whether any OTHER live window besides `exclude_id` is currently open.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn any_other_live_window(_exclude_id: &str) -> bool {
    false
}

/// Whether any OTHER live window besides `exclude_id` is currently open.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn any_other_live_window(exclude_id: &str) -> bool {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .any(|w| w.id != exclude_id && w.life != life::Life::Kept)
    })
}

/// Visits user message ids held by every OTHER open window's per-window `Pages` prefetch cache.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn visit_other_windows_cached_user_messages(_exclude_id: &str, _visit: &mut impl FnMut(&str)) {}

/// Visits user message ids held by every OTHER open window's per-window `Pages` prefetch cache.
#[cfg(not(target_arch = "wasm32"))]
pub fn visit_other_windows_cached_user_messages(exclude_id: &str, visit: &mut impl FnMut(&str)) {
    OPEN.with(|o| {
        for w in o.borrow().iter().filter(|w| w.id != exclude_id) {
            for cache in &w.pages {
                cache.visit_user_message_ids(visit);
            }
        }
    });
}

/// Whether any OTHER open window has an in-flight or unmerged `Pages` worker read.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn any_other_window_page_work_in_flight(_exclude_id: &str) -> bool {
    false
}

/// Whether any OTHER open window has an in-flight or unmerged `Pages` worker read.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn any_other_window_page_work_in_flight(exclude_id: &str) -> bool {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id)
            .flat_map(|w| w.pages.iter())
            .any(crate::session_pages::CacheRef::has_in_flight_work)
    })
}
