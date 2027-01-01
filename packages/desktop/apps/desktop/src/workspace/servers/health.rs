//! Every listed server's health, app-wide, as Desktop's health checks run
//! (`runtime/server/health-machine.ts`, `health.ts`): one `/api/info` probe per server when it is
//! listed or its endpoint changes, then every 10 s, and a `retry` that probes all of them now.
//! The machine is MS-1's [`opencode_kit::servers::health`]; this runs its effects: each probe on a
//! worker thread, its answer back through a channel any window's poll drains, the poll's timer
//! on the app's clock. A probe that answers 401 tells the server's controller, which stops its
//! connection until a probe with the same credentials answers again (`machine.ts:203-242`).
//!
//! Home's status marks, its Authenticate button, the cross-server searches and the location
//! dialog read it ([`get`], [`indicator`]).

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use opencode_kit::servers::ServerKey;
use opencode_servers::ServerConn;
use opencode_servers::health::{self, Effect, Event, Health, Indicator, Input, ProbeResult};
use rune::Tx;
use rune::machine::Attempt;
use rustc_hash::{FxHashMap, FxHashSet};

pub use super::adapter::{
    health_nudge as nudge, health_on_visibility as on_visibility, health_poll as poll,
    health_retry as retry, health_retry_quiet as retry_quiet, health_streaming as streaming,
};
use super::host::ServerRuntimeHost;

/// The poll's timer (`TimerStart` / `TimerStop`), stored in the shared monotonic clock domain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Timer {
    #[default]
    Stopped,
    /// The next poll is due at this process-wide monotonic instant.
    Every { due: rune::time::Instant, interval: std::time::Duration },
}

/// Per-window armed wake state so `health::poll` schedules each 10 s deadline once per window
/// rather than re-pushing a wake deadline on every poll.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum HealthWake {
    #[default]
    Idle,
    Armed { due: f64 },
}

/// Keyed, cancellable per-window wake for periodic 10 s health polling (`"srv_hlth"`).
const HEALTH_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7372_765f_686c_7468);

pub(crate) static HEALTH_WAKE: opencode_kernel::Slot<std::cell::Cell<HealthWake>> = opencode_kernel::Slot::new();

/// Arms or cancels this window's keyed wake using a real runtime `Tx` and persistent checkout.
fn sync_wake(host: &dyn ServerRuntimeHost, now: f64, want_due: Option<f64>, tx: &mut Tx) {
    let Some(cell) = host.health_wake_slot() else {
        if let Some(due) = want_due { tx.wake_at_key(HEALTH_WAKE_KEY, due); } else { tx.cancel_wake(HEALTH_WAKE_KEY); }
        return;
    };
    let next = match (cell.get(), want_due) {
        (HealthWake::Idle, None) => return,
        (HealthWake::Armed { .. }, None) => { tx.cancel_wake(HEALTH_WAKE_KEY); HealthWake::Idle }
        (HealthWake::Armed { due: prev }, Some(due)) if prev > now + 1e-3 && (prev - due).abs() <= 1e-2 => return,
        (_, Some(due)) => { tx.wake_at_key(HEALTH_WAKE_KEY, due); HealthWake::Armed { due } }
    };
    cell.set(next);
}

enum Answer {
    Probe {
        key: ServerKey,
        attempt: Attempt,
        result: ProbeResult,
        pid: Option<u32>,
        fresh: bool,
        sidecar_gen: u64,
        notice_gen: u64,
        discovered: Option<(opencode_kit::client::Server, bool)>,
    },
    /// Its home folder, asked for once it answers (`sync.data.path.home`), after the probe's
    /// answer: a server that just started takes seconds over it.
    Home { key: ServerKey, home: String },
}

/// 750 ms `/api/info` response deduplication TTL on native (`packages/app/src/runtime/server/health.ts:32-36,161-178`);
/// on `wasm32`, deduplication and single-flight coalescing live in `opencode_kit::client::web::probe_info_cached`.
#[cfg(not(target_arch = "wasm32"))]
const INFO_CACHE_TTL: std::time::Duration = std::time::Duration::from_millis(750);

