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
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use opencode_kit::servers::ServerKey;
use opencode_servers::ServerConn;
use opencode_servers::health::{self, Effect, Event, Health, Indicator, Input, ProbeResult};
use rune::Tx;
use rune::machine::Attempt;

use crate::App;

/// The poll's timer (`TimerStart` / `TimerStop`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Timer {
    #[default]
    Stopped,
    /// The next poll is due at this app clock time.
    Every { due: f64, interval: f64 },
}

/// Per-window armed wake state so `health::poll` schedules each 10 s deadline once per window
/// rather than re-pushing a wake deadline on every poll.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum HealthWake {
    #[default]
    Idle,
    Armed { due: f64 },
}

pub(crate) static HEALTH_WAKE: opencode_kernel::Slot<std::cell::Cell<HealthWake>> = opencode_kernel::Slot::new();

fn sync_wake(s: &App, want_due: Option<f64>, tx: &mut Tx) {
    let now = *s.clock;
    let Some(cell) = s.kernel.slots.try_untracked(&HEALTH_WAKE) else {
        if let Some(due) = want_due {
            tx.wake_at(due);
        }
        return;
    };
    let next = match (cell.get(), want_due) {
        (_, None) => HealthWake::Idle,
        (HealthWake::Armed { due: prev }, Some(due)) if prev > now + 1e-6 && prev <= due + 1e-6 => return,
        (_, Some(due)) => {
            tx.wake_at(due);
            HealthWake::Armed { due }
        }
    };
    cell.set(next);
}

