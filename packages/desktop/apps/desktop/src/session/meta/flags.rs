//! Server UI feature flags (`GET /api/experimental/flag?location[directory]=...`,
//! `packages/client/src/solid/data.ts:147-173,237-265`, `packages/client/test/solid-flag.test.ts`).
//!
//! Desktop adapter over `opencode_runtime::machines::location_flags`.

use std::collections::BTreeMap;

use opencode_kit::client::{FlagsOutcome, Request};
use opencode_kit::servers::ServerKey;
pub(crate) use opencode_runtime::machines::location_flags::LocationFlags;
use opencode_runtime::machines::location_flags::{Effect, Event, FlagsPollCache, FlagsPollStamp, step};

use crate::{App, Route, Source};

/// Per-window resolved server UI feature flags, stored in `opencode_kernel::StateSlots`.
pub(crate) static FLAGS: opencode_kernel::Slot<LocationFlags> = opencode_kernel::Slot::new();

/// Steps the store for `event`, taking the tracked slot only when something changes, and sends
/// the resulting fetches and wakes.
fn apply(s: &mut App, event: Event, tx: Option<&mut rune::Tx>) {
    let now = *s.clock;
    if !s.kernel.slots.untracked(&FLAGS).touches(&event, now) {
        return;
    }
    let effects = step(s.kernel.slots.get_mut(&FLAGS), event, now);
    let requests = match &*s.source {
        Source::Live { requests: Some(r), .. } => Some(r.clone()),
        _ => None,
    };
    let mut tx = tx;
    for effect in effects {
        match effect {
            Effect::Fetch { req, dir } => {
                if let Some(r) = &requests {
                    r.send(Request::Flags { directory: dir, req }).ok();
                }
            }
            Effect::WakeAt(due) => {
                if let Some(tx) = tx.as_deref_mut() {
                    tx.wake_at(due);
                }
            }
        }
    }
}

/// Polls flag loading (and backoff retries) for the routed location on the active live server.
pub(crate) fn poll(s: &mut App, tx: &mut rune::Tx) -> bool {
    if !matches!(rune::Tracked::untracked(&s.source), Source::Live { requests: Some(_), .. }) {
        return false;
    }
    let settings_open = s.settings_open();
    let stamp = FlagsPollStamp {
        source: (rune::Tracked::id(&s.source), rune::Tracked::version(&s.source)),
        checkout: (rune::Tracked::id(s.checkout.tracked()), rune::Tracked::version(s.checkout.tracked())),
        route: (rune::Tracked::id(&s.route), rune::Tracked::version(&s.route)),
        tabs: (rune::Tracked::id(&s.tabs), rune::Tracked::version(&s.tabs)),
        sessions_lineage: crate::session_cost::sessions_lineage_version(s),
        default_dir: (rune::Tracked::id(&s.default_dir), rune::Tracked::version(&s.default_dir)),
        flags_slot: (s.kernel.slots.cell_id(&FLAGS), s.kernel.slots.version(&FLAGS)),
        settings_open,
    };
    let now = *s.clock;
    if let Some(cached) = s.kernel.slots.untracked(&FLAGS).poll_stamp.get()
        && cached.stamp == stamp
        && cached.retry_due.is_none_or(|due| now < due)
    {
        return false;
    }
    let finish = |s: &App, mut stamp: FlagsPollStamp, check_shown: bool| {
        let store = s.kernel.slots.untracked(&FLAGS);
        let retry_due = store.next_retry_due(crate::servers::runtime::active(s), check_shown);
        stamp.flags_slot = (s.kernel.slots.cell_id(&FLAGS), s.kernel.slots.version(&FLAGS));
        store.poll_stamp.set(Some(FlagsPollCache { stamp, retry_due }));
    };
    let server = crate::servers::runtime::active(s).clone();
    // Sidebar multi-select reads the default location's flags.
    apply(s, Event::EnsureDefault(server.clone()), Some(tx));
    if settings_open {
        // Settings reads the server's default-location flags (the MCP Apps toggle).
        apply(s, Event::Ensure { server, raw_dir: None }, Some(tx));
        finish(s, stamp, false);
        return false;
    }
    let raw_dir = match &*s.route {
        Route::Session { id, server: routed } => {
            if !crate::servers::runtime::same_peer_key(routed, &server) {
                finish(s, stamp, false);
                return false;
            }
            match s.session_untracked(id) {
                Some(info) => Some((!info.directory.is_empty()).then(|| info.directory.clone())),
                None => s.route_session_dir(&server, id).map(|d| Some(d.to_owned())),
            }
        }
        Route::Draft(id) => {
            let d = match s.tabs.iter().find(|t| t.is_draft() && t.id == *id) {
                Some(t) if !crate::servers::runtime::same_peer_key(&t.server, &server) => {
                    finish(s, stamp, false);
                    return false;
                }
                Some(t) => t.directory.as_str(),
                None => s.draft_dir(),
            };
            (!d.is_empty()).then(|| Some(d.to_owned()))
        }
        Route::Home | Route::Automations => None,
    };
    let event = match raw_dir {
        Some(raw_dir) => Event::Ensure { server, raw_dir },
        None => Event::Hidden(server),
    };
    apply(s, event, Some(tx));
    finish(s, stamp, true);
    false
}

