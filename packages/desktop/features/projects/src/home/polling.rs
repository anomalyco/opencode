//! Polls Home navigation, session-list loading, and their deadlines.

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::SessionInfo;
use opencode_servers::health::{Health, ProbeResult};
use opencode_servers::home_load::{self, Connection, Target, Timer, Unavailable};
use rune::Tx;
use rune::machine::Effects;

use super::navigation::{sync, sync_stamp, topology_stamp};
use super::{Adding, Armed, Browser, Landing, selection, server};
use crate::host::ProjectsHost;
use crate::{project_for_session, remote_picker};

enum Visit {
    Left,
    Arrived(Option<String>),
}

/// Read-only check matching `home_load::retarget`: `true` when `ContextChanged(target)` would
/// transition state or emit effects, so idle Home frames never take `home_state_mut()`.
fn needs_retarget(state: &home_load::State, target: Option<&Target>) -> bool {
    use home_load::State;
    if *state == State::Disposed { return false; }
    let Some(target) = target else { return !matches!(state, State::Idle { .. }); };
    let server = match state {
        State::Connecting { server, .. } | State::Loading { server, .. } | State::Ready { server, .. }
        | State::Refreshing { server, .. } | State::Unavailable { server, .. } | State::Error { server, .. } => Some(server),
        State::Idle { .. } | State::Disposed => None,
    };
    if server != Some(&target.server) { return true; }
    match (target.connection, state) {
        (Connection::Connected, State::Connecting { .. } | State::Unavailable { .. }) => true,
        (Connection::Connected, State::Ready { .. }) => !target.cached || target.stale,
        (Connection::Connected, _) => false,
        (Connection::Connecting, State::Unavailable { .. }) => true,
        (Connection::Connecting, _) => false,
        (Connection::Unavailable(_), State::Ready { .. }) => false,
        (Connection::Unavailable(reason), State::Unavailable { reason: current, .. }) => *current != reason,
        (Connection::Unavailable(_), _) => true,
    }
}

/// Each poll: syncs on initial hydration, topology/store changes, picker close, or landed [`super::add`]
/// (and full input changes while Home or its browser modal shows); keeps `home_load` in step.
pub fn poll(host: &mut dyn ProjectsHost, tx: &mut Tx) -> bool {
    let landed = landing(host, tx);
    let import_settled = crate::import::poll(host, tx);
    let closed = remote_picker::poll(host, tx);
    let shown = host.is_home_route() && !host.settings_open();
    let st = host.home_state();
    let active = shown || !matches!(st.browser, Browser::Closed);
    let adding_landed = matches!(st.adding, Adding::Landed { .. });
    let needs_sync = closed || adding_landed || match st.sync_stamp {
        None => true,
        Some((full, prev_topo)) => {
            let topo = topology_stamp(host);
            prev_topo != topo || (active && full != sync_stamp(host, topo))
        }
    };
    let next_target = (!needs_sync && shown).then(|| target(host));
    let retarget = needs_sync || needs_retarget(&host.home_state().load, next_target.as_ref());
    let now = host.clock();
    let any_due = host.home_state().timers.iter().any(|t| matches!(t, Armed::At { due, .. } if *due <= now));
    if !needs_sync && !retarget && !any_due {
        wake_timers(&host.home_state().timers, tx);
        return landed || import_settled;
    }
    let snapshot = |h: &dyn ProjectsHost| {
        let servers = h.home_state().servers.iter().map(|v| {
            let mut ph = DefaultHasher::new();
            (v.label.as_str(), v.conn.label(), v.sign_in_required(), v.connecting()).hash(&mut ph);
            for p in &v.projects { (&p.id, &p.name, &p.directory, &p.icon.url, &p.icon.override_url, &p.icon.color).hash(&mut ph); }
            (v.key.clone(), v.health.clone(), v.projects.len(), v.loaded, ph.finish())
        }).collect::<Vec<_>>();
        (selection(h), h.home_state().machine.is_pending_verification(), servers, list_view(h))
    };
    let before = snapshot(host);
    if needs_sync { sync(host); }
    let next_target = if needs_sync { shown.then(|| target(host)) } else { next_target };
    if needs_retarget(&host.home_state().load, next_target.as_ref()) {
        let fx = home_load::step(&mut host.home_state_mut().load, home_load::Event::ContextChanged(next_target));
        run_load(host, fx, tx);
    }
    let due: Vec<home_load::Event> = if !any_due {
        Vec::new()
    } else {
        host.home_state_mut()
            .timers
            .iter_mut()
            .filter_map(|t| match t {
                Armed::At { due, event } if *due <= now => {
                    let event = event.clone();
                    *t = Armed::Idle;
                    Some(event)
                }
                _ => None,
            })
            .collect()
    };
    for event in due {
        let fx = home_load::step(&mut host.home_state_mut().load, event);
        run_load(host, fx, tx);
    }
    wake_timers(&host.home_state().timers, tx);
    landed || closed || import_settled || before != snapshot(host)
}

