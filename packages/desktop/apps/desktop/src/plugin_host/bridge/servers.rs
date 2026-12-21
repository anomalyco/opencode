//! The app's registry of servers besides its own (Desktop's `Server` registry): the ones plugins'
//! server sources list (`ServerSource:SetEntries`), keyed `<plugin>:<id>`, ordered by
//! their source's `order`, checked for health once they're ready (their version, as Desktop's
//! health poll reads it); then the ones added by address (`crate::servers`), keyed by it. Every
//! window shares it: servers are added to the app, not switched to.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use opencode_kit::json::lenient::{KeyStr, StrictIgnored, StrictLenientString, strict_map};
use opencode_kit::servers::HttpBase;
use opencode_servers::plugin_server::{self, PluginEntry, PluginStage};
use opencode_plugin_spec::ServerState;
use rune::Tx;
use rune::machine::Attempt;

use crate::App;

pub use opencode_plugin_runtime::server_sources::ServerRec;

/// A server in the registry with what the app knows of it.
#[derive(Clone, Debug)]
pub struct Contributed {
    /// `<plugin>:<id>`, or the address of one added by address.
    pub key: String,
    pub rec: ServerRec,
    /// Added by address (`crate::servers`), rather than by a plugin.
    address: bool,
}

impl Contributed {
    /// Added by address, rather than by a plugin.
    pub fn by_address(&self) -> bool {
        self.address
    }
}

/// Every contributed server, its source's `order` first, then as listed.
pub fn all(_app: &App) -> Vec<Contributed> {
    // Server sources' entries, shared by every window; a window half draws their rows.
    let mut out: Vec<(i64, Contributed)> = super::server_sources::all().into_iter().map(|(plugin, order, rec)| (order, Contributed { key: format!("{plugin}:{}", rec.id), rec, address: false })).collect();
    out.sort_by_key(|(order, _)| *order);
    // Then the servers added by address, as Desktop lists its stored ones after those provided.
    let by_address = crate::servers::list().into_iter().map(|s| Contributed {
        key: s.url.clone(),
        rec: ServerRec { source: "http".into(), id: s.url.clone(), name: s.label(), label: String::new(), state: ServerState::Ready, url: s.url, password: s.password.unwrap_or_default(), listed: true, managed: false },
        address: true,
    });
    out.into_iter().map(|(_, c)| c).chain(by_address).collect()
}

/// What sources list changed: checks the health of servers that became ready, and forgets it
/// for the ones that aren't any more (a plugin source whose list isn't complete keeps it).
pub fn changed(app: &mut App, tx: &mut Tx) {
    tx.instant();
    let servers = all(app);
    let pending = super::server_sources::pending_sources();
    let facts = &mut app.plugins.shared.facts;
    let before_health = facts.health.len();
    facts.health.retain(|key, _| servers.iter().any(|s| &s.key == key && s.rec.state == ServerState::Ready) || pending.iter().any(|(plugin, _)| key.strip_prefix(plugin.as_str()).is_some_and(|rest| rest.starts_with(':'))));
    if facts.health.len() != before_health {
        facts.health_version = facts.health_version.wrapping_add(1);
    }
    sync_actions_with(&servers);
    sync_wake(app, earliest_timeout(), tx);
    flush_removed(app, tx);
    let fresh: Vec<Contributed> = servers.into_iter().filter(|s| !s.by_address() && s.rec.state == ServerState::Ready && !s.rec.url.is_empty() && !app.plugins.checking.contains(&s.key)).filter(|s| !app.plugins.shared.facts.health.contains_key(&s.key)).collect();
    for s in fresh {
        app.plugins.checking.insert(s.key.clone());
        let deliver = app.deliverer();
        crate::plugin_host::tasks::run_health_async(async move {
            let server = opencode_kit::client::Server::new(&s.rec.url).with_password(&s.rec.password);
            let version = server.get_json_with("/api/info", parse_info_version_bytes).await.ok().flatten();
            deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
                app.plugins.checking.remove(&s.key);
                let still = all(app).into_iter().any(|c| c.key == s.key && c.rec.url == s.rec.url && c.rec.state == ServerState::Ready);
                if let (Some(v), true) = (version, still) {
                    let health = &mut app.plugins.shared.facts.health;
                    let moved = health.get(&s.key).map(String::as_str) != Some(v.as_str());
                    health.insert(s.key.clone(), v);
                    if moved {
                        app.plugins.shared.facts.health_version =
                            app.plugins.shared.facts.health_version.wrapping_add(1);
                    }
                    crate::plugin_host::bump();
                    tx.instant();
                }
            }));
        });
    }
}

