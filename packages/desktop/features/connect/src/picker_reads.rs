//! The composer's and Connect/Settings' per-location catalogs: `/api/provider`, `/api/config`,
//! `/api/model`, `/api/agent`, and `/api/integration` scoped by `?location[directory]=…` (matching
//! `packages/client/src/solid/data.ts:1067,1460-1528,1572-1588` and
//! `packages/app/src/providers/models/selection.tsx:324-336`). Boot populates the server-default
//! slot (`""`) as initial fallback until the active directory's read lands. Refresh on the
//! stream's new handshake, not by replaying the launch (which also restores tabs and sessions).
//! Each list and location recovers alone.

use std::collections::HashMap;
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::integration::location_query;
use opencode_kit::path::{same as same_path, trim as trim_path};
use rune::Tx;
use rune::machine::{Attempt, Effects, Seq};
use serde_json::Value;

use crate::{ConnectHost, ConnectJob, ConnectReply, ConnectRequest};

/// Trailing debounce window for SSE `*.updated` bursts (seconds; matches official `settleMs` in
/// `packages/client/src/solid/data.ts:346-356`).
const SETTLE_SECS: f64 = 0.25;
/// Minimum interval between SSE-triggered refetches for the same catalog list (seconds).
const MIN_GAP_SECS: f64 = 1.0;
/// Maximum number of per-directory slots kept per catalog per server.
const MAX_LOCATIONS: usize = 32;

/// One of the catalogs read per server/location.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerList {
    Providers,
    Config,
    Models,
    Agents,
    Integrations,
}

impl PickerList {
    /// The four composer picker catalogs hydrated on boot and directory entry.
    pub const ALL: [Self; 4] = [Self::Providers, Self::Config, Self::Models, Self::Agents];
    /// All catalogs polled for debounced SSE ticks and refreshed on reconnect.
    const POLL_ALL: [Self; 5] = [Self::Providers, Self::Config, Self::Models, Self::Agents, Self::Integrations];

    fn idx(self) -> usize {
        match self {
            Self::Providers => 0,
            Self::Config => 1,
            Self::Models => 2,
            Self::Agents => 3,
            Self::Integrations => 4,
        }
    }

    fn path(self, dir: Option<&str>) -> String {
        let q = location_query(dir);
        match self {
            Self::Providers => format!("/api/provider{q}"),
            Self::Config => format!("/api/config{q}"),
            Self::Models => format!("/api/model{q}"),
            Self::Agents => format!("/api/agent{q}"),
            Self::Integrations => format!("/api/integration{q}"),
        }
    }

    fn apply_list(self, host: &mut dyn ConnectHost, list: &Value) {
        match self {
            Self::Providers => host.load_providers(list),
            Self::Config => host.load_config(list),
            Self::Models => host.load_models(list),
            Self::Agents => host.load_agents(list),
            Self::Integrations => {}
        }
    }
}

fn extract_list(reply: Option<&Value>) -> Option<&Value> {
    reply.map(|v| v.get("data").unwrap_or(v)).filter(|v| v.is_array())
}

fn canonical_dir(reply: Option<&Value>) -> Option<&str> {
    reply
        .and_then(|v| v.get("location"))
        .and_then(|l| l.get("directory"))
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
}

fn dir_opt(dir: &str) -> Option<String> {
    (!dir.is_empty()).then(|| dir.to_owned())
}

fn dir_eq(a: &str, b: &str) -> bool {
    same_path(trim_path(a), trim_path(b))
}

/// Syncs a landed `/api/provider` or `/api/integration` reply into `Catalogs` for `(server, dir)`
/// only, without wiping other cached folder entries.
fn sync_catalogs_slot(host: &mut dyn ConnectHost, list: PickerList, dir: &str, value: &Value) {
    let server = host.server_key();
    let dir = (!dir.is_empty()).then_some(dir);
    match list {
        PickerList::Providers => {
            let parsed = crate::catalog::parse_providers(value);
            match dir {
                Some(d) => host.catalogs_mut().insert_providers(&server, Some(d), parsed),
                None => host.catalogs_mut().sync_default_providers(&server, parsed),
            }
        }
        PickerList::Integrations => {
            let parsed = opencode_kit::integration::parse_integrations(value);
            match dir {
                Some(d) => host.catalogs_mut().insert_integrations(&server, Some(d), parsed),
                None => host.catalogs_mut().sync_default_integrations(&server, parsed),
            }
        }
        PickerList::Config | PickerList::Models | PickerList::Agents => {}
    }
}

