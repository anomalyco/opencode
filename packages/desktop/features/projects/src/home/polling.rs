//! Polls Home navigation, session-list loading, and their deadlines.

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::servers::ServerKey;
use opencode_servers::health::{Health, ProbeResult};
use opencode_servers::home_load::{self, Connection, Target, Timer, Unavailable};
use rune::{Tx, WakeKey};
use rune::machine::Effects;

use super::navigation::{sync, sync_stamp, topology_stamp, with_selection};
use super::{Adding, Armed, Browser, server};
use crate::host::ProjectsHost;

/// Unique even ASCII `WakeKey` (`b"home_ldp"`, LSB `0`) for `home_load` timer deadlines.
const HOME_LOAD_WAKE_KEY: WakeKey = WakeKey::new(0x686f_6d65_5f6c_6470);
/// Cap on tracked per-window armed deadlines so closed windows cannot retain entries unboundedly.
const MAX_ARMED_WINDOWS: usize = 64;

struct ArmedWakes {
    entries: Vec<(u64, f64)>,
    evicted: bool,
}

thread_local! {
    static ARMED_WAKES: RefCell<ArmedWakes> = const { RefCell::new(ArmedWakes { entries: Vec::new(), evicted: false }) };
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

/// What [`poll`] records before stepping state so it skips server-list hashing unless a sync runs,
/// and skips snapshotting completely when `closed || import_settled` already guarantees `true`.
enum BeforeSnapshot {
    Ignored,
    List(home_load::ListView),
    Full(u64),
}

/// Hashes Home's visible state from borrowed fields so active polls detect changes without
/// allocating a snapshot `Vec` or cloning `ServerKey`, `Health`, or steady-state selection.
fn snapshot_stamp(host: &dyn ProjectsHost) -> u64 {
    let mut h = DefaultHasher::new();
    let st = host.home_state();
    with_selection(&st.machine, |sel_server, sel_dir| {
        (sel_server.map(ServerKey::as_str), sel_dir).hash(&mut h);
    });
    st.machine.is_pending_verification().hash(&mut h);
    st.servers.len().hash(&mut h);
    for v in &st.servers {
        (
            v.key.as_str(),
            &v.health,
            v.projects.len(),
            v.loaded,
            v.label.as_str(),
            v.conn.label(),
            v.sign_in_required(),
            v.connecting(),
        )
            .hash(&mut h);
        for p in &v.projects {
            (&p.id, &p.name, &p.directory, &p.icon.url, &p.icon.override_url, &p.icon.color).hash(&mut h);
        }
    }
    list_view(host).hash(&mut h);
    h.finish()
}

/// Each poll: syncs on initial hydration, topology/store changes, picker close, or landed [`super::add`]
/// (and full input changes while Home or its browser modal shows); keeps `home_load` in step.
pub fn poll(host: &mut dyn ProjectsHost, tx: &mut Tx) -> bool {
    let import_poll = host.project_state().state_untracked().import.poll_fn;
    let import_settled = import_poll.is_some_and(|poll_fn| poll_fn(host, tx));
    let picker_poll = host.remote_picker().open().map(|o| o.poll_fn);
    let closed = picker_poll.is_some_and(|poll_fn| poll_fn(host, tx));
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
        sync_wake(host, now, tx);
        return import_settled;
    }
    let before = if closed || import_settled {
        BeforeSnapshot::Ignored
    } else if needs_sync {
        BeforeSnapshot::Full(snapshot_stamp(host))
    } else {
        BeforeSnapshot::List(list_view(host))
    };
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
    sync_wake(host, now, tx);
    match before {
        BeforeSnapshot::Ignored => true,
        BeforeSnapshot::List(prev) => prev != list_view(host),
        BeforeSnapshot::Full(prev) => prev != snapshot_stamp(host),
    }
}

fn earliest_due(timers: &[Armed; 3]) -> Option<f64> {
    timers
        .iter()
        .filter_map(|t| match t {
            Armed::At { due, .. } if due.is_finite() => Some(*due),
            Armed::At { .. } | Armed::Idle => None,
        })
        .reduce(f64::min)
}

fn sync_wake(host: &dyn ProjectsHost, now: f64, tx: &mut Tx) {
    let window_id = host.project_state().state_id();
    let due = now.is_finite().then(|| earliest_due(&host.home_state().timers)).flatten();
    if let Some(at) = due {
        let clock = tx.clock();
        let already = ARMED_WAKES.with_borrow_mut(|armed| {
            if let Some((_, prev)) = armed.entries.iter_mut().find(|(id, _)| *id == window_id) {
                if *prev > clock && prev.to_bits() == at.to_bits() {
                    return true;
                }
                *prev = at;
                return false;
            }
            if armed.entries.len() >= MAX_ARMED_WINDOWS {
                armed.entries.remove(0);
                armed.evicted = true;
            }
            armed.entries.push((window_id, at));
            false
        });
        if !already {
            tx.wake_at_key(HOME_LOAD_WAKE_KEY, at);
        }
        return;
    }
    let should_cancel = ARMED_WAKES.with_borrow_mut(|armed| {
        if let Some(pos) = armed.entries.iter().position(|(id, _)| *id == window_id) {
            armed.entries.swap_remove(pos);
            true
        } else {
            armed.evicted
        }
    });
    if should_cancel {
        tx.cancel_wake(HOME_LOAD_WAKE_KEY);
    }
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
    let now = host.clock();
    sync_wake(host, now, tx);
    tx.instant();
}