/// Updates the cached version of the app's own server from `servers::health` without spawning
/// a duplicate `/api/info` probe.
pub fn set_own_version(app: &mut App, version: &str) {
    let v = version.trim();
    if v.is_empty() || app.plugins.shared.facts.server_version.as_deref() == Some(v) {
        return;
    }
    app.plugins.shared.facts.server_version = Some(v.to_owned());
    app.plugins.shared.facts.health_version = app.plugins.shared.facts.health_version.wrapping_add(1);
    crate::plugin_host::bump();
}

/// On `wasm32`, `servers::health` populates `facts.server_version` via [`set_own_version`] once
/// launch probing exits, avoiding a redundant boot-time `/api/info` JSPI fiber.
#[cfg(target_arch = "wasm32")]
pub fn read_own_version(_app: &mut App) {}

/// Reads the app's own server's version (`/api/info`) for plugins that compare against it.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_own_version(app: &mut App) {
    if crate::servers::local_server_disabled() {
        return;
    }
    let crate::Source::Live { server, .. } = &*app.source else { return };
    let server = if crate::servers::sidecar::managed() {
        // Deferred windowed launches hold the undiscovered default-port placeholder at boot;
        // let `servers::health` probe the published sidecar rather than an unauthenticated port.
        let Some(actual) = crate::servers::sidecar::current() else { return };
        actual
    } else {
        server.clone()
    };
    let deliver = app.deliverer();
    crate::plugin_host::tasks::run_health_async(async move {
        let version = server.get_json_with("/api/info", parse_info_version_bytes).await.ok().flatten();
        deliver(Box::new(move |app: &mut App, _: &mut Tx| {
            if let Some(v) = version {
                set_own_version(app, &v);
            }
        }));
    });
}

struct InfoVersion(Option<String>);

strict_map!('de, InfoVersion, InfoVersion(None), |map| {
    let mut version = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "version" {
            version = map.next_value::<StrictLenientString>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(InfoVersion(version))
});

fn parse_info_version_bytes(bytes: &[u8]) -> Result<Option<String>, String> {
    opencode_kit::json::from_slice::<InfoVersion>(bytes)
        .map(|v| v.0)
        .map_err(|e| e.to_string())
}

/// Home shows plugin server `key` once it's ready and listed (`Servers:Connect`, kept as the
/// design's deprecated alias): every listed server is live at once (`servers::runtime`), so
/// nothing connects or switches.
pub fn connect(app: &mut App, key: &str, tx: &mut Tx) {
    // One that waits for a sign-in starts it, as Home's Authenticate does.
    let list = all(app);
    sync_actions_with(&list);
    if can_authenticate(key) {
        return authenticate(app, key, tx);
    }
    if !list.into_iter().any(|s| !s.by_address() && s.key == key && s.rec.listed && s.rec.state == ServerState::Ready) {
        return;
    }
    app.focus_server(&opencode_kit::servers::ServerKey::new(key), tx);
}

/// A plugin server's stage (any state but ready).
pub fn stage(state: ServerState) -> PluginStage {
    match state {
        ServerState::Starting => PluginStage::Starting,
        ServerState::Auth => PluginStage::Auth,
        ServerState::Failed => PluginStage::Failed,
        ServerState::Incompatible => PluginStage::Incompatible,
        ServerState::Stopped | ServerState::Ready => PluginStage::Stopped,
    }
}

/// What the app reads of plugin server `c`'s entry (`PluginEntrySnapshot`).
fn entry(c: &Contributed) -> PluginEntry {
    if c.rec.state != ServerState::Ready {
        return PluginEntry::staged(stage(c.rec.state));
    }
    if c.rec.url.is_empty() {
        return PluginEntry { ready: true, stage: PluginStage::Starting, http: None };
    }
    let http = HttpBase::new(&c.rec.url);
    PluginEntry::ready(if c.rec.password.is_empty() { http } else { http.with_password(&c.rec.password) })
}

