//! Cross-window shown-session and active-server tracking so one window's memory sweeps or
//! background list trims never evict sessions or truncate servers live in a sibling window
//! (including Home, Draft tabs, Settings per-server pages, and open session tabs).

#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;

#[cfg(not(target_arch = "wasm32"))]
use rune::Tracked;

#[cfg(not(target_arch = "wasm32"))]
use super::{FOCUSES, OPEN, life};
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::servers::runtime::{self, ShownStamp};

/// Records the `(server, session_id)` entries and active servers this window holds in its open
/// tabs (including drafts), active route, and foreground Home/Settings server (plus its `Pages`
/// prefetch cache handle), so another window's `App::rest` or background list trim never evicts
/// sessions or truncates servers live here (no-op on single-window `wasm32`).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn sync_shown(_s: &App) {}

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

/// Records the `(server, session_id)` entries and active servers this window holds in its open
/// tabs (including drafts), active route, and foreground Home/Settings server (plus its `Pages`
/// prefetch cache handle), so another window's `App::rest` or background list trim never evicts
/// sessions or truncates servers live here.
#[cfg(not(target_arch = "wasm32"))]
pub fn sync_shown(s: &App) {
    let win = Tracked::untracked(&s.window);
    if win.id.is_empty() {
        return;
    }
    let stamp = ShownStamp {
        window: (Tracked::id(&s.window), Tracked::version(&s.window)),
        tabs: (Tracked::id(&s.tabs), Tracked::version(&s.tabs)),
        desired: runtime::desired_stamp(s),
        checkout: (Tracked::id(s.checkout.tracked()), s.checkout.version()),
        swap_gen: runtime::swap_gen(),
        pages: (Tracked::id(&s.pages), Tracked::version(&s.pages)),
        // `windows::register` unconditionally calls `focused(id)`, bumping `FOCUSES` whenever an
        // `Open` entry is replaced with a fresh `reported: false, shown_stamp: 0` record.
        focus_gen: FOCUSES.with(Cell::get),
    };
    let slot = s.kernel.slots.try_untracked(&runtime::TURN_STAMP);
    let prev = slot.and_then(|c| c.shown.get());
    if prev == Some(stamp) {
        return;
    }
    let pages_changed = prev.is_none_or(|p| {
        p.window != stamp.window
            || p.pages != stamp.pages
            || p.checkout != stamp.checkout
            || p.swap_gen != stamp.swap_gen
    });
    let content_changed = prev.is_none_or(|p| {
        p.window != stamp.window
            || p.tabs != stamp.tabs
            || p.desired != stamp.desired
            || p.checkout != stamp.checkout
            || p.swap_gen != stamp.swap_gen
    });
    let focus_changed = prev.is_some_and(|p| p.focus_gen != stamp.focus_gen);
    // Compute `desired` outside the `OPEN` borrow so `OPEN` is never held across server-runtime reads.
    let desired = (content_changed || focus_changed).then(|| runtime::desired(s));
    let checked_out = s.checkout.active_untracked();
    let updated = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let Some(w) = o.iter_mut().find(|w| w.id == win.id) else {
            return false;
        };
        let fresh = w.shown_stamp == 0;
        w.reported = true;
        w.settings_open = stamp.desired.settings_open || win.is_settings();
        if (fresh || pages_changed) && !runtime::same_cache_refs(s, &w.pages) {
            w.pages = runtime::all_cache_refs(s);
        }
        if fresh || content_changed {
            let desired = desired.unwrap_or_else(|| runtime::desired(s));
            w.shown_stamp = next_shown_rev();
            w.shown.clear();
            w.servers.clear();
            let push_server = |servers: &mut Vec<opencode_kit::servers::ServerKey>,
                               srv: &opencode_kit::servers::ServerKey| {
                if !servers.iter().any(|k| runtime::same_peer_key(k, srv)) {
                    servers.push(srv.clone());
                }
            };
            push_server(&mut w.servers, &desired);
            push_server(&mut w.servers, checked_out);
            for t in Tracked::untracked(&s.tabs) {
                push_server(&mut w.servers, &t.server);
                if !t.is_draft() {
                    w.shown.push((t.server.clone(), t.id.clone()));
                }
            }
            w.active_session = match Tracked::untracked(&s.route) {
                crate::Route::Session { server, id } => {
                    push_server(&mut w.servers, server);
                    if !w.shown.iter().any(|(srv, sid)| srv == server && sid == id) {
                        w.shown.push((server.clone(), id.clone()));
                    }
                    Some((server.clone(), id.clone()))
                }
                _ => None,
            };
        }
        true
    });
    if updated && let Some(c) = slot {
        c.shown.set(Some(stamp));
    }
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

/// Best live main window (`Life::Open`) for `(server, session_id)`:
/// active route for `session_id`, active route for `root_session_id`, open tab for `session_id`,
/// open tab for `root_session_id`, `posting_window` if still a live main window, then the most
/// recently focused main window. Ties break by most recent focus, then window id.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn session_window(
    _server: &opencode_kit::servers::ServerKey,
    _session_id: &str,
    _root_session_id: &str,
    _posting_window: Option<&str>,
) -> Option<String> {
    None
}

/// Best live main window (`Life::Open`) for `(server, session_id)`; see the `wasm32` stub above
/// for the full ranking order.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn session_window(
    server: &opencode_kit::servers::ServerKey,
    session_id: &str,
    root_session_id: &str,
    posting_window: Option<&str>,
) -> Option<String> {
    let matches_server =
        |srv: &opencode_kit::servers::ServerKey| runtime::same_peer_key(srv, server);
    let has_root = !root_session_id.is_empty() && root_session_id != session_id;
    OPEN.with(|o| {
        o.borrow()
            .iter()
            .filter(|w| w.life.saved())
            .max_by(|a, b| {
                let rank = |w: &super::Open| -> u8 {
                    if let Some((srv, sid)) = w.active_session.as_ref()
                        && matches_server(srv)
                    {
                        if sid == session_id {
                            return 5;
                        }
                        if has_root && sid == root_session_id {
                            return 4;
                        }
                    }
                    if w.shown.iter().any(|(srv, sid)| matches_server(srv) && sid == session_id) {
                        return 3;
                    }
                    if has_root
                        && w.shown
                            .iter()
                            .any(|(srv, sid)| matches_server(srv) && sid == root_session_id)
                    {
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

/// Whether live window `window_id` currently routes or holds an open tab for `(server, session_id)`.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn window_shows_session(
    _window_id: &str,
    _server: &opencode_kit::servers::ServerKey,
    _session_id: &str,
) -> bool {
    false
}

/// Whether live window `window_id` currently routes or holds an open tab for `(server, session_id)`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn window_shows_session(
    window_id: &str,
    server: &opencode_kit::servers::ServerKey,
    session_id: &str,
) -> bool {
    let matches_server =
        |srv: &opencode_kit::servers::ServerKey| runtime::same_peer_key(srv, server);
    OPEN.with(|o| {
        o.borrow().iter().any(|w| {
            w.id == window_id
                && w.life.saved()
                && (w
                    .active_session
                    .as_ref()
                    .is_some_and(|(srv, sid)| matches_server(srv) && sid == session_id)
                    || w.shown.iter().any(|(srv, sid)| matches_server(srv) && sid == session_id))
        })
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