/// Per-location fetch state for a single catalog (`/api/{provider,config,model,agent,integration}`).
#[derive(Clone, Debug, Default)]
enum CatalogSlot {
    /// Not yet loaded for this location, or invalidated and waiting to be read.
    #[default]
    Idle,
    /// Waiting for an SSE `*.updated` burst to settle before sending a GET; preserves the
    /// last known list so the picker does not flicker empty while waiting.
    Debouncing { due: f64, list: Option<Value>, rev: u64 },
    /// A GET is in flight for this location; preserves the last known list while reloading.
    Loading { attempt: Attempt, list: Option<Value>, rev: u64 },
    /// Loaded and fresh for this location.
    Loaded { list: Value, rev: u64 },
    /// Retries exhausted (or 4xx); retries on invalidation, reconnect, or opening the picker.
    Failed { list: Option<Value>, rev: u64 },
}

impl CatalogSlot {
    fn list(&self) -> Option<(&Value, u64)> {
        match self {
            Self::Idle => None,
            Self::Debouncing { list, rev, .. } | Self::Loading { list, rev, .. } | Self::Failed { list, rev } => {
                list.as_ref().map(|v| (v, *rev))
            }
            Self::Loaded { list, rev } => Some((list, *rev)),
        }
    }

    fn take_list(self) -> (Option<Value>, u64) {
        match self {
            Self::Idle => (None, 0),
            Self::Debouncing { list, rev, .. } | Self::Loading { list, rev, .. } | Self::Failed { list, rev } => {
                (list, rev)
            }
            Self::Loaded { list, rev } => (Some(list), rev),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProjectedCatalog {
    source: String,
    rev: u64,
}

/// Server-scoped per-location catalog cache and fetch state machine.
#[derive(Default)]
struct LocationCatalog {
    seq: Seq,
    rev: u64,
    /// Keyed by directory path (`""` = server default location).
    slots: HashMap<String, CatalogSlot>,
    /// Last SSE-triggered send timestamp per directory, for `MIN_GAP_SECS` throttling.
    last_sent: HashMap<String, f64>,
    /// Which slot/revision is currently projected onto the host's picker state.
    projected: Option<ProjectedCatalog>,
}

enum CatalogEvent<'a> {
    BootReply(Option<Value>),
    Ensure {
        dir: &'a str,
        force_retry: bool,
    },
    Refresh {
        active_dir: Option<&'a str>,
    },
    Updated {
        loc: Option<&'a str>,
        active_dir: Option<&'a str>,
        server_dir: Option<&'a str>,
        now: f64,
    },
    Tick {
        now: f64,
    },
    Reply {
        dir: &'a str,
        attempt: Attempt,
        read: PickerRead,
        value: Option<Value>,
        client_error: bool,
        connected: bool,
    },
    Seed {
        dir: &'a str,
        reply: &'a Value,
    },
}

enum CatalogEffect {
    Fetch { dir: Option<String>, attempt: Attempt, read: PickerRead },
    WakeAfter(Duration),
    Changed,
}

impl LocationCatalog {
    fn next_rev(&mut self) -> u64 {
        self.rev += 1;
        self.rev
    }

    fn evict_if_full(&mut self, keep: &str) {
        while self.slots.len() >= MAX_LOCATIONS {
            let victim = self
                .slots
                .iter()
                .filter(|(k, v)| {
                    !k.is_empty()
                        && k.as_str() != keep
                        && !matches!(v, CatalogSlot::Loading { .. } | CatalogSlot::Debouncing { .. })
                })
                .min_by_key(|(_, v)| match v {
                    CatalogSlot::Idle => 0,
                    CatalogSlot::Loaded { rev, .. } | CatalogSlot::Failed { rev, .. } => *rev,
                    CatalogSlot::Loading { .. } | CatalogSlot::Debouncing { .. } => u64::MAX,
                })
                .map(|(k, _)| k.clone());
            let Some(victim) = victim else { break };
            self.slots.remove(&victim);
            self.last_sent.remove(&victim);
        }
    }

    fn store_loaded(&mut self, dir: &str, list: Value, canon: Option<&str>) {
        self.evict_if_full(dir);
        let rev = self.next_rev();
        self.slots.insert(dir.to_owned(), CatalogSlot::Loaded { list: list.clone(), rev });
        if let Some(canon) = canon.filter(|c| !c.is_empty() && *c != dir)
            && !matches!(self.slots.get(canon), Some(CatalogSlot::Loading { .. } | CatalogSlot::Debouncing { .. }))
        {
            self.evict_if_full(canon);
            self.slots.insert(canon.to_owned(), CatalogSlot::Loaded { list, rev });
        }
    }

    fn schedule_slot(&mut self, dir: &str, now: f64) {
        self.evict_if_full(dir);
        let min_at = self.last_sent.get(dir).map_or(0.0, |last| last + MIN_GAP_SECS);
        let due = (now + SETTLE_SECS).max(min_at);
        let (list, rev) = self.slots.remove(dir).map_or((None, 0), CatalogSlot::take_list);
        self.slots.insert(dir.to_owned(), CatalogSlot::Debouncing { due, list, rev });
    }

    fn start_fetch(&mut self, dir: &str, read: PickerRead) -> CatalogEffect {
        self.evict_if_full(dir);
        let (list, rev) = self.slots.remove(dir).map_or((None, 0), CatalogSlot::take_list);
        let attempt = self.seq.next();
        self.slots.insert(dir.to_owned(), CatalogSlot::Loading { attempt, list, rev });
        CatalogEffect::Fetch { dir: dir_opt(dir), attempt, read }
    }

    fn effective_list(&self, dir: &str) -> Option<(&str, &Value, u64)> {
        self.slots
            .get_key_value(dir)
            .and_then(|(k, slot)| slot.list().map(|(v, rev)| (k.as_str(), v, rev)))
            .or_else(|| {
                (!dir.is_empty())
                    .then(|| self.slots.get("").and_then(CatalogSlot::list).map(|(v, rev)| ("", v, rev)))
                    .flatten()
            })
    }

    fn needs_ensure(&self, dir: &str, force_retry: bool) -> bool {
        match self.slots.get(dir) {
            None | Some(CatalogSlot::Idle) => true,
            Some(CatalogSlot::Failed { .. }) => force_retry,
            Some(CatalogSlot::Loaded { .. } | CatalogSlot::Loading { .. } | CatalogSlot::Debouncing { .. }) => false,
        }
    }

    fn needs_project(&self, dir: &str) -> bool {
        let Some((source, _, rev)) = self.effective_list(dir) else {
            return false;
        };
        !self.projected.as_ref().is_some_and(|p| p.source == source && p.rev == rev)
    }
}

fn step_catalog(state: &mut LocationCatalog, event: CatalogEvent<'_>) -> Effects<CatalogEffect> {
    let mut effects = Effects::none();
    match event {
        CatalogEvent::BootReply(reply) => {
            if let Some(list) = extract_list(reply.as_ref()).cloned() {
                let canon = canonical_dir(reply.as_ref()).map(str::to_owned);
                state.store_loaded("", list, canon.as_deref());
                effects.push(CatalogEffect::Changed);
            } else {
                effects.push(state.start_fetch("", PickerRead::Retry(0)));
            }
        }
        CatalogEvent::Ensure { dir, force_retry } => {
            if state.needs_ensure(dir, force_retry) {
                effects.push(state.start_fetch(dir, PickerRead::Fresh));
            }
        }
        CatalogEvent::Refresh { active_dir } => {
            let active = active_dir.filter(|d| !d.is_empty());
            state.slots.retain(|k, _| k.is_empty() || active.is_some_and(|a| k == a));
            state.last_sent.retain(|k, _| k.is_empty() || active.is_some_and(|a| k == a));
            effects.push(state.start_fetch("", PickerRead::Fresh));
            if let Some(dir) = active {
                effects.push(state.start_fetch(dir, PickerRead::Fresh));
            }
        }
        CatalogEvent::Updated { loc, active_dir, server_dir, now } => {
            let active = active_dir.filter(|d| !d.is_empty());
            match loc.filter(|d| !d.is_empty()) {
                None => {
                    state.slots.retain(|k, _| k.is_empty() || active.is_some_and(|a| k == a));
                    state.last_sent.retain(|k, _| k.is_empty() || active.is_some_and(|a| k == a));
                    state.schedule_slot("", now);
                    if let Some(dir) = active {
                        state.schedule_slot(dir, now);
                    }
                    effects.push(CatalogEffect::WakeAfter(Duration::from_secs_f64(SETTLE_SECS)));
                }
                Some(dir) => {
                    let mut scheduled = false;
                    if let Some(a) = active.filter(|a| dir_eq(a, dir)) {
                        state.schedule_slot(a, now);
                        scheduled = true;
                    } else {
                        state.slots.retain(|k, _| k.is_empty() || !dir_eq(k, dir));
                        state.last_sent.retain(|k, _| k.is_empty() || !dir_eq(k, dir));
                    }
                    if server_dir.is_some_and(|s| dir_eq(s, dir)) {
                        state.schedule_slot("", now);
                        scheduled = true;
                    }
                    if scheduled {
                        effects.push(CatalogEffect::WakeAfter(Duration::from_secs_f64(SETTLE_SECS)));
                    }
                }
            }
        }
        CatalogEvent::Tick { now } => {
            let mut due_keys = Vec::new();
            let mut next_due = None::<f64>;
            for (k, slot) in &state.slots {
                if let CatalogSlot::Debouncing { due, .. } = slot {
                    if *due <= now + 1e-9 {
                        due_keys.push(k.clone());
                    } else {
                        next_due = Some(next_due.map_or(*due, |best| best.min(*due)));
                    }
                }
            }
            for key in due_keys {
                state.last_sent.insert(key.clone(), now);
                effects.push(state.start_fetch(&key, PickerRead::Fresh));
            }
            if let Some(due) = next_due {
                effects.push(CatalogEffect::WakeAfter(Duration::from_secs_f64((due - now).max(0.0))));
            }
        }
        CatalogEvent::Reply { dir, attempt, read, value, client_error, connected } => {
            let matches = matches!(state.slots.get(dir), Some(CatalogSlot::Loading { attempt: cur, .. }) if *cur == attempt);
            if !matches {
                return effects;
            }
            if let Some(list) = extract_list(value.as_ref()).cloned() {
                let canon = canonical_dir(value.as_ref()).map(str::to_owned);
                state.store_loaded(dir, list, canon.as_deref());
                effects.push(CatalogEffect::Changed);
            } else {
                let (list, rev) = state.slots.remove(dir).map_or((None, 0), CatalogSlot::take_list);
                if connected && !client_error {
                    let next = read.failed();
                    state.slots.insert(dir.to_owned(), CatalogSlot::Loading { attempt, list, rev });
                    effects.push(CatalogEffect::Fetch { dir: dir_opt(dir), attempt, read: next });
                } else {
                    state.slots.insert(dir.to_owned(), CatalogSlot::Failed { list, rev });
                }
            }
        }
        CatalogEvent::Seed { dir, reply } => {
            let Some(list) = extract_list(Some(reply)).cloned() else {
                return effects;
            };
            let canon = canonical_dir(Some(reply)).map(str::to_owned);
            let rev = state.next_rev();
            match state.slots.get_mut(dir) {
                Some(CatalogSlot::Debouncing { list: cur, rev: cur_rev, .. }) => {
                    *cur = Some(list.clone());
                    *cur_rev = rev;
                }
                _ => {
                    state.evict_if_full(dir);
                    state.slots.insert(dir.to_owned(), CatalogSlot::Loaded { list: list.clone(), rev });
                }
            }
            if let Some(canon) = canon.as_deref().filter(|c| !c.is_empty() && *c != dir)
                && !matches!(state.slots.get(canon), Some(CatalogSlot::Loading { .. } | CatalogSlot::Debouncing { .. }))
            {
                state.evict_if_full(canon);
                state.slots.insert(canon.to_owned(), CatalogSlot::Loaded { list, rev });
            }
            effects.push(CatalogEffect::Changed);
        }
    }
    effects
}

/// Per-list, per-location generation & coalescing state for catalog reads. Each catalog
/// (`Providers`, `Config`, `Models`, `Agents`, `Integrations`) tracks workspace directories
/// independently so refreshing one list or directory never drops another's in-flight reply.
#[derive(Default)]
pub struct PickerReads {
    catalogs: [LocationCatalog; 5],
}

impl PickerReads {
    fn catalog(&self, list: PickerList) -> &LocationCatalog {
        &self.catalogs[list.idx()]
    }

    fn catalog_mut(&mut self, list: PickerList) -> &mut LocationCatalog {
        &mut self.catalogs[list.idx()]
    }
}

/// Retry schedule for one picker catalog read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerRead {
    Fresh,
    Retry(u8),
}

/// Backoff matching `retryCatalog` (`packages/app/src/providers/catalog/retry.ts:3-5,54`, `opencode#68102`):
/// 500 ms -> 1 s -> 2 s -> 4 s -> 5 s (capped at 5 s while connected).
const FIRST_RETRY_MS: u64 = 500;
const MAX_RETRY_MS: u64 = 5_000;

impl PickerRead {
    fn delay(self) -> Duration {
        match self {
            Self::Fresh => Duration::ZERO,
            Self::Retry(n) => Duration::from_millis(FIRST_RETRY_MS.saturating_mul(1u64 << n.min(4)).min(MAX_RETRY_MS)),
        }
    }