/// One plugin server's sign-in (`PluginServerState`, [`plugin_server`]) and its timeout, and
/// whether its managed stream was last seen up.
#[derive(Clone, Debug, PartialEq)]
struct Action {
    machine: plugin_server::State,
    timeout: Timeout,
    link: Link,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Timeout {
    Off,
    Due { attempt: Attempt, at: f64 },
}

/// A managed server's reach: a drop (SSE or health) runs the plugin's `reconnect` once until
/// the stream comes back (`on_stream_up`) or a newer health probe (`health::version()`) settles Healthy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Link {
    Unknown,
    Up,
    Reconnecting { since_health_version: u64 },
}

const MAX_REMOVED_LOG: usize = 32;

/// Unique even ASCII `WakeKey` (`b"plg_srvp"`, LSB `0`) for plugin server sign-in timeouts.
const PLUGIN_SERVERS_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x706c_675f_7372_7670);

fn earliest_timeout() -> Option<f64> {
    ACTIONS.with_borrow(|a| {
        a.values()
            .filter_map(|s| match s.timeout {
                Timeout::Due { at, .. } if at.is_finite() => Some(at),
                Timeout::Due { .. } | Timeout::Off => None,
            })
            .reduce(f64::min)
    })
}

fn sync_wake(app: &App, due: Option<f64>, tx: &mut Tx) {
    let armed = &rune::Tracked::untracked(&app.plugins).cover_visit.armed_wake;
    if let Some(at) = due.filter(|d| d.is_finite()) {
        let clock = tx.clock();
        if armed.get().is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) {
            return;
        }
        armed.set(Some(at));
        tx.wake_at_key(PLUGIN_SERVERS_WAKE_KEY, at);
        return;
    }
    if armed.take().is_some() {
        tx.cancel_wake(PLUGIN_SERVERS_WAKE_KEY);
    }
}

thread_local! {
    static ACTIONS: RefCell<HashMap<String, Action>> = RefCell::default();
    /// `connect` tasks that returned, as `(key, attempt, ready)`, for the next poll.
    static SETTLED: RefCell<Vec<(String, Attempt, bool)>> = const { RefCell::new(Vec::new()) };
    /// Last `(server_sources::version, servers::version, health::version)` processed by `poll_actions`.
    static LAST_POLL_STAMP: Cell<Option<(u64, u64, u64)>> = const { Cell::new(None) };
    /// Bounded log of disappeared plugin server keys so every window closes orphaned tabs.
    static REMOVED: RefCell<Vec<(u64, opencode_kit::servers::ServerKey)>> = const { RefCell::new(Vec::new()) };
    static REMOVED_SEQ: Cell<u64> = const { Cell::new(0) };
}

/// Signs in to plugin server `key`, which waits for it (Home's Authenticate, a signed-out tab's
/// Sign in, `plugins.authenticate`, `Servers:Connect`): its source's `connect` runs once, a
/// second press joins it, and 120 s bound the wait.
pub fn authenticate(app: &mut App, key: &str, tx: &mut Tx) {
    sync_actions(app);
    let effects = ACTIONS.with_borrow_mut(|a| a.get_mut(key).map(|slot| plugin_server::step(&mut slot.machine, plugin_server::Event::Authenticate { on_connected: None })));
    run_actions(app, key, effects.unwrap_or_default(), tx);
}

/// Re-authenticates or reconnects a signed-out plugin server `key`: runs `authenticate` when its
/// machine is waiting on auth, otherwise tries the source's `reconnect` then `connect` handler.
/// Returns `true` when a plugin handler was invoked.
pub fn reauthenticate(app: &mut App, key: &str, tx: &mut Tx) -> bool {
    sync_actions(app);
    if can_authenticate(key) {
        authenticate(app, key, tx);
        return true;
    }
    super::server_sources::call(app, key, "reconnect", None, tx)
        || super::server_sources::call(app, key, "connect", None, tx)
}

/// Whether plugin server `key` waits for a sign-in it can start, or one is on its way.
pub fn can_authenticate(key: &str) -> bool {
    ACTIONS.with_borrow(|a| a.get(key).is_some_and(|s| s.machine.can_authenticate()))
}

/// Whether a sign-in of plugin server `key` is on its way.
pub fn authenticating(key: &str) -> bool {
    ACTIONS.with_borrow(|a| a.get(key).is_some_and(|s| matches!(s.machine, plugin_server::State::Authenticating { .. })))
}