#[cfg(target_arch = "wasm32")]
fn page_hidden(_tx: &Tx) -> bool {
    web_sys::window()
        .and_then(|win| js_sys::Reflect::get(&win, &"document".into()).ok())
        .filter(|v| !v.is_null() && !v.is_undefined())
        .and_then(|doc| js_sys::Reflect::get(&doc, &"hidden".into()).ok())
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

#[cfg(not(target_arch = "wasm32"))]
fn page_hidden(tx: &Tx) -> bool { !tx.window_visible() }

struct WindowDemand { id: String, visible: bool, active: ServerKey, multi: bool }

struct Runtime {
    state: health::State,
    timer: Timer,
    inputs: Vec<Input>,
    /// The connection each probe uses, by server.
    conns: FxHashMap<ServerKey, ServerConn>,
    /// On `wasm32`, saved `servers.json` keys whose exact `(canonical_url, auth)` matches
    /// `"sidecar"` alias onto `"sidecar"`'s single health poller while keeping Settings rows intact.
    #[cfg(target_arch = "wasm32")]
    aliases: FxHashMap<ServerKey, ServerKey>,
    /// What each server's `/api/info` last called its machine (`store.hostnames`).
    hostnames: FxHashMap<ServerKey, String>,
    /// Each server's home folder, inferred from where it runs (`loadPathQuery`), for `~`.
    homes: FxHashMap<ServerKey, String>,
    /// Native 750 ms response deduplication cache keyed by endpoint credentials (populated only
    /// on genuine network answers so cache hits never extend TTL).
    #[cfg(not(target_arch = "wasm32"))]
    recent: FxHashMap<String, (ProbeResult, rune::time::Instant)>,
    answers: (Sender<Answer>, Receiver<Answer>),
    has_answers: Arc<AtomicBool>,
    waiters: u64,
    /// `retry` callers whose every probe answered, until they ask ([`resolved`]).
    resolved: FxHashSet<u64>,
    /// Monotonic fresh-network healthy probe sequence per resolved server key (excludes 750 ms cache hits).
    fresh_healthy: FxHashMap<ServerKey, u64>,
    version: u64,
    /// Last `(servers::version, server_sources::version, runtime::sidecar_stamp, source_ver, local_server_version)` synced.
    registry_stamp: Option<(u64, u64, u64, u64, u64)>,
    /// Per-window visibility, checked-out server, and multi-server surface demand (`""` for headless/web).
    windows: Vec<WindowDemand>,
    /// Servers that were `!Staged && !stands_down` on the last completed health effect pass.
    polling_keys: Vec<ServerKey>,
}

impl Runtime {
    fn resolve<'a>(&'a self, key: &'a ServerKey) -> &'a ServerKey {
        #[cfg(target_arch = "wasm32")]
        if let Some(target) = self.aliases.get(key) {
            return target;
        }
        key
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Runtime {
            state: health::State::default(),
            timer: Timer::Stopped,
            inputs: Vec::new(),
            conns: FxHashMap::default(),
            #[cfg(target_arch = "wasm32")]
            aliases: FxHashMap::default(),
            hostnames: FxHashMap::default(),
            homes: FxHashMap::default(),
            #[cfg(not(target_arch = "wasm32"))]
            recent: FxHashMap::default(),
            answers: channel(),
            has_answers: Arc::new(AtomicBool::new(false)),
            waiters: 0,
            resolved: FxHashSet::default(),
            fresh_healthy: FxHashMap::default(),
            version: 0,
            registry_stamp: None,
            windows: Vec::new(),
            polling_keys: Vec::new(),
        }
    }
}

static FRESH_HEALTHY_SEQ: AtomicU64 = AtomicU64::new(0);
thread_local! { static HEALTH: RefCell<Runtime> = RefCell::default(); }

/// Seeds settled probe entries for a `--scene` without probing the network.
pub(super) fn seed_for_story(entries: Vec<(ServerKey, health::Slot)>) {
    HEALTH.with_borrow_mut(|h| { h.state.entries = entries; h.version = h.version.wrapping_add(1); });
}

/// Server `key`'s health; None while nothing is known.
pub fn get(key: &ServerKey) -> Option<Health> { HEALTH.with_borrow(|h| h.state.health(h.resolve(key))) }

/// Fresh-network healthy probe sequence for `key` (`None` while refreshing, unhealthy, or unprobed).
pub fn settled_healthy(key: &ServerKey) -> Option<u64> { HEALTH.with_borrow(|h| { let k = h.resolve(key); matches!(h.state.get(k), Some(health::Slot::Settled { result: ProbeResult::Healthy { .. }, .. })).then(|| h.fresh_healthy.get(k).copied()).flatten() }) }

/// Monotonic counter bumped only when a fresh network probe settles healthy (no view redraw).
pub(crate) fn healthy_probe_version() -> u64 { FRESH_HEALTHY_SEQ.load(Ordering::Acquire) }

/// The status mark a row shows for server `key` (`selectServerIndicator`).
pub fn indicator(key: &ServerKey) -> Indicator { health::indicator(get(key).as_ref()) }

/// Whether server `key`'s latest health probe answered HTTP 401/403 (`isServerUnauthorized`).
pub fn is_unauthorized(key: &ServerKey) -> bool { health::is_unauthorized(get(key).as_ref()) }

/// The hostname server `key` last reported.
pub fn hostname(key: &ServerKey) -> Option<String> { HEALTH.with_borrow(|h| h.hostnames.get(h.resolve(key)).cloned()) }

/// Server `key`'s home folder, as Desktop infers it from where the server runs
/// (`inferHomeDirectory(location.directory) || inferHomeDirectory(location.project.directory)`);
/// None until it has answered, or when it runs outside a home.
pub fn home(key: &ServerKey) -> Option<String> { HEALTH.with_borrow(|h| h.homes.get(h.resolve(key)).cloned()).filter(|h| !h.is_empty()) }

/// Changes whenever any server's health does.
pub fn version() -> u64 { HEALTH.with_borrow(|h| h.version) }

/// Probes every server now (`retry`), as Home's and Settings' Retry do; [`resolved`] says when
/// each answered. None without a server.
pub(super) fn retry_host(host: &dyn ServerRuntimeHost, tx: &mut Tx) -> Option<u64> {
    if !host.is_live() {
        return None;
    }
    let (id, before, fx) = HEALTH.with_borrow_mut(|h| {
        let before = shown(h);
        h.waiters += 1;
        (h.waiters, before, health::step(&mut h.state, Event::RetryRequested(h.waiters)))
    });
    run(host, before, fx, false, tx);
    Some(id)
}

/// Probes every server now without registering a waiter ID (for fire-and-forget callers such as
/// network-change recovery, avoiding leaking unconsumed IDs in `resolved`).
pub(super) fn retry_quiet_host(host: &dyn ServerRuntimeHost, tx: &mut Tx) {
    if !host.is_live() {
        return;
    }
    let keys: Vec<ServerKey> = HEALTH.with_borrow(|h| h.state.entries.iter().map(|(k, _)| k.clone()).collect());
    for key in keys {
        nudge_host(host, &key, tx);
    }
}

/// Probes server `key` now: its event stream dropped or came back, so Home's mark and the
/// server's tabs follow at once rather than at the next 10 s poll.
pub(super) fn nudge_host(host: &dyn ServerRuntimeHost, key: &ServerKey, tx: &mut Tx) {
    if !host.is_live() {
        return;
    }
    let key = HEALTH.with_borrow(|h| h.resolve(key).clone());
    dispatch(host, Event::Nudged(key), tx);
}

/// Server `key`'s event stream opened (`up`) or dropped: stands down the 10 s periodic poll once
/// settled `Healthy`, and resumes polling with an immediate probe on drop (`reconnect.rs:304-306`).
pub(super) fn streaming_host(host: &dyn ServerRuntimeHost, key: &ServerKey, up: bool, tx: &mut Tx) {
    if !host.is_live() {
        return;
    }
    let key = HEALTH.with_borrow(|h| h.resolve(key).clone());
    dispatch(host, Event::Streaming { key, up }, tx);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn remove_window(id: &str) { HEALTH.with_borrow_mut(|h| h.windows.retain(|w| w.id != id)); }

/// Suspends this window's 10 s wake while hidden/minimized/occluded, and checks due polls on show.
pub(super) fn on_visibility_host(host: &dyn ServerRuntimeHost, shown: bool, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")] if host.launch_waiting() { return; }
    if host.is_live() { sync_demand_and_timer(host, shown && !page_hidden(tx), tx.clock(), tx); }
}

fn window_id(host: &dyn ServerRuntimeHost) -> &str {
    #[cfg(not(target_arch = "wasm32"))] { host.window_id_untracked() }
    #[cfg(target_arch = "wasm32")] { let _ = host; "" }
}
fn watches(w: &[WindowDemand], key: &ServerKey) -> bool { w.iter().any(|x| x.visible && (x.multi || x.active == *key)) }
fn is_polling(state: &health::State, key: &ServerKey, slot: &health::Slot) -> bool {
    !matches!(slot, health::Slot::Staged { .. }) && !state.stands_down(key, slot)
}
fn window_due(h: &Runtime, visible: bool, raw_active: &ServerKey, multi: bool, now: f64, now_inst: rune::time::Instant) -> Option<f64> {
    let active = h.resolve(raw_active);
    match h.timer {
        Timer::Every { due, .. } if visible && h.state.polling_where(|k| multi || k == active) => Some(now + due.saturating_duration_since(now_inst).as_secs_f64()),
        _ => None,
    }
}

/// Called only from `poll_host` and `on_visibility_host` (persistent checkout, live `Tx`): updates
/// demand, runs overdue polls or newly-watched nudges, wakes visible siblings on hide, and arms
/// this window's keyed wake in its own `tx.clock()` domain.
fn sync_demand_and_timer(host: &dyn ServerRuntimeHost, visible: bool, now: f64, tx: &mut Tx) {
    let (id, raw_active, now_inst) = (window_id(host), host.checkout().active_untracked(), rune::time::Instant::now());
    let multi = visible && host.multi_server_health_visible();
    #[cfg(not(target_arch = "wasm32"))]
    let mut wake_siblings = Vec::new();
    let (fire_fx, mut next_due) = HEALTH.with_borrow_mut(|h| {
        #[cfg(not(target_arch = "wasm32"))] let was_visible = h.windows.iter().any(|w| w.id == id && w.visible);
        let had_visible = h.windows.iter().any(|w| w.visible);
        let unchanged = {
            let active = h.resolve(raw_active);
            h.windows.iter().any(|w| w.id == id && w.visible == visible && w.multi == multi && w.active == *active)
        };
        let prev_all = !unchanged && visible && had_visible && h.windows.iter().any(|w| w.visible && w.multi);
        let prev_keys: Vec<ServerKey> = if !unchanged && visible && had_visible && !prev_all {
            h.windows.iter().filter(|w| w.visible).map(|w| w.active.clone()).collect()
        } else { Vec::new() };
        if !unchanged {
            let active = h.resolve(raw_active).clone();
            if let Some(w) = h.windows.iter_mut().find(|w| w.id == id) {
                (w.visible, w.multi) = (visible, multi);
                if w.active != active { w.active = active; }
            } else { h.windows.push(WindowDemand { id: id.to_owned(), visible, active, multi }); }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if was_visible && !visible && matches!(h.timer, Timer::Every { .. }) {
            wake_siblings.extend(h.windows.iter()
                .filter(|w| w.id != id && !w.id.is_empty() && w.visible && h.state.polling_where(|k| w.multi || *k == w.active))
                .map(|w| w.id.clone()));
        }
        let due_interval = match h.timer { Timer::Every { due, interval } if visible && due <= now_inst => Some(interval), _ => None };
        let due_ready = due_interval.filter(|_| h.state.polling_where(|k| watches(&h.windows, k)));
        let nudge = due_interval.is_none() && visible && !unchanged && had_visible && !prev_all && matches!(h.timer, Timer::Every { .. });
        let fire_fx = if due_ready.is_some() || nudge {
            let prev = shown(h);
            if let Some(interval) = due_ready { h.timer = Timer::Every { due: now_inst + interval, interval }; }
            let windows = &h.windows;
            let fx = h.state.poll_due_where(|k| watches(windows, k) && (due_ready.is_some() || !prev_keys.contains(k)));
            (!fx.is_empty()).then_some((prev, fx))
        } else { None };
        (fire_fx, window_due(h, visible, raw_active, multi, now, now_inst))
    });
    if let Some((prev, fx)) = fire_fx {
        run(host, prev, fx, true, tx);
        next_due = HEALTH.with_borrow(|h| window_due(h, visible, raw_active, multi, now, rune::time::Instant::now()));
    }
    sync_wake(host, now, next_due, tx);
    #[cfg(not(target_arch = "wasm32"))]
    for sib in wake_siblings { host.wake_window_by_id(&sib); }
}

/// Whether `retry` caller `id`'s probes have all answered (it's forgotten once asked).
pub fn resolved(id: u64) -> bool { HEALTH.with_borrow_mut(|h| h.resolved.remove(&id)) }

fn registry_stamp(host: &dyn ServerRuntimeHost) -> (u64, u64, u64, u64, u64) {
    (
        super::version(),
        (super::adapter::server_env().server_sources_version)(),
        super::runtime::sidecar_stamp(),
        host.source_version(),
        super::local_server_version(),
    )
}

fn sync_entries(
    h: &mut Runtime,
    entries: Vec<super::registry::Entry>,
    reg_stamp: (u64, u64, u64, u64, u64),
    skip_if_same: bool,
) -> Option<(Shown, rune::machine::Effects<Effect>)> {
    #[cfg(target_arch = "wasm32")]
    let (aliases, inputs) = {
        let aliases = sidecar_aliases(&entries);
        let inputs: Vec<Input> = entries.iter().filter(|e| !aliases.contains_key(&e.key())).map(|e| Input::of(&e.conn)).collect();
        (aliases, inputs)
    };
    #[cfg(not(target_arch = "wasm32"))]
    let inputs: Vec<Input> = entries.iter().map(|e| Input::of(&e.conn)).collect();
    h.registry_stamp = Some(reg_stamp);
    #[cfg(target_arch = "wasm32")]
    let unchanged = h.inputs == inputs && h.aliases == aliases;
    #[cfg(not(target_arch = "wasm32"))]
    let unchanged = h.inputs == inputs;
    if skip_if_same && unchanged {
        return None;
    }
    let prev = shown(h);
    #[cfg(target_arch = "wasm32")]
    { h.aliases = aliases; }
    h.conns = entries.into_iter().map(|e| (e.key(), e.conn)).collect();
    h.fresh_healthy.retain(|k, _| h.conns.contains_key(k));
    h.inputs.clone_from(&inputs);
    if h.inputs.capacity() > 64 && h.inputs.len() < 16 {
        h.inputs.shrink_to(16);
    }
    Some((prev, health::step(&mut h.state, Event::ServersSynced(inputs))))
}

/// Each poll: the registry's changes reach the machine, answers that came in land, and a due
/// poll probes again. True when a server's health changed.
pub(super) fn poll_host(host: &mut dyn ServerRuntimeHost, tx: &mut Tx) -> bool {
    if !host.is_live() {
        return host.poll_dialog(tx);
    }
    // On `wasm32`, defer initial health probes until launch probing exits so background `/api/info`
    // requests never contend with `opencode-first` on the 4-fiber JSPI pool (`launch::first_reads`
    // wakes the next turn as soon as `Phase::Probing` settles).
    #[cfg(target_arch = "wasm32")]
    if host.launch_waiting() {
        return host.poll_dialog(tx);
    }
    let before = version();
    let reg_stamp = registry_stamp(host);
    let synced = if HEALTH.with_borrow(|h| h.registry_stamp == Some(reg_stamp)) {
        None
    } else {
        let entries = super::registry::list_host(host);
        HEALTH.with_borrow_mut(|h| sync_entries(h, entries, reg_stamp, true))
    };
    if let Some((prev, fx)) = synced {
        run(host, prev, fx, true, tx);
    }
    let answers: Vec<Answer> = if HEALTH.with_borrow(|h| h.has_answers.swap(false, Ordering::AcqRel)) {
        HEALTH.with_borrow(|h| h.answers.1.try_iter().collect())
    } else {
        Vec::new()
    };
    for a in answers {
        let (key, attempt, result, pid, fresh, sidecar_gen, notice_gen, discovered) = match a {
            Answer::Home { key, home } => {
                if !(key.is_sidecar() && super::local_server_disabled()) {
                    HEALTH.with_borrow_mut(|h| {
                        h.homes.insert(key, home);
                        h.version += 1;
                    });
                }
                continue;
            }
            Answer::Probe { key, attempt, result, pid, fresh, sidecar_gen, notice_gen, discovered } => {
                (key, attempt, result, pid, fresh, sidecar_gen, notice_gen, discovered)
            }
        };
        if key.is_sidecar() && super::local_server_disabled() {
            continue;
        }
        let (current_attempt, was_healthy) = HEALTH.with_borrow(|h| match h.state.get(&key) {
            Some(health::Slot::Checking { attempt: current, .. }) if *current == attempt => (true, false),
            Some(health::Slot::Refreshing { attempt: current, result: prev, .. }) if *current == attempt => {
                (true, matches!(prev, ProbeResult::Healthy { .. }))
            }
            _ => (false, false),
        });
        #[cfg(target_arch = "wasm32")]
        let _ = was_healthy;
        if !current_attempt {
            continue;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let fresh_sidecar = !key.is_sidecar()
            || host.is_sidecar_probe_fresh(sidecar_gen, &|| discovered.as_ref().is_some_and(|d| d.1));
        #[cfg(target_arch = "wasm32")]
        let fresh_sidecar = {
            let _ = sidecar_gen;
            true
        };
        if key.is_sidecar()
            && fresh_sidecar
            && let ProbeResult::Healthy { version, .. } = &result
        {
            if let Some(version) = version {
                host.observe_sidecar_healthy(pid, version, notice_gen);
            }
            if !was_healthy {
                host.retry_sidecar_plugins_if_failed(&key);
            }
        }
        if fresh_sidecar
            && let Some((actual, _)) = discovered
            && super::runtime::own_server()
                .as_ref()
                .is_none_or(|o| o.base != actual.base || o.auth_header() != actual.auth_header())
        {
            super::runtime::set_sidecar(&actual);
            let entries = super::registry::list_host(host);
            let stamp = registry_stamp(host);
            if let Some((prev, fx)) = HEALTH.with_borrow_mut(|h| sync_entries(h, entries, stamp, false)) {
                run(host, prev, fx, true, tx);
            }
            continue;
        }
        // Record native 750 ms cache timestamp ONLY on genuine network probe answers (never on
        // cached replays through `NotifyProbe`) so repeated nudges cannot infinitely extend TTL.
        #[cfg(not(target_arch = "wasm32"))]
        HEALTH.with_borrow_mut(|h| {
            if let Some(auth) = h.conns.get(&key).and_then(|c| c.credentials().auth)
                && !auth.is_empty()
            {
                let now = rune::time::Instant::now();
                if h.recent.len() > 16 {
                    h.recent.retain(|_, (_, exp)| now < *exp);
                }
                h.recent.insert(auth, (result.clone(), now + INFO_CACHE_TTL));
            }
        });
        if fresh && fresh_sidecar && matches!(result, ProbeResult::Healthy { .. }) {
            let seq = FRESH_HEALTHY_SEQ.fetch_add(1, Ordering::AcqRel).wrapping_add(1).max(1);
            HEALTH.with_borrow_mut(|h| { h.fresh_healthy.insert(key.clone(), seq); });
        }
        dispatch_in(host, Event::ProbeSettled { key, attempt, result }, true, tx);
    }
    sync_demand_and_timer(host, !page_hidden(tx), tx.clock(), tx);
    let health_changed = version() != before;
    host.poll_dialog(tx) || health_changed
}

type Shown = Vec<(ServerKey, Health, Option<String>)>;

fn dispatch(host: &dyn ServerRuntimeHost, event: Event, tx: &mut Tx) { dispatch_in(host, event, false, tx); }

fn dispatch_in(host: &dyn ServerRuntimeHost, event: Event, in_sync: bool, tx: &mut Tx) {
    let (before, fx) = HEALTH.with_borrow_mut(|h| (shown(h), health::step(&mut h.state, event)));
    run(host, before, fx, in_sync, tx);
}

fn run(host: &dyn ServerRuntimeHost, before: Shown, fx: rune::machine::Effects<Effect>, in_sync: bool, tx: &mut Tx) {
    // Only what rows show moves the version and asks for a frame: an answer that says what the
    // last one did (an unreachable server's every 10 s) changes nothing on screen.
    let (mut changed, mut timer_changed, mut known) = (false, false, Vec::new());
    for effect in fx {
        match effect {
            Effect::Probe { key, attempt, .. } => {
                if let Some(result) = probe(host, &key, attempt) {
                    known.push((key, attempt, result));
                }
            }
            Effect::NotifyProbe(probe) => {
                if let ProbeResult::Healthy { hostname: Some(name), .. } = &probe.result {
                    HEALTH.with_borrow_mut(|h| h.hostnames.insert(probe.key.clone(), name.clone()));
                }
                #[cfg(target_arch = "wasm32")]
                let mirrored: Vec<opencode_servers::health::Probe> = HEALTH.with_borrow(|h| {
                    h.aliases
                        .iter()
                        .filter(|(_, target)| **target == probe.key)
                        .filter_map(|(alias_key, _)| {
                            let auth = h.conns.get(alias_key).and_then(|c| c.credentials().auth)?;
                            Some(opencode_servers::health::Probe {
                                key: alias_key.clone(),
                                auth,
                                result: probe.result.clone(),
                            })
                        })
                        .collect()
                });
                super::runtime::reported(&probe);
                #[cfg(target_arch = "wasm32")]
                for m in &mirrored {
                    super::runtime::reported(m);
                }
            }
            Effect::TimerStart { interval_ms } => {
                let interval = std::time::Duration::from_millis(interval_ms);
                HEALTH.with_borrow_mut(|h| h.timer = Timer::Every { due: rune::time::Instant::now() + interval, interval });
                timer_changed = true;
            }
            Effect::TimerStop => { HEALTH.with_borrow_mut(|h| h.timer = Timer::Stopped); timer_changed = true; }
            Effect::ResolveWaiters(ids) => {
                HEALTH.with_borrow_mut(|h| h.resolved.extend(ids));
                changed = true;
            }
        }
    }
    // Never mutate `HEALTH_WAKE` or read `host.checkout()` here: callers may pass `Tx::default()`
    // or run inside a temporary parked checkout. Wake affected visible windows to re-sync instead.
    let (self_id, mut wake_self) = (window_id(host), false);
    #[cfg(not(target_arch = "wasm32"))]
    let mut wake_others = Vec::new();
    HEALTH.with_borrow_mut(|h| {
        let any_changed = timer_changed
            || h.state.entries.iter().any(|(k, s)| is_polling(&h.state, k, s) && !h.polling_keys.contains(k))
            || h.polling_keys.iter().any(|k| !h.state.get(k).is_some_and(|s| is_polling(&h.state, k, s)));
        if !any_changed { return; }
        let prev_polling = std::mem::take(&mut h.polling_keys);
        h.polling_keys = h.state.entries.iter().filter(|(k, s)| is_polling(&h.state, k, s)).map(|(k, _)| k.clone()).collect();
        for w in &h.windows {
            if !w.visible { continue; }
            let watches_w = |k: &ServerKey| w.multi || *k == w.active;
            let cares = (timer_changed && h.polling_keys.iter().any(|k| watches_w(k)))
                || h.polling_keys.iter().any(|k| watches_w(k) && !prev_polling.contains(k))
                || prev_polling.iter().any(|k| watches_w(k) && !h.polling_keys.contains(k));
            if !cares { continue; }
            if w.id == self_id { wake_self |= !in_sync; }
            #[cfg(not(target_arch = "wasm32"))]
            if w.id != self_id && !w.id.is_empty() { wake_others.push(w.id.clone()); }
        }
    });
    if wake_self && let Some(waker) = host.inbox_or_window_waker() { waker(); }
    #[cfg(not(target_arch = "wasm32"))]
    for id in wake_others { host.wake_window_by_id(&id); }
    changed |= HEALTH.with_borrow(shown) != before;
    if changed {
        HEALTH.with_borrow_mut(|h| h.version += 1);
        tx.instant();
    }
    for (key, attempt, result) in known {
        dispatch_in(host, Event::ProbeSettled { key, attempt, result }, in_sync, tx);
    }
}

#[cfg(target_arch = "wasm32")]
fn sidecar_aliases(entries: &[super::registry::Entry]) -> FxHashMap<ServerKey, ServerKey> {
    let mut out = FxHashMap::default();
    let Some(sidecar_srv) = entries.iter().find(|e| e.conn.builtin()).and_then(|e| super::registry::server_for(&e.conn)) else {
        return out;
    };
    let sidecar_key = ServerKey::sidecar();
    for e in entries.iter().filter(|e| !e.conn.builtin()) {
        if let Some(other) = super::registry::server_for(&e.conn)
            && super::registry::same_server_endpoint(&sidecar_srv, &other)
        {
            out.insert(e.key(), sidecar_key.clone());
        }
    }
    out
}

/// What rows show of every server's health.
fn shown(h: &Runtime) -> Shown {
    h.state.entries.iter().map(|(k, slot)| (k.clone(), slot.health(), h.hostnames.get(k).cloned())).collect()
}

/// Health probe timeout: official 30 s on native, capped at 5 s on `wasm32` so unreachable
/// background servers cannot pin the 4-fiber JSPI pool.
#[cfg(not(target_arch = "wasm32"))]
const HEALTH_PROBE_TIMEOUT: std::time::Duration = opencode_kit::servers::probe::PROBE_TIMEOUT;
#[cfg(target_arch = "wasm32")]
const HEALTH_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// `checkServerHealth` (`packages/app/src/runtime/server/health.ts:26-143`): 30 s native timeout,
/// 2 transport retries (100 ms, 200 ms), 401 -> Unauthorized, validated `ServerInfo` JSON.
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn deliver(send: &Sender<Answer>, has_answers: &AtomicBool, wake: Option<&rune::Waker>, answer: Answer) {
    if send.send(answer).is_ok() {
        has_answers.store(true, Ordering::Release);
    }
    if let Some(w) = wake {
        w();
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn infer_home_dir(dir: Option<&str>, project_dir: Option<&str>) -> String {
    dir.map(opencode_kit::path::infer_home)
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| opencode_kit::path::infer_home(project_dir.unwrap_or_default()))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn probe_http(server: &opencode_kit::client::Server, conn: &ServerConn) -> (ProbeResult, Option<u32>) {
    if server.is_p2p() {
        let p = opencode_kit::servers::probe::probe_server_conn(server, HEALTH_PROBE_TIMEOUT, opencode_kit::servers::probe::PROBE_RETRIES, opencode_kit::servers::probe::PROBE_RETRY_DELAY);
        return (opencode_kit::async_task::block_on_fast(p), None);
    }
    if let Some(http) = conn.http().filter(|_| !conn.builtin()) {
        let p = opencode_kit::servers::probe::probe_with(http, HEALTH_PROBE_TIMEOUT, opencode_kit::servers::probe::PROBE_RETRIES, opencode_kit::servers::probe::PROBE_RETRY_DELAY);
        return (opencode_kit::async_task::block_on_fast(p), None);
    }
    // Sidecar carries its resolved Basic auth header on `server`, so probe with the same
    // 2-retry / 100 ms linear backoff policy on transport errors as `checkServerHealth`.
    let deadline = rune::time::Instant::now() + HEALTH_PROBE_TIMEOUT;
    let mut count = 0u32;
    loop {
        let remaining = deadline.saturating_duration_since(rune::time::Instant::now());
        if remaining.is_zero() {
            return (ProbeResult::Unreachable, None);
        }
        match opencode_kit::async_task::block_on_fast(server.get_within("/api/info", remaining)) {
            Ok(v) => match opencode_kit::servers::probe::ServerInfo::from_json(&v) {
                Some(info) => {
                    let pid = info.pid.and_then(|p| u32::try_from(p).ok());
                    return (
                        ProbeResult::Healthy {
                            version: Some(info.version),
                            hostname: info.hostname.filter(|h| !h.is_empty()),
                        },
                        pid,
                    );
                }
                None => return (ProbeResult::Unreachable, None),
            },
            Err(e) if matches!(e.status(), Some(401 | 403)) => return (ProbeResult::Unauthorized, None),
            Err(e) if count < opencode_kit::servers::probe::PROBE_RETRIES
                && matches!(e.kind, opencode_kit::wire_error::WireKind::Unreachable(_) | opencode_kit::wire_error::WireKind::Dropped(_) | opencode_kit::wire_error::WireKind::Tls(_)) =>
            {
                count += 1;
                let wait = opencode_kit::servers::probe::PROBE_RETRY_DELAY * count;
                if rune::time::Instant::now() + wait >= deadline {
                    return (ProbeResult::Unreachable, None);
                }
                rune::task::sleep(wait);
            }
            Err(_) => return (ProbeResult::Unreachable, None),
        }
    }
}

#[cfg(target_arch = "wasm32")]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn deliver_probe(
    send: &Sender<Answer>, has_answers: &AtomicBool, wake: Option<&rune::Waker>,
    key: ServerKey, attempt: Attempt, (result, pid, fresh): (ProbeResult, Option<u32>, bool),
) -> bool {
    let healthy = matches!(result, ProbeResult::Healthy { .. });
    deliver(send, has_answers, wake, Answer::Probe { key, attempt, result, pid, fresh, sidecar_gen: 0, notice_gen: 0, discovered: None });
    healthy
}

#[cfg(target_arch = "wasm32")]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn deliver_home(
    send: &Sender<Answer>, has_answers: &AtomicBool, wake: Option<&rune::Waker>,
    key: ServerKey, dir: Option<String>, project_dir: Option<String>,
) {
    deliver(send, has_answers, wake, Answer::Home { key, home: infer_home_dir(dir.as_deref(), project_dir.as_deref()) });
}

/// On `wasm32`, runs `/api/info` through `opencode_kit::client::web::probe_info_cached` (shared
/// single-flight + 750 ms cache with `client::web::lifecycle` resume probes, using zero JSPI
/// fibers) and fetches `/api/location` once on first healthy answer to infer the home folder.
#[cfg(target_arch = "wasm32")]
fn probe(host: &dyn ServerRuntimeHost, key: &ServerKey, attempt: Attempt) -> Option<ProbeResult> {
    if key.is_sidecar() && super::local_server_disabled() {
        return None;
    }
    let conn = HEALTH.with_borrow(|h| h.conns.get(key).cloned())?;
    let server = super::registry::server_for(&conn)?;
    let wake = host.inbox_or_window_waker();
    let ask_home = HEALTH.with_borrow(|h| !h.homes.contains_key(key));
    let (send, has_answers) = HEALTH.with_borrow(|h| (h.answers.0.clone(), h.has_answers.clone()));
    let key = key.clone();
    drop(opencode_kit::async_task::spawn_async("server-health", async move {
        let outcome = opencode_kit::client::web::probe_info_fresh(
            &server, HEALTH_PROBE_TIMEOUT, opencode_kit::client::web::ProbePolicy::Cached, None,
        ).await;
        let healthy = deliver_probe(&send, &has_answers, wake.as_ref(), key.clone(), attempt, outcome);
        if ask_home && healthy
            && let Ok((dir, project_dir)) = server.get_json_with("/api/location", opencode_kit::project::parse_location_dirs_bytes).await
        {
            deliver_home(&send, &has_answers, wake.as_ref(), key, dir, project_dir);
        }
    }));
    None
}

/// Runs `checkServerHealth` on a worker thread and fetches `/api/location` once on first healthy
/// answer to infer the server's home folder (`loadPathQuery`).
#[cfg(not(target_arch = "wasm32"))]
fn probe(host: &dyn ServerRuntimeHost, key: &ServerKey, attempt: Attempt) -> Option<ProbeResult> {
    if key.is_sidecar() && super::local_server_disabled() {
        return None;
    }
    let conn = HEALTH.with_borrow(|h| h.conns.get(key).cloned())?;
    let server = super::registry::server_for(&conn)?;
    let discover_sidecar = key.is_sidecar() && !super::has_explicit_server() && !super::local_server_disabled();
    let local_sidecar = discover_sidecar && super::runtime::is_local_sidecar(key);
    let ask_home = HEALTH.with_borrow(|h| !h.homes.contains_key(key));
    if !discover_sidecar
        && !ask_home
        && let Some(cred) = conn.credentials().auth
        && let Some(cached) = HEALTH.with_borrow(|h| {
            let now = rune::time::Instant::now();
            h.recent.get(&cred).and_then(|(res, exp)| (now < *exp).then(|| res.clone()))
        })
    {
        return Some(cached);
    }
    let wake = host.inbox_or_window_waker();
    let (send, has_answers) = HEALTH.with_borrow(|h| (h.answers.0.clone(), h.has_answers.clone()));
    let probe_sidecar = super::adapter::server_env().probe_sidecar;
    let key = key.clone();
    opencode_plugin_runtime::tasks::run_health(move || {
        let outcome = if key.is_sidecar() {
            probe_sidecar(server, &conn, discover_sidecar)
        } else {
            let (result, pid) = probe_http(&server, &conn);
            super::host::NativeProbeOutcome { server, result, pid, sidecar_gen: 0, notice_gen: 0, discovered: None }
        };
        let healthy = matches!(outcome.result, ProbeResult::Healthy { .. });
        deliver(&send, &has_answers, wake.as_ref(), Answer::Probe {
            key: key.clone(),
            attempt,
            result: outcome.result,
            pid: outcome.pid,
            fresh: true,
            sidecar_gen: outcome.sidecar_gen,
            notice_gen: outcome.notice_gen,
            discovered: outcome.discovered,
        });
        if !ask_home || !healthy {
            return;
        }
        let home = if local_sidecar && outcome.server.is_local() {
            // The managed local sidecar runs on this machine with `current_dir(home)`. Use the
            // local home directly instead of `GET /api/location`, which resolves and unarchives it.
            crate::dirs::home()
        } else {
            let Ok((dir, project_dir)) = opencode_kit::async_task::block_on_fast(
                outcome.server.get_json_with("/api/location", opencode_kit::project::parse_location_dirs_bytes),
            ) else {
                return;
            };
            infer_home_dir(dir.as_deref(), project_dir.as_deref())
        };
        deliver(&send, &has_answers, wake.as_ref(), Answer::Home { key, home });
    });
    None
}
