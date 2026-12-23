//! Cross-window shown-session and active-server tracking so one window's memory sweeps or
//! background list trims never evict sessions or truncate servers live in a sibling window
//! (including Home, Draft tabs, Settings per-server pages, and open session tabs).

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;

use opencode_kit::servers::ServerKey;

#[cfg(not(target_arch = "wasm32"))]
use super::host::ShownContent;
use super::host::WindowsHost;
#[cfg(not(target_arch = "wasm32"))]
use super::life;
#[cfg(not(target_arch = "wasm32"))]
use super::registry::{OPEN, Open};

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// Nonzero revision assigned to `Open::shown_stamp` whenever a window's shown set is written
    /// (`0` stays reserved for freshly registered `Open` entries so re-registration always syncs).
    static NEXT_SHOWN_REV: Cell<u64> = const { Cell::new(1) };
}

#[cfg(not(target_arch = "wasm32"))]
fn next_shown_rev() -> u64 {
    NEXT_SHOWN_REV.with(|n| {
        let rev = n.get();
        n.set(rev.wrapping_add(1).max(1));
        rev
    })
}

/// Returns `Some(true)` if window `id` is freshly registered (`shown_stamp == 0`), `Some(false)`
/// if already synced, or `None` if `id` is not registered in `OPEN`.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_shown_fresh(id: &str) -> Option<bool> {
    OPEN.with(|o| o.borrow().iter().find(|w| w.id == id).map(|w| w.shown_stamp == 0))
}

/// Commits `reported`, `settings_open`, and optional updated `content` for registered window `id`.
#[cfg(not(target_arch = "wasm32"))]
pub fn apply_shown_update(id: &str, settings_open: bool, content: Option<ShownContent>) -> bool {
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let Some(w) = o.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        w.reported = true;
        w.settings_open = settings_open;
        if let Some(content) = content {
            w.shown_stamp = next_shown_rev();
            w.active_session = content.active_session;
            w.shown = content.shown;
            w.servers = content.servers;
        }
        true
    })
}

/// True when Settings (either inline or the dedicated popped-out Settings window) is currently
/// open in `host` or any other live window in this process.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn any_window_settings_open(host: &dyn WindowsHost) -> bool {
    host.settings_open() || host.window_snapshot().is_settings
}

/// True when Settings (either inline or the dedicated popped-out Settings window) is currently
/// open in `host` or any other live window in this process.
#[cfg(not(target_arch = "wasm32"))]
pub fn any_window_settings_open(host: &dyn WindowsHost) -> bool {
    host.settings_open()
        || host.window_snapshot().is_settings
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
pub fn other_windows_shown(_exclude_id: &str, _server: &ServerKey) -> Vec<String> {
    Vec::new()
}

/// Every session id open in a tab or active route of any OTHER open window on `server`.
#[cfg(not(target_arch = "wasm32"))]
pub fn other_windows_shown(exclude_id: &str, server: &ServerKey) -> Vec<String> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id)
            .flat_map(|w| w.shown.iter().filter(|(srv, _)| srv == server).map(|(_, sid)| sid.clone()))
            .collect()
    })
}

/// Whether any OTHER live window besides `exclude_id` currently references `server` in its open
/// tabs (including drafts), active route, Home/Settings foreground server, or checked-out server.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn other_windows_use_server(_exclude_id: &str, _server: &ServerKey) -> bool {
    false
}

/// Whether any OTHER live window besides `exclude_id` currently references `server` in its open
/// tabs (including drafts), active route, Home/Settings foreground server, or checked-out server.
/// On native targets `servers::runtime::same_peer_key` reduces to `ServerKey` equality.
#[cfg(not(target_arch = "wasm32"))]
pub fn other_windows_use_server(exclude_id: &str, server: &ServerKey) -> bool {
    OPEN.with(|o| {
        o.borrow().iter().any(|w| {
            w.id != exclude_id
                && w.life != life::Life::Kept
                && (w.servers.iter().any(|srv| srv == server) || w.shown.iter().any(|(srv, _)| srv == server))
        })
    })
}

/// Every session id open in a tab or active route of any OTHER live window, across all servers.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn other_windows_all_shown(_exclude_id: &str) -> Vec<String> {
    Vec::new()
}