/// Whether any server owned by `plugin_id` currently has an in-flight sign-in / connect flow.
pub(crate) fn authenticating_plugin(plugin_id: &str) -> bool {
    ACTIONS.with_borrow(|a| {
        a.iter().any(|(k, s)| {
            k.split_once(':').is_some_and(|(owner, _)| owner == plugin_id)
                && matches!(s.machine, plugin_server::State::Authenticating { .. })
        })
    })
}

/// A managed plugin server's SSE stream opened/reconnected: mark `Link::Up` so any later
/// drop triggers `reconnect` again.
pub fn on_stream_up(app: &App, key: &opencode_kit::servers::ServerKey) {
    crate::plugin_host::dormant::invalidate_goal_server(app, key);
    if key.is_sidecar() || key.as_str().starts_with("http://") || key.as_str().starts_with("https://") {
        return;
    }
    sync_actions(app);
    ACTIONS.with_borrow_mut(|a| {
        if let Some(slot) = a.get_mut(key.as_str()) {
            slot.link = Link::Up;
            LAST_POLL_STAMP.set(None);
        }
    });
}

/// A managed plugin server's SSE stream dropped: call its plugin's `reconnect` immediately
/// (`packages/app/src/runtime/server/client.tsx:100-118`, `resolveEndpoint`), entering
/// `Link::Reconnecting` so stale `Healthy` probes do not reset it and trigger 1 s storms.
pub fn on_stream_down(app: &mut App, key: &opencode_kit::servers::ServerKey, tx: &mut Tx) {
    let key_str = key.as_str();
    if key.is_sidecar() || key_str.starts_with("http://") || key_str.starts_with("https://") {
        return;
    }
    let list = all(app);
    sync_actions_with(&list);
    let is_managed = list.into_iter().any(|c| !c.by_address() && c.key == key_str && c.rec.managed && c.rec.state == ServerState::Ready);
    if !is_managed {
        return;
    }
    let hv = crate::servers::health::version();
    let should_call = ACTIONS.with_borrow_mut(|a| {
        let slot = a.get_mut(key_str)?;
        if matches!(slot.link, Link::Reconnecting { .. }) {
            return Some(false);
        }
        slot.link = Link::Reconnecting { since_health_version: hv };
        Some(true)
    });
    if should_call == Some(true) {
        super::server_sources::call(app, key_str, "reconnect", None, tx);
    }
}

/// `poll`: each plugin server's machine follows its entry, a sign-in that ran out of time ends,
/// and a managed server whose health dropped runs its plugin's `reconnect`.
pub fn poll_actions(app: &mut App, tx: &mut Tx) {
    let settings_open = app.settings_open();
    if app.plugins.cover_visit.moved(&app.route, settings_open) {
        app.plugins.cover_visit.follow(&app.route, settings_open);
    }
    let now = *app.clock;
    let hv = crate::servers::health::version();
    let stamp = (super::server_sources::version(), crate::servers::version(), hv);
    let stamp_changed = LAST_POLL_STAMP.get() != Some(stamp);
    let has_settled = SETTLED.with_borrow(|v| !v.is_empty());
    let next_due = earliest_timeout();
    let timeout_due = next_due.is_some_and(|at| now >= at);
    let has_removed = pending_flush(&rune::Tracked::untracked(&app.plugins).cover_visit);
    if !stamp_changed && !has_settled && !timeout_due && !has_removed {
        sync_wake(app, next_due, tx);
        return;
    }
    LAST_POLL_STAMP.set(Some(stamp));
    let listed = stamp_changed.then(|| all(app));
    if let Some(ref list) = listed {
        sync_actions_with(list);
    }
    flush_removed(app, tx);
    if has_settled {
        for (key, attempt, ready) in SETTLED.take() {
            let effects = ACTIONS.with_borrow_mut(|a| a.get_mut(&key).map(|slot| plugin_server::step(&mut slot.machine, plugin_server::Event::ConnectSettled { attempt, ready })));
            run_actions(app, &key, effects.unwrap_or_default(), tx);
        }
    }
    if timeout_due {
        let due: Vec<(String, Attempt)> = ACTIONS.with_borrow(|a| a.iter().filter_map(|(k, s)| match s.timeout {
            Timeout::Due { attempt, at } if now >= at => Some((k.clone(), attempt)),
            _ => None,
        }).collect());
        for (key, attempt) in due {
            let effects = ACTIONS.with_borrow_mut(|a| {
                let slot = a.get_mut(&key)?;
                slot.timeout = Timeout::Off;
                Some(plugin_server::step(&mut slot.machine, plugin_server::Event::ConnectTimedOut { attempt }))
            });
            run_actions(app, &key, effects.unwrap_or_default(), tx);
        }
    }
    if let Some(ref list) = listed {
        let dropped: Vec<String> = ACTIONS.with_borrow_mut(|a| {
            a.iter_mut()
                .filter_map(|(key, slot)| {
                    let is_managed = list.iter().any(|c| !c.by_address() && c.rec.managed && c.rec.state == ServerState::Ready && c.key == *key);
                    let health = crate::servers::health::get(&opencode_kit::servers::ServerKey::new(key));
                    match (slot.link, health) {
                        (Link::Reconnecting { since_health_version }, Some(opencode_servers::health::Health::Probe(opencode_servers::health::ProbeResult::Healthy { .. }))) if hv != since_health_version => {
                            slot.link = Link::Up;
                            None
                        }
                        (Link::Unknown, Some(opencode_servers::health::Health::Probe(opencode_servers::health::ProbeResult::Healthy { .. }))) => {
                            slot.link = Link::Up;
                            None
                        }
                        (Link::Up, Some(opencode_servers::health::Health::Probe(opencode_servers::health::ProbeResult::Unreachable))) if is_managed => {
                            slot.link = Link::Reconnecting { since_health_version: hv };
                            Some(key.clone())
                        }
                        _ => None,
                    }
                })
                .collect()
        });
        for key in dropped {
            super::server_sources::call(app, &key, "reconnect", None, tx);
        }
    }
    sync_wake(app, earliest_timeout(), tx);
}