fn wake_timers(timers: &[Armed; 3], tx: &mut Tx) {
    for t in timers {
        if let Armed::At { due, .. } = t {
            tx.wake_at(*due);
        }
    }
}

fn landing_step(state: &mut Landing, event: Visit) -> Option<String> {
    match event {
        Visit::Left => *state = Landing::Away,
        Visit::Arrived(tab) if *state == Landing::Away => {
            *state = Landing::Visited;
            return tab;
        }
        Visit::Arrived(_) => {}
    }
    None
}

/// The checkout directory to record in `last_project` for `ses`: preserves a secondary checkout
/// or worktree directory instead of collapsing it to the project's canonical root, while keeping
/// subdirectories of the primary checkout on `project.directory`.
fn session_directory<'a>(h: &'a dyn ProjectsHost, ses: &'a SessionInfo) -> Option<&'a str> {
    let project = project_for_session(h, ses)?;
    let dir = opencode_kit::path::trim(ses.directory.as_str().trim());
    if !dir.is_empty()
        && (h.has_worktree_at(project, dir) || !opencode_kit::path::contains(&project.directory, dir))
    {
        return Some(dir);
    }
    Some(project.directory.as_str())
}

fn landing(host: &mut dyn ProjectsHost, tx: &mut Tx) -> bool {
    let project_nav = host.project_navigation();
    if project_nav && !host.settings_open() && !host.is_home_route() {
        let already_synced = {
            let h: &dyn ProjectsHost = host;
            h.active_session_id().is_some_and(|sid| {
                let Some((last_srv, last_dir)) = h.home_state().last_project.as_ref() else {
                    return false;
                };
                let root = h.panel_root(sid);
                h.session(root)
                    .and_then(|ses| session_directory(h, ses))
                    .is_some_and(|dir| last_dir.as_str() == dir && *last_srv == h.active_server())
            })
        };
        if !already_synced
            && let Some(tab) = host.current_tab()
        {
            let next_opt = {
                let h: &dyn ProjectsHost = host;
                let directory = h
                    .session(&tab.id)
                    .and_then(|ses| session_directory(h, ses))
                    .unwrap_or(tab.directory.as_str());
                let unchanged = h
                    .home_state()
                    .last_project
                    .as_ref()
                    .is_some_and(|(s, d)| *s == tab.server && d.as_str() == directory);
                (!unchanged).then(|| (tab.server, directory.to_owned()))
            };
            if let Some(next) = next_opt {
                host.home_state_mut().last_project = Some(next);
            }
        }
    }
    let visit = if project_nav && host.is_home_route() && !host.settings_open() {
        if host.home_state().landing == Landing::Visited {
            return false;
        }
        Visit::Arrived(host.restore_project_tab_uid())
    } else {
        if host.home_state().landing == Landing::Away {
            return false;
        }
        Visit::Left
    };
    let Some(uid) = landing_step(&mut host.home_state_mut().landing, visit) else { return false };
    host.select_tab(&uid, tx);
    true
}