/// Records reply `req` to a `Request::Flags` for the active server, arming the retry wake on failure.
pub(crate) fn answered(s: &mut App, req: u64, directory: Option<String>, outcome: FlagsOutcome, tx: &mut rune::Tx) {
    let server = crate::servers::runtime::active(s).clone();
    let read_gui = |s: &App, dir: Option<&str>| {
        (
            location_flag_untracked(s, &server, None, "remote_gui_plugins"),
            location_flag_untracked(s, &server, dir, "remote_gui_plugins"),
        )
    };
    let dir_key = directory.clone();
    let prev_remote_gui = read_gui(s, dir_key.as_deref());
    apply(s, Event::Answered { server: server.clone(), req, raw_dir: directory, outcome }, Some(tx));
    if read_gui(s, dir_key.as_deref()) != prev_remote_gui {
        crate::plugin_host::runtime::poll_state::mark_dirty(s);
        tx.instant();
    }
}

/// Handles `config.updated` and `location.shutdown` SSE events (`packages/client/src/solid/data.ts:147-173`).
pub(crate) fn on_sse_event(s: &mut App, ty: &str, data: &serde_json::Value) -> bool {
    if !matches!(ty, "config.updated" | "location.shutdown") {
        return false;
    }
    let loc = data["eventLocation"]["directory"].as_str().filter(|d| !d.is_empty()).map(str::to_owned);
    let server = crate::servers::runtime::active(s).clone();
    let event = match (ty, loc) {
        ("config.updated", raw_dir) => Event::ConfigUpdated { server, raw_dir },
        (_, Some(raw_dir)) => Event::LocationShutdown { server, raw_dir },
        (_, None) => return false,
    };
    apply(s, event, None);
    false
}

/// Refetches the active server's flags after a reconnect, keeping last values meanwhile (skipping dormant ones).
pub(crate) fn reset_server(s: &mut App) {
    let server = crate::servers::runtime::active(s).clone();
    apply(s, Event::ServerReconnected(server), None);
}

/// `server`'s connection was replaced: its non-dormant entries retry at once, keeping their values.
pub(crate) fn connection_replaced(s: &mut App, server: &ServerKey) {
    apply(s, Event::ConnectionReplaced(server.clone()), None);
}

/// Sets a feature flag directly for stories and headless verification scenes.
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) fn set_fixture(s: &mut App, directory: Option<String>, name: &str, enabled: bool) {
    let server = crate::servers::runtime::active(s).clone();
    s.kernel.slots.get_mut(&FLAGS).set_fixture(&server, directory.as_deref(), name, enabled);
}