/// Every plugin server has a machine following its entry; one no longer listed is disposed.
fn sync_actions(app: &App) {
    sync_actions_with(&all(app));
}

fn sync_actions_with(list: &[Contributed]) {
    let servers: Vec<(String, PluginEntry)> = list.iter().filter(|c| !c.by_address()).map(|c| (c.key.clone(), entry(c))).collect();
    let pending = super::server_sources::pending_sources();
    let mut disappeared = Vec::new();
    ACTIONS.with_borrow_mut(|a| {
        a.retain(|key, _| {
            if servers.iter().any(|(k, _)| k == key) {
                return true;
            }
            // Keep keys whose source is still pending so a subsequent complete inventory reports removal.
            let is_pending = key
                .split_once(':')
                .is_some_and(|(plugin, _)| pending.iter().any(|(p, _)| p.as_str() == plugin));
            if is_pending {
                return true;
            }
            disappeared.push(opencode_kit::servers::ServerKey::new(key));
            false
        });
        for (key, e) in servers {
            match a.get_mut(&key) {
                Some(slot) => {
                    let fx = plugin_server::step(&mut slot.machine, plugin_server::Event::EntryUpdated(e));
                    if fx.into_iter().any(|f| matches!(f, plugin_server::Effect::TimeoutCancel)) {
                        slot.timeout = Timeout::Off;
                    }
                }
                None => {
                    a.insert(key, Action { machine: plugin_server::State::new(&e), timeout: Timeout::Off, link: Link::Unknown });
                }
            }
        }
    });
    if !disappeared.is_empty() {
        REMOVED.with_borrow_mut(|log| {
            for key in disappeared {
                let seq = REMOVED_SEQ.get().wrapping_add(1);
                REMOVED_SEQ.set(seq);
                log.push((seq, key));
            }
            if log.len() > MAX_REMOVED_LOG {
                let excess = log.len() - MAX_REMOVED_LOG;
                log.drain(..excess);
                if log.capacity() > MAX_REMOVED_LOG * 2 {
                    log.shrink_to(MAX_REMOVED_LOG);
                }
            }
        });
    }
}

fn pending_flush(visit: &CoverVisit) -> bool {
    let latest = REMOVED_SEQ.get();
    if visit.needs_reconcile {
        visit.reconcile_stamp != (super::server_sources::version(), latest)
    } else {
        visit.removed_seq != latest
    }
}