    fn failed(self) -> Self {
        match self {
            Self::Fresh => Self::Retry(0),
            Self::Retry(n) => Self::Retry(n.saturating_add(1).min(4)),
        }
    }
}

/// Projects the active directory's resolved list for `list` (falling back to server default `""`)
/// onto the host's picker state when it differs from what was last projected.
fn project_list(host: &mut dyn ConnectHost, list: PickerList) -> bool {
    if list == PickerList::Integrations {
        return false;
    }
    let dir = host.agent_directory().unwrap_or_default();
    let next = {
        let cat = host.picker_reads().catalog(list);
        let Some((source, value, rev)) = cat.effective_list(&dir) else {
            return false;
        };
        if cat.projected.as_ref().is_some_and(|p| p.source == source && p.rev == rev) {
            return false;
        }
        (source.to_owned(), rev, value.clone())
    };
    let (source, rev, value) = next;
    list.apply_list(host, &value);
    host.picker_reads_mut().catalog_mut(list).projected = Some(ProjectedCatalog { source, rev });
    true
}

fn run_effects(host: &mut dyn ConnectHost, list: PickerList, effects: Effects<CatalogEffect>, mut tx: Option<&mut Tx>) -> bool {
    let mut changed = false;
    for effect in effects {
        match effect {
            CatalogEffect::Fetch { dir, attempt, read } => {
                request(host, attempt, list, dir, read);
            }
            CatalogEffect::WakeAfter(delay) => {
                if let Some(tx) = tx.as_deref_mut() {
                    tx.wake_after(delay);
                }
            }
            CatalogEffect::Changed => {
                changed |= project_list(host, list);
            }
        }
    }
    if changed && let Some(tx) = tx {
        tx.instant();
        host.on_models_changed(tx);
    }
    changed
}

/// Applies the launch read's `[providers, config, models, agents]` replies to each catalog's
/// server-default (`""`) fallback slot and schedules retries for any list that didn't arrive.
pub fn first(host: &mut dyn ConnectHost, replies: [Option<Value>; 4]) {
    for (list, reply) in PickerList::ALL.into_iter().zip(replies) {
        if list == PickerList::Providers
            && let Some(v) = extract_list(reply.as_ref())
        {
            sync_catalogs_slot(host, list, "", v);
        }
        let effects = step_catalog(host.picker_reads_mut().catalog_mut(list), CatalogEvent::BootReply(reply));
        run_effects(host, list, effects, None);
    }
}

/// Refreshes all catalogs against the active server immediately (reconnect / one-shot empty-model
/// boot), including the active directory's location-scoped reads.
pub fn refresh(host: &mut dyn ConnectHost) {
    let active_dir = host.agent_directory();
    for list in PickerList::POLL_ALL {
        let effects = step_catalog(
            host.picker_reads_mut().catalog_mut(list),
            CatalogEvent::Refresh { active_dir: active_dir.as_deref() },
        );
        run_effects(host, list, effects, None);
    }
}

/// Handles an SSE `*.updated` / `credential.*` event: invalidates unaffected cached directories
/// for `loc` (`None` = locationless global update) and schedules a debounced refetch for the
/// active or default location when affected (`packages/client/src/solid/data.ts:346-356,1460-1528`).
/// Arms `tx.wake_after(...)` when provided so an idle window wakes up to fire the debounced GET.
pub fn on_updated(
    host: &mut dyn ConnectHost,
    list: PickerList,
    loc: Option<&str>,
    server_dir: Option<&str>,
    now: f64,
    mut tx: Option<&mut Tx>,
) -> bool {
    let active_dir = host.agent_directory();
    let effects = step_catalog(
        host.picker_reads_mut().catalog_mut(list),
        CatalogEvent::Updated { loc, active_dir: active_dir.as_deref(), server_dir, now },
    );
    let mut armed = false;
    for effect in effects {
        match effect {
            CatalogEffect::WakeAfter(delay) => {
                armed = true;
                if let Some(tx) = tx.as_deref_mut() {
                    tx.wake_after(delay);
                }
            }
            CatalogEffect::Fetch { dir, attempt, read } => request(host, attempt, list, dir, read),
            CatalogEffect::Changed => {
                let _ = project_list(host, list);
            }
        }
    }
    armed
}

/// Convenience wrapper for `agent.updated` SSE events.
pub fn on_agent_updated(
    host: &mut dyn ConnectHost,
    loc: Option<&str>,
    server_dir: Option<&str>,
    now: f64,
    tx: Option<&mut Tx>,
) -> bool {
    on_updated(host, PickerList::Agents, loc, server_dir, now, tx)
}

/// Ensures the active composer directory's location-scoped providers, config, models, and agents
/// are loaded and projected onto the host's picker state. Runs on the active server in `poll_jobs`.
pub fn sync_active(host: &mut dyn ConnectHost, tx: &mut Tx) -> bool {
    ensure_active(host, &PickerList::ALL, false, tx)
}

/// Ensures only the active composer directory's agents are loaded and projected.
pub fn sync_active_agents(host: &mut dyn ConnectHost, tx: &mut Tx) -> bool {
    ensure_active(host, &[PickerList::Agents], false, tx)
}

/// Like [`sync_active_agents`], optionally retrying a `Failed` location (used when opening the
/// agent picker or cycling agents).
pub fn ensure_active_agents(host: &mut dyn ConnectHost, force_retry: bool, tx: &mut Tx) -> bool {
    ensure_active(host, &[PickerList::Agents], force_retry, tx)
}

/// Ensures each catalog in `lists` is loaded and projected for the active composer directory,
/// optionally retrying `Failed` slots when `force_retry` is true.
pub fn ensure_active(host: &mut dyn ConnectHost, lists: &[PickerList], force_retry: bool, tx: &mut Tx) -> bool {
    if !host.server_connected() {
        return false;
    }
    let dir = host.agent_directory().unwrap_or_default();
    let mut changed = false;
    for &list in lists {
        let (need_ensure, need_project) = {
            let cat = host.picker_reads().catalog(list);
            (cat.needs_ensure(&dir, force_retry), cat.needs_project(&dir))
        };
        if !need_ensure && !need_project {
            continue;
        }
        if need_ensure {
            let effects = step_catalog(
                host.picker_reads_mut().catalog_mut(list),
                CatalogEvent::Ensure { dir: &dir, force_retry },
            );
            for effect in effects {
                match effect {
                    CatalogEffect::Fetch { dir, attempt, read } => request(host, attempt, list, dir, read),
                    CatalogEffect::WakeAfter(delay) => tx.wake_after(delay),
                    CatalogEffect::Changed => changed |= project_list(host, list),
                }
            }
        }
        changed |= project_list(host, list);
    }
    if changed {
        tx.instant();
        host.on_models_changed(tx);
    }
    changed
}

/// Records a catalog returned by a location-scoped catalog sync (`catalog::apply_read`) into
/// `dir`'s slot and projects onto the picker only if `dir` is the active (or fallback) location.
pub(crate) fn seed(host: &mut dyn ConnectHost, list: PickerList, dir: Option<&str>, reply: &Value) {
    let slot = dir.unwrap_or_default();
    let effects = step_catalog(host.picker_reads_mut().catalog_mut(list), CatalogEvent::Seed { dir: slot, reply });
    run_effects(host, list, effects, None);
}

/// Dispatches any coalesced catalog reads whose deadline has elapsed and schedules the next wake.
pub fn poll(host: &mut dyn ConnectHost, now: f64, tx: &mut Tx) {
    for list in PickerList::POLL_ALL {
        let effects = step_catalog(host.picker_reads_mut().catalog_mut(list), CatalogEvent::Tick { now });
        run_effects(host, list, effects, Some(tx));
    }
}

fn request(host: &mut dyn ConnectHost, generation: Attempt, list: PickerList, dir: Option<String>, read: PickerRead) {
    host.spawn_job(ConnectJob::Server {
        delay: read.delay(),
        request: ConnectRequest::PickerRead { generation, list, dir, read },
    });
}

/// Classifies whether a failed catalog read should be retried
/// (`isRetryableCatalogError`, `packages/app/src/providers/catalog/retry.ts:11-31`, `opencode#68102`):
/// retries timeouts, transport failures, 429, and 5xx faults; stops on 4xx or malformed responses.
fn is_retryable_catalog_error(err: &opencode_kit::wire_error::WireError) -> bool {
    use opencode_kit::wire_error::WireKind;
    match &err.kind {
        WireKind::Unreachable(_) | WireKind::TimedOut | WireKind::Dropped(_) | WireKind::Tls(_) | WireKind::Other(_) => true,
        WireKind::Status { status, .. } => *status >= 500 || *status == 429,
        WireKind::Redirected { .. }
        | WireKind::NotOpenCode { .. }
        | WireKind::Shape(_)
        | WireKind::TooLarge { .. }
        | WireKind::PartialOutput { .. } => false,
    }
}

pub(crate) fn execute(
    server: &Server,
    generation: Attempt,
    list: PickerList,
    dir: Option<String>,
    read: PickerRead,
) -> ConnectReply {
    let path = list.path(dir.as_deref());
    let (value, client_error) = match server.get(&path) {
        Ok(v) => (Some(v), false),
        Err(e) => (None, !is_retryable_catalog_error(&e)),
    };
    ConnectReply::PickerRead { generation, list, dir, read, value, client_error }
}

pub(crate) struct PickerReadReply {
    pub generation: Attempt,
    pub list: PickerList,
    pub dir: Option<String>,
    pub read: PickerRead,
    pub value: Option<Value>,
    pub client_error: bool,
}

pub(crate) fn apply(host: &mut dyn ConnectHost, reply: PickerReadReply, tx: &mut Tx) {
    let PickerReadReply { generation, list, dir, read, value, client_error } = reply;
    let slot = dir.as_deref().unwrap_or_default();
    let catalog_sync = matches!(list, PickerList::Providers | PickerList::Integrations)
        .then(|| {
            let list_val = extract_list(value.as_ref())?.clone();
            let canon = canonical_dir(value.as_ref()).filter(|c| !c.is_empty() && *c != slot).map(str::to_owned);
            Some((list_val, canon))
        })
        .flatten();
    let connected = host.server_connected();
    let effects = step_catalog(
        host.picker_reads_mut().catalog_mut(list),
        CatalogEvent::Reply { dir: slot, attempt: generation, read, value, client_error, connected },
    );
    let landed = match &effects {
        Effects::None => false,
        Effects::One(e) => matches!(e, CatalogEffect::Changed),
        Effects::Two(a, b) => matches!(a, CatalogEffect::Changed) || matches!(b, CatalogEffect::Changed),
        Effects::Many(v) => v.iter().any(|e| matches!(e, CatalogEffect::Changed)),
    };
    let mut catalog_updated = false;
    if landed && let Some((list_val, canon)) = catalog_sync {
        sync_catalogs_slot(host, list, slot, &list_val);
        if let Some(canon) = canon
            && !matches!(
                host.picker_reads().catalog(list).slots.get(&canon),
                Some(CatalogSlot::Loading { .. } | CatalogSlot::Debouncing { .. })
            )
        {
            sync_catalogs_slot(host, list, &canon, &list_val);
        }
        catalog_updated = true;
    }
    let projected = run_effects(host, list, effects, Some(tx));
    if catalog_updated {
        if !projected {
            tx.instant();
        }
        crate::catalogs_changed(host, tx);
    }
}