/// The focused server as the list sees it (`HomeSessionsTarget`).
fn target(host: &dyn ProjectsHost) -> Target {
    let key = server(host);
    let view = host.home_state().servers.iter().find(|v| v.key == key);
    let health = view.and_then(|v| v.health.clone());
    let offline = host.is_live() && host.is_offline();
    // A list kept from the last run counts as the server's cached one: it shows at once, as a
    // list already shown stays while its server is away, and the launch's own reads replace it.
    let cached = (view.is_some_and(|v| v.loaded) || host.lists_saved_sessions(&key)) && !offline;
    let connection = match health {
        Some(Health::Probe(ProbeResult::Unauthorized) | Health::Auth) => Connection::Unavailable(Unavailable::Auth),
        Some(Health::Incompatible) => Connection::Unavailable(Unavailable::Incompatible),
        _ if offline => Connection::Unavailable(Unavailable::Offline),
        Some(Health::Probe(ProbeResult::Unreachable)) if !cached => Connection::Unavailable(Unavailable::Offline),
        _ if cached => Connection::Connected,
        _ => Connection::Connecting,
    };
    Target { server: key, connection, cached, stale: false }
}

fn run_load(host: &mut dyn ProjectsHost, fx: Effects<home_load::Effect>, tx: &mut Tx) {
    for effect in fx {
        match effect {
            // The window's own launch reads the list (`servers::runtime`): once it's there the
            // fetch has its answer.
            home_load::Effect::FetchStart { attempt, .. } => {
                let reduced_motion = host.reduced_motion();
                let fx = home_load::step(&mut host.home_state_mut().load, home_load::Event::FetchSucceeded { attempt, reduced_motion });
                run_load(host, fx, tx);
            }
            home_load::Effect::FetchCancel(_) => {}
            home_load::Effect::ProbeServers => host.retry_servers(tx),
            home_load::Effect::TimerStart { timer, delay_ms, event } => {
                let due = host.clock() + delay_ms as f64 / 1000.0;
                host.home_state_mut().timers[slot(timer)] = Armed::At { due, event };
                tx.wake_at(due);
            }
            home_load::Effect::TimerStop(timer) => host.home_state_mut().timers[slot(timer)] = Armed::Idle,
        }
    }
}

fn slot(timer: Timer) -> usize {
    match timer {
        Timer::Placeholder => 0,
        Timer::Deadline => 1,
        Timer::Reveal => 2,
    }
}

/// What the session list shows (`selectHomeSessionsListView`).
pub fn list_view(host: &dyn ProjectsHost) -> home_load::ListView {
    let view = host.home_state().load.list_view(!host.sessions().is_empty());
    // Before the first `poll` steps `home_load` out of `Idle` (e.g. Frame 0 on web startup or the
    // first frame returning to Home), treat a live focused server whose first reads haven't landed
    // yet as loading rather than flashing the empty state.
    if matches!(host.home_state().load, home_load::State::Idle { .. }) && host.is_live() && !host.is_offline() {
        let key = server(host);
        if !host.is_server_connected(&key) && !host.lists_saved_sessions(&key) {
            return home_load::ListView::Loading { skeleton: false };
        }
    }
    view
}

/// The list's Retry: probe the servers, and read the list again.
pub fn retry(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    if server(host).is_sidecar() && matches!(host.home_state().load, home_load::State::Unavailable { reason: Unavailable::Auth, .. }) {
        host.retry_servers(tx);
        tx.instant();
        return;
    }
    let fx = home_load::step(&mut host.home_state_mut().load, home_load::Event::Retry);
    run_load(host, fx, tx);
    tx.instant();
}