fn flush_removed(app: &mut App, tx: &mut Tx) {
    let (seen, needs_reconcile) = {
        let visit = &rune::Tracked::untracked(&app.plugins).cover_visit;
        if !pending_flush(visit) {
            return;
        }
        (visit.removed_seq, visit.needs_reconcile)
    };
    let latest = REMOVED_SEQ.get();
    let sources_ver = super::server_sources::version();
    let (overflowed, mut keys) = REMOVED.with_borrow(|log| {
        let overflowed = seen != latest
            && log.first().is_some_and(|(oldest, _)| seen.saturating_add(1) < *oldest);
        let keys: Vec<opencode_kit::servers::ServerKey> = if seen != latest {
            log.iter()
                .filter(|(seq, _)| *seq > seen)
                .map(|(_, key)| key.clone())
                .collect()
        } else {
            Vec::new()
        };
        (overflowed, keys)
    });
    let mut skipped_pending = false;
    if overflowed || needs_reconcile {
        let pending = super::server_sources::pending_sources();
        let mut consider = |k: &opencode_kit::servers::ServerKey| {
            if k.is_sidecar() || k.as_str().starts_with("http://") || k.as_str().starts_with("https://") {
                return;
            }
            let Some((plugin, _)) = k.as_str().split_once(':') else { return };
            if pending.iter().any(|(p, _)| p.as_str() == plugin) {
                skipped_pending = true;
                return;
            }
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        };
        for tab in app.tabs.iter() {
            consider(&tab.server);
        }
        if let crate::Route::Session { server, .. } = &*app.route {
            consider(server);
        }
    }
    // Only mark caught-up once any overflow/reconcile scan finished with zero pending-source tabs
    // skipped; otherwise stay pending until the next source inventory update resolves them.
    let visit = &mut app.plugins.cover_visit;
    if skipped_pending {
        visit.needs_reconcile = true;
        visit.reconcile_stamp = (sources_ver, latest);
    } else {
        visit.removed_seq = latest;
        visit.needs_reconcile = false;
        visit.reconcile_stamp = (sources_ver, latest);
    }
    // Never close tabs for a server key that was re-added and is present in `ACTIONS` again.
    ACTIONS.with_borrow(|a| keys.retain(|k| !a.contains_key(k.as_str())));
    for key in keys {
        app.remove_server_tabs(&key, tx);
    }
}

fn run_actions(app: &mut App, key: &str, effects: rune::machine::Effects<plugin_server::Effect>, tx: &mut Tx) {
    for effect in effects {
        match effect {
            plugin_server::Effect::Connect { attempt, timeout_ms } => {
                let at = *app.clock + timeout_ms as f64 / 1000.0;
                ACTIONS.with_borrow_mut(|a| {
                    if let Some(slot) = a.get_mut(key) {
                        slot.timeout = Timeout::Due { attempt, at };
                    }
                });
                sync_wake(app, earliest_timeout(), tx);
                let answer = key.to_owned();
                let settle: super::server_sources::Settle = Box::new(move |ready| SETTLED.with_borrow_mut(|q| q.push((answer, attempt, ready))));
                // A source without `connect` can't sign in: the attempt ends at once.
                if !super::server_sources::call(app, key, "connect", Some(settle), tx) {
                    SETTLED.with_borrow_mut(|q| q.push((key.to_owned(), attempt, false)));
                }
            }
            plugin_server::Effect::TimeoutCancel => ACTIONS.with_borrow_mut(|a| {
                if let Some(slot) = a.get_mut(key) {
                    slot.timeout = Timeout::Off;
                }
            }),
            plugin_server::Effect::NotifyConnected(_) => {}
        }
    }
    sync_wake(app, earliest_timeout(), tx);
    tx.instant();
}

/// The window's visits: each page change starts a new one (Desktop's routed path, the SSH
/// window machine's `visit.changed`), on which a cover may offer a sign-in once per server.
pub struct CoverVisit {
    page: Option<(crate::Route, bool)>,
    visit: i64,
    removed_seq: u64,
    needs_reconcile: bool,
    reconcile_stamp: (u64, u64),
    /// Earliest timeout deadline currently armed under [`PLUGIN_SERVERS_WAKE_KEY`] on this window.
    armed_wake: Cell<Option<f64>>,
}