/// Reads boolean flag `name` for `session`'s directory on the active server (`false` if unset).
/// Before the session loads its tab's directory stands in; with neither known it reads `false`
/// rather than the default location's flags.
fn session_flag_map<'a>(s: &'a App, session: &str, tracked: bool) -> Option<&'a BTreeMap<String, bool>> {
    let store = if tracked { s.kernel.slots.get(&FLAGS) } else { s.kernel.slots.untracked(&FLAGS) };
    if store.is_empty() { return None; }
    let server = crate::servers::runtime::active(s);
    let directory = match s.session_untracked(session) {
        Some(info) => (!info.directory.is_empty()).then_some(info.directory.as_str()),
        None => Some(s.route_session_dir(server, session)?),
    };
    store.flags_for(server, directory)
}

pub(crate) fn flag(s: &App, session: &str, name: &str) -> bool {
    session_flag_map(s, session, true).and_then(|m| m.get(name).copied()).unwrap_or(false)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn mcp_apps(s: &App, session: &str) -> bool { flag(s, session, "mcp_apps") }

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn mcp_apps_disabled(s: &App, session: &str) -> bool {
    session_flag_map(s, session, false).is_some_and(|m| m.get("mcp_apps").copied() != Some(true))
}

pub(crate) fn set_cached_server_flag(s: &mut App, server: &ServerKey, name: &str, enabled: bool) {
    s.kernel.slots.get_mut(&FLAGS).set_cached_default(server, name, enabled);
}

/// The server's `full_codemode` flag (`packages/app/src/session/timeline/message-timeline.tsx:126`).
pub(crate) fn full_codemode(s: &App, session: &str) -> bool {
    flag(s, session, "full_codemode")
}

/// State of boolean flag `name` at `server`'s default location: `None` while loading,
/// `Some(enabled)` once loaded (`flags.list() !== undefined`).
pub(crate) fn server_flag_state(s: &App, server: &ServerKey, name: &str) -> Option<bool> {
    Some(s.kernel.slots.get(&FLAGS).flags_for(server, None)?.get(name).copied().unwrap_or(false))
}

/// State of boolean flag `name` at `server`'s default location, or `None` while loading or when
/// an older server omits the flag from `GET /api/experimental/flag`.
pub(crate) fn server_flag_present(s: &App, server: &ServerKey, name: &str) -> Option<bool> {
    s.kernel.slots.get(&FLAGS).flags_for(server, None)?.get(name).copied()
}

/// Untracked lookup of boolean flag `name` at `server`'s `dir` (`None` = default location; returns `None` while loading or absent).
pub(crate) fn location_flag_untracked(s: &App, server: &ServerKey, dir: Option<&str>, name: &str) -> Option<bool> {
    Some(s.kernel.slots.try_untracked(&FLAGS)?.flags_for(server, dir)?.get(name).copied().unwrap_or(false))
}

/// Whether any listed server (or the active server) reports boolean flag `name` at its default
/// location (`createSidebarMultiSelectEnabled`, `sidebar-selection.tsx:167-175`).
pub(crate) fn any_server_flag(s: &App, name: &str) -> bool {
    let store = s.kernel.slots.get(&FLAGS);
    if store.is_empty() { return false; }
    let check = |srv: &ServerKey| store.flags_for(srv, None).and_then(|m| m.get(name).copied()).unwrap_or(false);
    check(crate::servers::runtime::active(s)) || crate::servers::registry::list(s).iter().any(|e| check(&e.key()))
}

/// Prunes dead directories and removed servers from `FLAGS` on maintenance/rest sweeps without
/// bumping the tracked slot when clean.
pub(crate) fn prune_maintenance(s: &mut App, keep_servers: &[ServerKey], live_dirs: &[(ServerKey, String)]) {
    if s.kernel.slots.try_untracked(&FLAGS).is_some_and(|st| st.has_prunable(keep_servers, live_dirs)) {
        let _ = s.kernel.slots.get_mut(&FLAGS).prune_dead(keep_servers, live_dirs);
    }
}