enum Answer {
    Probe {
        key: ServerKey,
        attempt: Attempt,
        result: ProbeResult,
        pid: Option<u32>,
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
fn page_hidden() -> bool {
    web_sys::window()
        .and_then(|win| js_sys::Reflect::get(&win, &"document".into()).ok())
        .filter(|v| !v.is_null() && !v.is_undefined())
        .and_then(|doc| js_sys::Reflect::get(&doc, &"hidden".into()).ok())
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

#[cfg(not(target_arch = "wasm32"))]
fn page_hidden() -> bool {
    false
}

struct Runtime {
    state: health::State,
    timer: Timer,
    inputs: Vec<Input>,
    /// The connection each probe uses, by server.
    conns: HashMap<ServerKey, ServerConn>,
    /// On `wasm32`, saved `servers.json` keys whose exact `(canonical_url, auth)` matches
    /// `"sidecar"` alias onto `"sidecar"`'s single health poller while keeping Settings rows intact.
    #[cfg(target_arch = "wasm32")]
    aliases: HashMap<ServerKey, ServerKey>,
    /// What each server's `/api/info` last called its machine (`store.hostnames`).
    hostnames: HashMap<ServerKey, String>,
    /// Each server's home folder, inferred from where it runs (`loadPathQuery`), for `~`.
    homes: HashMap<ServerKey, String>,
    /// Native 750 ms response deduplication cache keyed by endpoint credentials (populated only
    /// on genuine network answers so cache hits never extend TTL).
    #[cfg(not(target_arch = "wasm32"))]
    recent: HashMap<String, (ProbeResult, rune::time::Instant)>,
    answers: (Sender<Answer>, Receiver<Answer>),
    has_answers: Arc<AtomicBool>,
    waiters: u64,
    /// `retry` callers whose every probe answered, until they ask ([`resolved`]).
    resolved: HashSet<u64>,
    version: u64,
    /// Last `(servers::version, server_sources::version, runtime::sidecar_stamp, source_ver, local_server_version)` synced.
    registry_stamp: Option<(u64, u64, u64, u64, u64)>,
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
            conns: HashMap::new(),
            #[cfg(target_arch = "wasm32")]
            aliases: HashMap::new(),
            hostnames: HashMap::new(),
            homes: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            recent: HashMap::new(),
            answers: channel(),
            has_answers: Arc::new(AtomicBool::new(false)),
            waiters: 0,
            resolved: HashSet::new(),
            version: 0,
            registry_stamp: None,
        }
    }
}

thread_local! {
    static HEALTH: RefCell<Runtime> = RefCell::default();
}

/// Server `key`'s health; None while nothing is known.
pub fn get(key: &ServerKey) -> Option<Health> {
    HEALTH.with_borrow(|h| h.state.health(h.resolve(key)))
}

/// The status mark a row shows for server `key` (`selectServerIndicator`).
pub fn indicator(key: &ServerKey) -> Indicator {
    health::indicator(get(key).as_ref())
}

/// Whether server `key`'s latest health probe answered HTTP 401/403 (`isServerUnauthorized`).
pub fn is_unauthorized(key: &ServerKey) -> bool {
    health::is_unauthorized(get(key).as_ref())
}

/// The hostname server `key` last reported.
pub fn hostname(key: &ServerKey) -> Option<String> {
    HEALTH.with_borrow(|h| h.hostnames.get(h.resolve(key)).cloned())
}

/// Server `key`'s home folder, as Desktop infers it from where the server runs
/// (`inferHomeDirectory(location.directory) || inferHomeDirectory(location.project.directory)`);
/// None until it has answered, or when it runs outside a home.
pub fn home(key: &ServerKey) -> Option<String> {
    HEALTH.with_borrow(|h| h.homes.get(h.resolve(key)).cloned()).filter(|h| !h.is_empty())
}

/// Changes whenever any server's health does.
pub fn version() -> u64 {
    HEALTH.with_borrow(|h| h.version)
}

/// Probes every server now (`retry`), as Home's and Settings' Retry do; [`resolved`] says when
/// each answered. None without a server.
pub fn retry(s: &App, tx: &mut Tx) -> Option<u64> {
    if !s.live() {
        return None;
    }
    let (id, before, fx) = HEALTH.with_borrow_mut(|h| {
        let before = shown(h);
        h.waiters += 1;
        (h.waiters, before, health::step(&mut h.state, Event::RetryRequested(h.waiters)))
    });
    run(s, before, fx, tx);
    Some(id)
}

/// Probes every server now without registering a waiter ID (for fire-and-forget callers such as
/// network-change recovery, avoiding leaking unconsumed IDs in `resolved`).
pub fn retry_quiet(s: &App, tx: &mut Tx) {
    if !s.live() {
        return;
    }
    let keys: Vec<ServerKey> = HEALTH.with_borrow(|h| h.state.entries.iter().map(|(k, _)| k.clone()).collect());
    for key in keys {
        nudge(s, &key, tx);
    }
}

/// Probes server `key` now: its event stream dropped or came back, so Home's mark and the
/// server's tabs follow at once rather than at the next 10 s poll.
pub fn nudge(s: &App, key: &ServerKey, tx: &mut Tx) {
    if !s.live() {
        return;
    }
    let key = HEALTH.with_borrow(|h| h.resolve(key).clone());
    dispatch(s, Event::Nudged(key), tx);
}

/// Server `key`'s event stream opened (`up`) or dropped: stands down the 10 s periodic poll once
/// settled `Healthy`, and resumes polling with an immediate probe on drop (`reconnect.rs:304-306`).
pub fn streaming(s: &App, key: &ServerKey, up: bool, tx: &mut Tx) {
    if !s.live() {
        return;
    }
    let key = HEALTH.with_borrow(|h| h.resolve(key).clone());
    dispatch(s, Event::Streaming { key, up }, tx);
}

/// Whether `retry` caller `id`'s probes have all answered (it's forgotten once asked).
pub fn resolved(id: u64) -> bool {
    HEALTH.with_borrow_mut(|h| h.resolved.remove(&id))
}

/// Each poll: the registry's changes reach the machine, answers that came in land, and a due
/// poll probes again. True when a server's health changed.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if !s.live() {
        return super::dialog::poll(s, tx);
    }
    // On `wasm32`, defer initial health probes until launch probing exits so background `/api/info`
    // requests never contend with `opencode-first` on the 4-fiber JSPI pool (`launch::first_reads`
    // wakes the next turn as soon as `Phase::Probing` settles).
    #[cfg(target_arch = "wasm32")]
    if crate::launch::waiting(s) {
        return super::dialog::poll(s, tx);
    }
    let before = version();
    let reg_stamp = (
        super::version(),
        crate::plugin_host::server_sources::version(),
        super::runtime::sidecar_stamp(),
        rune::Tracked::version(&s.source),
        super::local_server_version(),
    );
    let synced = if HEALTH.with_borrow(|h| h.registry_stamp == Some(reg_stamp)) {
        None
    } else {
        let entries = super::registry::list(s);
        #[cfg(target_arch = "wasm32")]
        let (aliases, inputs) = {
            let aliases = sidecar_aliases(&entries);
            let inputs: Vec<Input> = entries.iter().filter(|e| !aliases.contains_key(&e.key())).map(|e| Input::of(&e.conn)).collect();
            (aliases, inputs)
        };
        #[cfg(not(target_arch = "wasm32"))]
        let inputs: Vec<Input> = entries.iter().map(|e| Input::of(&e.conn)).collect();
        HEALTH.with_borrow_mut(|h| {
            h.registry_stamp = Some(reg_stamp);
            #[cfg(target_arch = "wasm32")]
            if h.inputs == inputs && h.aliases == aliases {
                return None;
            }
            #[cfg(not(target_arch = "wasm32"))]
            if h.inputs == inputs {
                return None;
            }
            #[cfg(target_arch = "wasm32")]
            { h.aliases = aliases; }
            h.conns = entries.into_iter().map(|e| (e.key(), e.conn)).collect();
            let prev = shown(h);
            h.inputs.clone_from(&inputs);
            if h.inputs.capacity() > 64 && h.inputs.len() < 16 {
                h.inputs.shrink_to(16);
            }
            Some((prev, health::step(&mut h.state, Event::ServersSynced(inputs))))
        })
    };
    if let Some((prev, fx)) = synced {
        run(s, prev, fx, tx);
    }
    let answers: Vec<Answer> = if HEALTH.with_borrow(|h| h.has_answers.swap(false, Ordering::AcqRel)) {
        HEALTH.with_borrow(|h| h.answers.1.try_iter().collect())
    } else {
        Vec::new()
    };
    for a in answers {
        let (key, attempt, result, pid, sidecar_gen, notice_gen, discovered) = match a {
            Answer::Home { key, home } => {
                if key.is_sidecar() && super::local_server_disabled() {
                    continue;
                }
                HEALTH.with_borrow_mut(|h| {
                    h.homes.insert(key, home);
                    h.version += 1;
                });
                continue;
            }
            Answer::Probe { key, attempt, result, pid, sidecar_gen, notice_gen, discovered } => {
                (key, attempt, result, pid, sidecar_gen, notice_gen, discovered)
            }
        };
        if key.is_sidecar() && super::local_server_disabled() {
            continue;
        }
        let current_attempt = HEALTH.with_borrow(|h| {
            matches!(
                h.state.get(&key),
                Some(health::Slot::Checking { attempt: current, .. } | health::Slot::Refreshing { attempt: current, .. })
                    if *current == attempt
            )
        });
        if !current_attempt {
            continue;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let fresh_sidecar = !key.is_sidecar()
            || (sidecar_gen == super::sidecar::published_version()
                && !(discovered.as_ref().is_some_and(|d| d.1)
                    && super::sidecar::managed()
                    && super::sidecar::is_starting()));
        #[cfg(target_arch = "wasm32")]
        let fresh_sidecar = {
            let _ = (pid, sidecar_gen, notice_gen);
            true
        };
        if key.is_sidecar()
            && fresh_sidecar
            && let ProbeResult::Healthy { version: Some(version), .. } = &result
        {
            #[cfg(not(target_arch = "wasm32"))]
            super::sidecar::observe_running_service(pid, version, notice_gen);
            crate::plugin_host::servers::set_own_version(s, version);
        }
        if fresh_sidecar
            && let Some((actual, _)) = discovered
            && crate::servers::runtime::own_server()
                .as_ref()
                .is_none_or(|o| o.base != actual.base || o.auth_header() != actual.auth_header())
        {
            crate::servers::runtime::set_sidecar(&actual);
            let entries = super::registry::list(s);
            #[cfg(target_arch = "wasm32")]
            let (aliases, inputs) = {
                let aliases = sidecar_aliases(&entries);
                let inputs: Vec<Input> = entries.iter().filter(|e| !aliases.contains_key(&e.key())).map(|e| Input::of(&e.conn)).collect();
                (aliases, inputs)
            };
            #[cfg(not(target_arch = "wasm32"))]
            let inputs: Vec<Input> = entries.iter().map(|e| Input::of(&e.conn)).collect();
            let (prev, fx) = HEALTH.with_borrow_mut(|h| {
                let prev = shown(h);
                #[cfg(target_arch = "wasm32")]
                { h.aliases = aliases; }
                h.conns = entries.into_iter().map(|e| (e.key(), e.conn)).collect();
                h.inputs.clone_from(&inputs);
                if h.inputs.capacity() > 64 && h.inputs.len() < 16 {
                    h.inputs.shrink_to(16);
                }
                h.registry_stamp = Some((
                    super::version(),
                    crate::plugin_host::server_sources::version(),
                    super::runtime::sidecar_stamp(),
                    rune::Tracked::version(&s.source),
                    super::local_server_version(),
                ));
                (prev, health::step(&mut h.state, Event::ServersSynced(inputs)))
            });
            run(s, prev, fx, tx);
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
        dispatch(s, Event::ProbeSettled { key, attempt, result }, tx);
    }
    let due = HEALTH.with_borrow(|h| match h.timer {
        Timer::Every { due, .. } => Some(due),
        Timer::Stopped => None,
    });
    if let Some(due) = due {
        // Suspend periodic 10 s `/api/info` polling while the browser tab is hidden; resume as
        // soon as the tab becomes visible again.
        if page_hidden() {
            sync_wake(s, None, tx);
        } else {
            if due <= *s.clock {
                let (prev, fx) = HEALTH.with_borrow_mut(|h| {
                    let prev = shown(h);
                    if let Timer::Every { interval, .. } = h.timer {
                        h.timer = Timer::Every { due: *s.clock + interval, interval };
                    }
                    (prev, health::step(&mut h.state, Event::PollDue))
                });
                run(s, prev, fx, tx);
            }
            let next_due = HEALTH.with_borrow(|h| match h.timer {
                Timer::Every { due, .. } => Some(due),
                Timer::Stopped => None,
            });
            sync_wake(s, next_due, tx);
        }
    } else {
        sync_wake(s, None, tx);
    }
    let health_changed = version() != before;
    super::dialog::poll(s, tx) || health_changed
}

type Shown = Vec<(ServerKey, Health, Option<String>)>;

fn dispatch(s: &App, event: Event, tx: &mut Tx) {
    let (before, fx) = HEALTH.with_borrow_mut(|h| {
        let before = shown(h);
        (before, health::step(&mut h.state, event))
    });
    run(s, before, fx, tx);
}

fn run(s: &App, before: Shown, fx: rune::machine::Effects<Effect>, tx: &mut Tx) {
    // Only what rows show moves the version and asks for a frame: an answer that says what the
    // last one did (an unreachable server's every 10 s) changes nothing on screen.
    let mut changed = false;
    let mut known = Vec::new();
    for effect in fx {
        match effect {
            Effect::Probe { key, attempt, .. } => {
                if let Some(result) = probe(s, &key, attempt) {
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
                crate::servers::runtime::reported(&probe);
                #[cfg(target_arch = "wasm32")]
                for m in &mirrored {
                    crate::servers::runtime::reported(m);
                }
            }
            Effect::TimerStart { interval_ms } => {
                let interval = interval_ms as f64 / 1000.0;
                let due = *s.clock + interval;
                HEALTH.with_borrow_mut(|h| h.timer = Timer::Every { due, interval });
                sync_wake(s, (!page_hidden()).then_some(due), tx);
            }
            Effect::TimerStop => {
                HEALTH.with_borrow_mut(|h| h.timer = Timer::Stopped);
                sync_wake(s, None, tx);
            }
            Effect::ResolveWaiters(ids) => {
                HEALTH.with_borrow_mut(|h| h.resolved.extend(ids));
                changed = true;
            }
        }
    }
    changed |= HEALTH.with_borrow(shown) != before;
    if changed {
        HEALTH.with_borrow_mut(|h| h.version += 1);
        tx.instant();
    }
    for (key, attempt, result) in known {
        dispatch(s, Event::ProbeSettled { key, attempt, result }, tx);
    }
}

#[cfg(target_arch = "wasm32")]
fn sidecar_aliases(entries: &[super::registry::Entry]) -> HashMap<ServerKey, ServerKey> {
    let mut out = HashMap::new();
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
#[cfg(not(target_arch = "wasm32"))]
fn probe_http(server: &opencode_kit::client::Server, conn: &ServerConn) -> (ProbeResult, Option<u32>) {
    if let Some(http) = conn.http().filter(|_| !conn.builtin()) {
        return (
            opencode_kit::servers::probe::probe_with(
                http,
                HEALTH_PROBE_TIMEOUT,
                opencode_kit::servers::probe::PROBE_RETRIES,
                opencode_kit::servers::probe::PROBE_RETRY_DELAY,
            ),
            None,
        );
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
        match server.get_within("/api/info", remaining) {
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

/// On `wasm32`, runs `/api/info` through `opencode_kit::client::web::probe_info_cached` (shared
/// single-flight + 750 ms cache with `client::web::lifecycle` resume probes, using zero JSPI
/// fibers) and fetches `/api/location` once on first healthy answer to infer the home folder.
#[cfg(target_arch = "wasm32")]
fn probe(s: &App, key: &ServerKey, attempt: Attempt) -> Option<ProbeResult> {
    if key.is_sidecar() && super::local_server_disabled() {
        return None;
    }
    let conn = HEALTH.with_borrow(|h| h.conns.get(key).cloned())?;
    let server = super::registry::server_for(&conn)?;
    let wake = s.launch.inbox_wake.clone().or_else(|| (*s.waker).clone());
    let ask_home = HEALTH.with_borrow(|h| !h.homes.contains_key(key));
    let (send, has_answers) = HEALTH.with_borrow(|h| (h.answers.0.clone(), h.has_answers.clone()));
    let key = key.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let (result, pid) = opencode_kit::client::web::probe_info_cached(
            &server,
            HEALTH_PROBE_TIMEOUT,
            opencode_kit::client::web::ProbePolicy::Cached,
            None,
        )
        .await;
        let healthy = matches!(result, ProbeResult::Healthy { .. });
        if send
            .send(Answer::Probe {
                key: key.clone(),
                attempt,
                result,
                pid,
                sidecar_gen: 0,
                notice_gen: 0,
                discovered: None,
            })
            .is_ok()
        {
            has_answers.store(true, Ordering::Release);
        }
        if let Some(w) = &wake {
            w();
        }
        if ask_home && healthy {
            crate::plugin_host::tasks::run_health(move || {
                let Ok((dir, project_dir)) = server.get_json_with("/api/location", opencode_kit::project::parse_location_dirs_bytes) else { return };
                let home = dir
                    .as_deref()
                    .map(opencode_kit::path::infer_home)
                    .filter(|h| !h.is_empty())
                    .unwrap_or_else(|| opencode_kit::path::infer_home(project_dir.as_deref().unwrap_or_default()));
                if send.send(Answer::Home { key, home }).is_ok() {
                    has_answers.store(true, Ordering::Release);
                }
                if let Some(w) = &wake {
                    w();
                }
            });
        }
    });
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn server_from_local(svc: opencode_kit::local_service::LocalService) -> opencode_kit::client::Server {
    let srv = opencode_kit::client::Server::anonymous(&svc.base);
    match svc.password.as_deref() {
        Some(pw) => srv.with_password(pw),
        None => srv,
    }
}

/// Resolves the managed local sidecar target without adopting an outdated daemon or dead `:4096`.
#[cfg(not(target_arch = "wasm32"))]
fn managed_sidecar_candidate(
    default: &opencode_kit::client::Server,
    sidecar_gen: u64,
    skip_unreachable: bool,
) -> Option<opencode_kit::client::Server> {
    if sidecar_gen > 0 && let Some(published) = super::sidecar::current() {
        return (!skip_unreachable || published.reachable()).then_some(published);
    }
    let candidate = super::sidecar::registration_file_cached().map_or_else(
        || Some(opencode_kit::local_service::discover_local_server(default)),
        |file| {
            opencode_kit::local_service::read_local_service_from(&[file])
                .map(server_from_local)
                .filter(|c| !skip_unreachable || c.reachable())
        },
    );
    candidate.filter(super::sidecar::head_start_matches)
}

/// Runs `checkServerHealth` on a worker thread and fetches `/api/location` once on first healthy
/// answer to infer the server's home folder (`loadPathQuery`).
#[cfg(not(target_arch = "wasm32"))]
fn probe(s: &App, key: &ServerKey, attempt: Attempt) -> Option<ProbeResult> {
    if key.is_sidecar() && super::local_server_disabled() {
        return None;
    }
    let conn = HEALTH.with_borrow(|h| h.conns.get(key).cloned())?;
    let server = super::registry::server_for(&conn)?;
    let discover_sidecar = key.is_sidecar() && !super::has_explicit_server() && !super::local_server_disabled();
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
    let wake = s.launch.inbox_wake.clone().or_else(|| (*s.waker).clone());
    let (send, has_answers) = HEALTH.with_borrow(|h| (h.answers.0.clone(), h.has_answers.clone()));
    let key = key.clone();
    crate::plugin_host::tasks::run_health(move || {
        let (mut sidecar_gen, mut notice_gen) =
            if key.is_sidecar() { super::sidecar::probe_tokens() } else { (0, 0) };
        let managed = discover_sidecar && super::sidecar::managed();
        let unversioned_idle = managed && super::sidecar::bundled_probe_version().is_none() && !super::sidecar::is_starting();
        let (mut server, mut accepted) = if managed {
            managed_sidecar_candidate(&server, sidecar_gen, unversioned_idle).map_or_else(|| (server, false), |c| (c, true))
        } else if discover_sidecar {
            (opencode_kit::local_service::discover_local_server(&server), true)
        } else {
            (server, true)
        };
        let (mut result, mut pid) = if accepted { probe_http(&server, &conn) } else { (ProbeResult::Unreachable, None) };
        let mut from_fallback = false;
        if unversioned_idle
            && (!accepted || matches!(result, ProbeResult::Unreachable | ProbeResult::Unauthorized))
            && !super::sidecar::is_starting()
        {
            let (fallback, up) = opencode_kit::local_service::discover_local_reach(&server, None);
            if up != Some(false)
                && (!accepted || fallback.base != server.base || fallback.auth_header() != server.auth_header())
                && super::sidecar::published_version() == sidecar_gen
                && !super::sidecar::is_starting()
            {
                let (fb_res, fb_pid) = probe_http(&fallback, &conn);
                if super::sidecar::published_version() == sidecar_gen && !super::sidecar::is_starting() {
                    (result, pid, server, accepted, from_fallback) = (fb_res, fb_pid, fallback, true, true);
                }
            }
        }
        let (server, result, pid, accepted) = if matches!(result, ProbeResult::Unreachable | ProbeResult::Unauthorized)
            && managed
            && super::sidecar::published_version() == sidecar_gen
            && !super::sidecar::is_starting()
        {
            match super::sidecar::reconnect_with_tokens() {
                Ok((restarted, tokens)) => {
                    (sidecar_gen, notice_gen, from_fallback) = (tokens.0, tokens.1, false);
                    let (res, pid) = probe_http(&restarted, &conn);
                    (restarted, res, pid, true)
                }
                Err(_) => (server, result, pid, accepted),
            }
        } else {
            (server, result, pid, accepted)
        };
        let healthy = matches!(result, ProbeResult::Healthy { .. });
        let discovered = (discover_sidecar && (!managed || (accepted && healthy))).then(|| (server.clone(), from_fallback));
        if send
            .send(Answer::Probe {
                key: key.clone(),
                attempt,
                result,
                pid,
                sidecar_gen,
                notice_gen,
                discovered,
            })
            .is_ok()
        {
            has_answers.store(true, Ordering::Release);
        }
        if let Some(w) = &wake {
            w();
        }
        let Some((dir, project_dir)) = (ask_home && healthy)
            .then(|| server.get_json_with("/api/location", opencode_kit::project::parse_location_dirs_bytes).ok())
            .flatten()
        else { return };
        let home = dir
            .as_deref()
            .map(opencode_kit::path::infer_home)
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| opencode_kit::path::infer_home(project_dir.as_deref().unwrap_or_default()));
        if send.send(Answer::Home { key, home }).is_ok() {
            has_answers.store(true, Ordering::Release);
        }
        if let Some(w) = &wake {
            w();
        }
    });
    None
}