impl Default for CoverVisit {
    fn default() -> Self {
        Self {
            page: None,
            visit: 0,
            removed_seq: REMOVED_SEQ.get(),
            needs_reconcile: false,
            reconcile_stamp: (0, 0),
            armed_wake: Cell::new(None),
        }
    }
}

impl CoverVisit {
    /// The page is `route`, Settings open over it or not.
    /// Whether the window went somewhere ollow hasn't seen: polls write only then.
    fn moved(&self, route: &crate::Route, settings: bool) -> bool {
        self.page.as_ref().is_none_or(|(r, open)| r != route || *open != settings)
    }

    fn follow(&mut self, route: &crate::Route, settings: bool) {
        if self.moved(route, settings) {
            self.page = Some((route.clone(), settings));
            self.visit += 1;
        }
    }

    pub fn visit(&self) -> i64 {
        self.visit
    }
}

/// A dialog shows over the window (`plugin.dialogs.active()`): a cover offers no sign-in then.
pub fn dialog_shows(app: &App) -> bool {
    app.plugins.dialog_open()
        || app.kernel.slots.get(&crate::switcher::SWITCHER).is_open()
        || app.kernel.slots.get(&crate::project_switcher::PROJECT_SWITCHER).is_open()
        || app.kernel.slots.get(&crate::fork::FORK).is_open()
        || app.kernel.slots.get(&crate::message_nav::JUMP).open()
        || app.kernel.slots.get(&crate::session_menu::MENUS).confirming().is_some()
        || app.kernel.slots.get(&crate::connect::CONNECT).is_modal_open()
        || app.kernel.slots.get(&crate::mcp::MCP).open.is_some()
        || crate::connect::has_pending_modal(app)
        || crate::servers::dialog::is_open(app)
        || app.kernel.slots.get(&crate::projects::REMOTE_PICKER).is_open()
}

/// The plugin cover over the routed session or draft tab (`PluginServerCover`): drawn by the
/// window half of the plugin whose server the tab is on while that server isn't ready and its
/// source has a `cover`. None otherwise; the tab stays mounted under it.
pub fn cover(app: &App, p: &crate::palette::Pal) -> Option<rune::El> {
    let (server, id, is_session) = match &*app.route {
        crate::Route::Session { server, id } => (server, id.as_str(), true),
        crate::Route::Draft(id) => (&app.tabs.iter().find(|t| t.id == *id)?.server, id.as_str(), false),
        crate::Route::Home | crate::Route::Automations => return None,
    };
    let server_key = server.as_str();
    // Sidecar and HTTP servers never come from plugin sources (matches `on_stream_up`/`on_stream_down`).
    if server.is_sidecar() || server_key.starts_with("http://") || server_key.starts_with("https://") {
        return None;
    }
    // Strict `<` keeps the first match at the lowest `order`, matching `all`'s stable sort + `find`.
    let mut best: Option<(i64, ServerRec)> = None;
    for (plugin, order, rec) in super::server_sources::all() {
        if rec.state != ServerState::Ready
            && server_key.strip_prefix(plugin.as_str()).and_then(|rest| rest.strip_prefix(':')) == Some(rec.id.as_str())
            && best.as_ref().is_none_or(|(best_order, _)| order < *best_order)
        {
            best = Some((order, rec));
        }
    }
    let (_, rec) = best?;
    if is_session {
        let tab = format!("{server_key}:{id}");
        crate::plugin_host::surfaces::server_cover(app, p, server_key, &rec, &tab)
    } else {
        crate::plugin_host::surfaces::server_cover(app, p, server_key, &rec, id)
    }
}

/// Contributed server `c`'s connection row in Settings › Servers, as its plugin draws it.
pub fn row(app: &App, p: &crate::palette::Pal, c: &Contributed) -> Option<rune::El> {
    if c.by_address() {
        return crate::servers::list().into_iter().find(|s| s.url == c.key).map(|s| {
            let key = opencode_servers::ServerConn::http_server(&s.url)
                .map_or_else(|| opencode_kit::servers::ServerKey::new(&s.url), |conn| conn.key());
            let health = crate::servers::health::get(&key);
            let http = crate::settings::HttpServer { url: s.url, password: s.password, name: s.name };
            crate::settings::pages::servers::http_row::<App>(p, &http, health.as_ref())
        });
    }
    crate::plugin_host::surfaces::server_row(app, p, &c.key, &c.rec)
}