/// Every session id open in a tab or active route of any OTHER live window, across all servers.
#[cfg(not(target_arch = "wasm32"))]
pub fn other_windows_all_shown(exclude_id: &str) -> Vec<String> {
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.id != exclude_id && w.life != life::Life::Kept)
            .flat_map(|w| w.shown.iter().map(|(_, sid)| sid.clone()))
            .collect()
    })
}

/// Best live main window (`Life::Open`) for `(server, session_id)`:
/// active route for `session_id`, active route for `root_session_id`, open tab for `session_id`,
/// open tab for `root_session_id`, `posting_window` if still a live main window, then the most
/// recently focused main window. Ties break by most recent focus, then window id.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn session_window(
    _server: &ServerKey,
    _session_id: &str,
    _root_session_id: &str,
    _posting_window: Option<&str>,
) -> Option<String> {
    None
}

/// Best live main window (`Life::Open`) for `(server, session_id)`; see the `wasm32` stub above
/// for the full ranking order.
#[cfg(not(target_arch = "wasm32"))]
pub fn session_window(
    server: &ServerKey,
    session_id: &str,
    root_session_id: &str,
    posting_window: Option<&str>,
) -> Option<String> {
    let has_root = !root_session_id.is_empty() && root_session_id != session_id;
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.life.saved())
            .max_by(|a, b| {
                let rank = |w: &Open| -> u8 {
                    if let Some((srv, sid)) = w.active_session.as_ref()
                        && srv == server
                    {
                        if sid == session_id {
                            return 5;
                        }
                        if has_root && sid == root_session_id {
                            return 4;
                        }
                    }
                    if w.shown.iter().any(|(srv, sid)| srv == server && sid == session_id) {
                        return 3;
                    }
                    if has_root && w.shown.iter().any(|(srv, sid)| srv == server && sid == root_session_id) {
                        return 2;
                    }
                    if posting_window == Some(w.id.as_str()) {
                        return 1;
                    }
                    0
                };
                rank(a)
                    .cmp(&rank(b))
                    .then_with(|| a.focused.cmp(&b.focused))
                    .then_with(|| a.id.cmp(&b.id))
            })
            .map(|w| w.id.clone())
    })
}

/// The window claiming a notification may differ from the one displaying its session.
#[cfg(not(target_arch = "wasm32"))]
pub fn session_focused(server: &ServerKey, session_id: &str) -> bool {
    OPEN.with_borrow(|windows| {
        windows.iter().any(|w| {
            w.has_focus && w.life.saved() && !w.settings_open
                && w.active_session.as_ref().is_some_and(|(srv, sid)| srv == server && sid == session_id)
        })
    })
}

/// Whether live window `window_id` currently routes or holds an open tab for `(server, session_id)`.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn window_shows_session(_window_id: &str, _server: &ServerKey, _session_id: &str) -> bool {
    false
}

/// Whether live window `window_id` currently routes or holds an open tab for `(server, session_id)`.
#[cfg(not(target_arch = "wasm32"))]
pub fn window_shows_session(window_id: &str, server: &ServerKey, session_id: &str) -> bool {
    OPEN.with(|o| {
        o.borrow().iter().any(|w| {
            w.id == window_id
                && w.life.saved()
                && (w.active_session.as_ref().is_some_and(|(srv, sid)| srv == server && sid == session_id)
                    || w.shown.iter().any(|(srv, sid)| srv == server && sid == session_id))
        })
    })
}

/// Every server key whose tab or active route in any live window currently shows `session`.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn session_shown_servers(_session: &str) -> Vec<ServerKey> {
    Vec::new()
}

/// Every server key whose tab or active route in any live window currently shows `session`.
#[cfg(not(target_arch = "wasm32"))]
pub fn session_shown_servers(session: &str) -> Vec<ServerKey> {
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
pub fn other_windows_all_shown_scoped(_exclude_id: &str) -> Vec<(ServerKey, String)> {
    Vec::new()
}

/// Every `(server, session_id)` open in a tab or active route of any OTHER live window.
#[cfg(not(target_arch = "wasm32"))]
pub fn other_windows_all_shown_scoped(exclude_id: &str) -> Vec<(ServerKey, String)> {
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
pub fn any_other_live_window(_exclude_id: &str) -> bool {
    false
}

/// Whether any OTHER live window besides `exclude_id` is currently open.
#[cfg(not(target_arch = "wasm32"))]
pub fn any_other_live_window(exclude_id: &str) -> bool {
    OPEN.with(|o| o.borrow().iter().any(|w| w.id != exclude_id && w.life != life::Life::Kept))
}
