//! The composer's catalogs: server-wide providers/config/models plus per-location agents
//! (`/api/agent?location[directory]=…`, matching `packages/client/src/solid/data.ts:1067` and
//! `packages/app/src/providers/models/selection.tsx:324-336`). Refresh on the stream's new
//! handshake, not by replaying the launch (which also restores tabs and sessions). Each list
//! recovers alone.

use std::collections::HashMap;
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::integration::location_query;
use rune::Tx;
use rune::machine::{Attempt, Effects, Seq};
use serde_json::Value;

use crate::{ConnectHost, ConnectJob, ConnectReply, ConnectRequest};

/// Trailing debounce window for SSE `*.updated` bursts (seconds; matches official `settleMs` in
/// `packages/client/src/solid/data.ts:346-356`).
const SETTLE_SECS: f64 = 0.25;
/// Minimum interval between SSE-triggered refetches for the same catalog list (seconds).
const MIN_GAP_SECS: f64 = 1.0;
/// Maximum number of per-directory agent slots kept per server.
const MAX_AGENT_LOCATIONS: usize = 32;

/// One of the four catalogs the composer's pickers read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerList {
    Providers,
    Config,
    Models,
    Agents,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GlobalList {
    Providers,
    Config,
    Models,
}

const GLOBAL_LISTS: [GlobalList; 3] = [
    GlobalList::Providers,
    GlobalList::Config,
    GlobalList::Models,
];

impl GlobalList {
    fn idx(self) -> usize {
        match self {
            Self::Providers => 0,
            Self::Config => 1,
            Self::Models => 2,
        }
    }

    fn picker_list(self) -> PickerList {
        match self {
            Self::Providers => PickerList::Providers,
            Self::Config => PickerList::Config,
            Self::Models => PickerList::Models,
        }
    }

    fn apply(self, host: &mut dyn ConnectHost, reply: Option<&Value>) -> bool {
        let Some(list) = extract_list(reply) else {
            return false;
        };
        match self {
            Self::Providers => host.load_providers(list),
            Self::Config => host.load_config(list),
            Self::Models => host.load_models(list),
        }
        true
    }
}

impl PickerList {
    fn global(self) -> Option<GlobalList> {
        match self {
            Self::Providers => Some(GlobalList::Providers),
            Self::Config => Some(GlobalList::Config),
            Self::Models => Some(GlobalList::Models),
            Self::Agents => None,
        }
    }

    fn path(self, dir: Option<&str>) -> String {
        match self {
            Self::Providers => "/api/provider".to_owned(),
            Self::Config => "/api/config".to_owned(),
            Self::Models => "/api/model".to_owned(),
            Self::Agents => format!("/api/agent{}", location_query(dir)),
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

/// Per-location fetch state for `/api/agent?location[directory]=…`.
#[derive(Clone, Debug, Default)]
enum AgentSlot {
    /// Not yet loaded for this location, or invalidated and waiting to be read.
    #[default]
    Idle,
    /// Waiting for an SSE `agent.updated` burst to settle before sending a GET; preserves the
    /// last known list so the picker does not flicker empty while waiting.
    Debouncing { due: f64, list: Option<Value>, rev: u64 },
    /// A GET is in flight for this location; preserves the last known list while reloading.
    Loading { attempt: Attempt, list: Option<Value>, rev: u64 },
    /// Loaded and fresh for this location.
    Loaded { list: Value, rev: u64 },
    /// Retries exhausted (or 4xx); retries on invalidation, reconnect, or opening the agent picker.
    Failed { list: Option<Value>, rev: u64 },
}

impl AgentSlot {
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
struct ProjectedAgents {
    source: String,
    rev: u64,
}

/// Server-scoped per-location agent catalog cache and fetch state machine.
#[derive(Default)]
struct AgentLocations {
    seq: Seq,
    rev: u64,
    /// Keyed by directory path (`""` = server default location).
    slots: HashMap<String, AgentSlot>,
    /// Last SSE-triggered send timestamp per directory, for `MIN_GAP_SECS` throttling.
    last_sent: HashMap<String, f64>,
    /// Which slot/revision is currently projected onto `Pickers::agents` / `agent_models`.
    projected: Option<ProjectedAgents>,
}

enum AgentEvent<'a> {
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
    },
    Seed {
        dir: &'a str,
        reply: &'a Value,
    },
}

enum AgentEffect {
    Fetch { dir: Option<String>, attempt: Attempt, read: PickerRead },
    WakeAfter(Duration),
    Changed,
}

impl AgentLocations {
    fn next_rev(&mut self) -> u64 {
        self.rev += 1;
        self.rev
    }

    fn evict_if_full(&mut self, keep: &str) {
        while self.slots.len() >= MAX_AGENT_LOCATIONS {
            let victim = self
                .slots
                .iter()
                .filter(|(k, v)| {
                    !k.is_empty()
                        && k.as_str() != keep
                        && !matches!(v, AgentSlot::Loading { .. } | AgentSlot::Debouncing { .. })
                })
                .min_by_key(|(_, v)| match v {
                    AgentSlot::Idle => 0,
                    AgentSlot::Loaded { rev, .. } | AgentSlot::Failed { rev, .. } => *rev,
                    AgentSlot::Loading { .. } | AgentSlot::Debouncing { .. } => u64::MAX,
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
        self.slots.insert(dir.to_owned(), AgentSlot::Loaded { list: list.clone(), rev });
        if let Some(canon) = canon.filter(|c| !c.is_empty() && *c != dir)
            && !matches!(self.slots.get(canon), Some(AgentSlot::Loading { .. } | AgentSlot::Debouncing { .. }))
        {
            self.evict_if_full(canon);
            self.slots.insert(canon.to_owned(), AgentSlot::Loaded { list, rev });
        }
    }

    fn schedule_slot(&mut self, dir: &str, now: f64) {
        self.evict_if_full(dir);
        let min_at = self.last_sent.get(dir).map_or(0.0, |last| last + MIN_GAP_SECS);
        let due = (now + SETTLE_SECS).max(min_at);
        let (list, rev) = self.slots.remove(dir).map_or((None, 0), AgentSlot::take_list);
        self.slots.insert(dir.to_owned(), AgentSlot::Debouncing { due, list, rev });
    }

    fn start_fetch(&mut self, dir: &str, read: PickerRead) -> AgentEffect {
        self.evict_if_full(dir);
        let (list, rev) = self.slots.remove(dir).map_or((None, 0), AgentSlot::take_list);
        let attempt = self.seq.next();
        self.slots.insert(dir.to_owned(), AgentSlot::Loading { attempt, list, rev });
        AgentEffect::Fetch { dir: dir_opt(dir), attempt, read }
    }

    fn effective_list(&self, dir: &str) -> Option<(&str, &Value, u64)> {
        self.slots
            .get_key_value(dir)
            .and_then(|(k, slot)| slot.list().map(|(v, rev)| (k.as_str(), v, rev)))
            .or_else(|| {
                (!dir.is_empty())
                    .then(|| self.slots.get("").and_then(AgentSlot::list).map(|(v, rev)| ("", v, rev)))
                    .flatten()
            })
    }

    fn needs_ensure(&self, dir: &str, force_retry: bool) -> bool {
        match self.slots.get(dir) {
            None | Some(AgentSlot::Idle) => true,
            Some(AgentSlot::Failed { .. }) => force_retry,
            Some(AgentSlot::Loaded { .. } | AgentSlot::Loading { .. } | AgentSlot::Debouncing { .. }) => false,
        }
    }

    fn needs_project(&self, dir: &str) -> bool {
        let Some((source, _, rev)) = self.effective_list(dir) else {
            return false;
        };
        !self.projected.as_ref().is_some_and(|p| p.source == source && p.rev == rev)
    }
}

fn step_agents(state: &mut AgentLocations, event: AgentEvent<'_>) -> Effects<AgentEffect> {
    let mut effects = Effects::none();
    match event {
        AgentEvent::BootReply(reply) => {
            if let Some(list) = extract_list(reply.as_ref()).cloned() {
                let canon = canonical_dir(reply.as_ref()).map(str::to_owned);
                state.store_loaded("", list, canon.as_deref());
                effects.push(AgentEffect::Changed);
            } else {
                effects.push(state.start_fetch("", PickerRead::Retry(0)));
            }
        }
        AgentEvent::Ensure { dir, force_retry } => {
            if state.needs_ensure(dir, force_retry) {
                effects.push(state.start_fetch(dir, PickerRead::Fresh));
            }
        }
        AgentEvent::Refresh { active_dir } => {
            let active = active_dir.filter(|d| !d.is_empty());
            state.slots.retain(|k, _| k.is_empty() || active.is_some_and(|a| k == a));
            state.last_sent.retain(|k, _| k.is_empty() || active.is_some_and(|a| k == a));
            effects.push(state.start_fetch("", PickerRead::Fresh));
            if let Some(dir) = active {
                effects.push(state.start_fetch(dir, PickerRead::Fresh));
            }
        }
        AgentEvent::Updated { loc, active_dir, server_dir, now } => {
            let active = active_dir.filter(|d| !d.is_empty());
            match loc.filter(|d| !d.is_empty()) {
                None => {
                    state.slots.retain(|k, _| k.is_empty() || active.is_some_and(|a| k == a));
                    state.last_sent.retain(|k, _| k.is_empty() || active.is_some_and(|a| k == a));
                    state.schedule_slot("", now);
                    if let Some(dir) = active {
                        state.schedule_slot(dir, now);
                    }
                    effects.push(AgentEffect::WakeAfter(Duration::from_secs_f64(SETTLE_SECS)));
                }
                Some(dir) => {
                    let mut scheduled = false;
                    if active == Some(dir) {
                        state.schedule_slot(dir, now);
                        scheduled = true;
                    } else {
                        state.slots.remove(dir);
                        state.last_sent.remove(dir);
                    }
                    if server_dir == Some(dir) {
                        state.schedule_slot("", now);
                        scheduled = true;
                    }
                    if scheduled {
                        effects.push(AgentEffect::WakeAfter(Duration::from_secs_f64(SETTLE_SECS)));
                    }
                }
            }
        }
        AgentEvent::Tick { now } => {
            let mut due_keys = Vec::new();
            let mut next_due = None::<f64>;
            for (k, slot) in &state.slots {
                if let AgentSlot::Debouncing { due, .. } = slot {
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
                effects.push(AgentEffect::WakeAfter(Duration::from_secs_f64((due - now).max(0.0))));
            }
        }
        AgentEvent::Reply { dir, attempt, read, value, client_error } => {
            let matches = matches!(state.slots.get(dir), Some(AgentSlot::Loading { attempt: cur, .. }) if *cur == attempt);
            if !matches {
                return effects;
            }
            if let Some(list) = extract_list(value.as_ref()).cloned() {
                let canon = canonical_dir(value.as_ref()).map(str::to_owned);
                state.store_loaded(dir, list, canon.as_deref());
                effects.push(AgentEffect::Changed);
            } else {
                let (list, rev) = state.slots.remove(dir).map_or((None, 0), AgentSlot::take_list);
                if !client_error
                    && let Some(next) = read.failed()
                {
                    state.slots.insert(dir.to_owned(), AgentSlot::Loading { attempt, list, rev });
                    effects.push(AgentEffect::Fetch { dir: dir_opt(dir), attempt, read: next });
                } else {
                    state.slots.insert(dir.to_owned(), AgentSlot::Failed { list, rev });
                }
            }
        }
        AgentEvent::Seed { dir, reply } => {
            let Some(list) = extract_list(Some(reply)).cloned() else {
                return effects;
            };
            let canon = canonical_dir(Some(reply)).map(str::to_owned);
            let rev = state.next_rev();
            match state.slots.get_mut(dir) {
                Some(AgentSlot::Debouncing { list: cur, rev: cur_rev, .. }) => {
                    *cur = Some(list.clone());
                    *cur_rev = rev;
                }
                _ => {
                    state.evict_if_full(dir);
                    state.slots.insert(dir.to_owned(), AgentSlot::Loaded { list: list.clone(), rev });
                }
            }
            if let Some(canon) = canon.as_deref().filter(|c| !c.is_empty() && *c != dir)
                && !matches!(state.slots.get(canon), Some(AgentSlot::Loading { .. } | AgentSlot::Debouncing { .. }))
            {
                state.evict_if_full(canon);
                state.slots.insert(canon.to_owned(), AgentSlot::Loaded { list, rev });
            }
            effects.push(AgentEffect::Changed);
        }
    }
    effects
}

/// Per-list generation & coalescing state for picker catalog reads. Each global catalog has its own
/// generation so refreshing one list never drops another list's in-flight reply, and `/api/agent`
/// is tracked per workspace directory.
#[derive(Default)]
pub struct PickerReads {
    seq: [Seq; 3],
    due: [Option<f64>; 3],
    last_sent: [Option<f64>; 3],
    agents: AgentLocations,
}

impl PickerReads {
    fn next_global(&mut self, list: GlobalList) -> Attempt {
        self.seq[list.idx()].next()
    }

    fn current_global(&self, list: GlobalList) -> Attempt {
        self.seq[list.idx()].current()
    }
}

/// Retry schedule for one picker catalog read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerRead {
    Fresh,
    Retry(u8),
}

impl PickerRead {
    fn delay(self) -> Duration {
        match self {
            Self::Fresh => Duration::ZERO,
            Self::Retry(n) => Duration::from_millis(250 << n),
        }
    }

    fn failed(self) -> Option<Self> {
        match self {
            Self::Fresh => Some(Self::Retry(0)),
            Self::Retry(n) if n < 4 => Some(Self::Retry(n + 1)),
            _ => None,
        }
    }
}

/// Projects the active directory's resolved agent list (falling back to server default `""`) onto
/// the host's picker state when it differs from what was last projected.
fn project_agents(host: &mut dyn ConnectHost) -> bool {
    let dir = host.agent_directory().unwrap_or_default();
    let next = {
        let agents = &host.picker_reads().agents;
        let Some((source, list, rev)) = agents.effective_list(&dir) else {
            return false;
        };
        if agents.projected.as_ref().is_some_and(|p| p.source == source && p.rev == rev) {
            return false;
        }
        (source.to_owned(), rev, list.clone())
    };
    let (source, rev, list) = next;
    host.load_agents(&list);
    host.picker_reads_mut().agents.projected = Some(ProjectedAgents { source, rev });
    true
}

fn run_agent_effects(host: &mut dyn ConnectHost, effects: Effects<AgentEffect>, mut tx: Option<&mut Tx>) -> bool {
    let mut changed = false;
    for effect in effects {
        match effect {
            AgentEffect::Fetch { dir, attempt, read } => {
                request(host, attempt, PickerList::Agents, dir, read);
            }
            AgentEffect::WakeAfter(delay) => {
                if let Some(tx) = tx.as_deref_mut() {
                    tx.wake_after(delay);
                }
            }
            AgentEffect::Changed => {
                changed |= project_agents(host);
            }
        }
    }
    if changed && let Some(tx) = tx {
        tx.instant();
        host.on_models_changed(tx);
    }
    changed
}

/// Applies the launch read's `[providers, config, models, agents]` replies and schedules retries
/// for any list that didn't arrive.
pub fn first(host: &mut dyn ConnectHost, replies: [Option<Value>; 4]) {
    let [providers, config, models, agents] = replies;
    for (list, reply) in GLOBAL_LISTS.into_iter().zip([providers, config, models]) {
        let generation = {
            let pr = host.picker_reads_mut();
            pr.due[list.idx()] = None;
            pr.next_global(list)
        };
        if !list.apply(host, reply.as_ref()) {
            request(host, generation, list.picker_list(), None, PickerRead::Retry(0));
        }
    }
    let effects = step_agents(&mut host.picker_reads_mut().agents, AgentEvent::BootReply(agents));
    run_agent_effects(host, effects, None);
}

/// Refreshes all picker catalogs against the active server immediately (reconnect / one-shot
/// empty-model boot), including the active directory's agents.
pub fn refresh(host: &mut dyn ConnectHost) {
    for list in GLOBAL_LISTS {
        let generation = {
            let pr = host.picker_reads_mut();
            pr.due[list.idx()] = None;
            pr.next_global(list)
        };
        request(host, generation, list.picker_list(), None, PickerRead::Fresh);
    }
    let active_dir = host.agent_directory();
    let effects = step_agents(
        &mut host.picker_reads_mut().agents,
        AgentEvent::Refresh { active_dir: active_dir.as_deref() },
    );
    run_agent_effects(host, effects, None);
}

/// Coalesces an SSE `*.updated` notification for a single catalog list: multiple events within
/// [`SETTLE_SECS`] (or within [`MIN_GAP_SECS`] of the prior SSE-triggered read) collapse into one
/// HTTP GET without bumping generation mid-flight (`packages/client/src/solid/data.ts:346-356,1460-1528`).
pub fn schedule(host: &mut dyn ConnectHost, list: PickerList, now: f64) {
    let Some(global) = list.global() else {
        on_agent_updated(host, None, None, now);
        return;
    };
    let i = global.idx();
    let pr = host.picker_reads_mut();
    let min_at = pr.last_sent[i].map_or(0.0, |last| last + MIN_GAP_SECS);
    pr.due[i] = Some((now + SETTLE_SECS).max(min_at));
}

/// Handles an SSE `agent.updated` event: invalidates cached directories affected by `loc` (`None`
/// = locationless global update) and schedules a debounced refetch for the active or default
/// location when affected. Returns `true` when a debounced refetch was armed.
pub fn on_agent_updated(host: &mut dyn ConnectHost, loc: Option<&str>, server_dir: Option<&str>, now: f64) -> bool {
    let active_dir = host.agent_directory();
    let effects = step_agents(
        &mut host.picker_reads_mut().agents,
        AgentEvent::Updated { loc, active_dir: active_dir.as_deref(), server_dir, now },
    );
    let mut armed = false;
    for effect in effects {
        match effect {
            AgentEffect::WakeAfter(_) => armed = true,
            AgentEffect::Fetch { dir, attempt, read } => request(host, attempt, PickerList::Agents, dir, read),
            AgentEffect::Changed => {
                let _ = project_agents(host);
            }
        }
    }
    armed
}

/// Ensures the active composer directory's `/api/agent?location[directory]=…` catalog is loaded
/// and projected onto the host's picker state. Runs on the active server in `poll_jobs`.
pub fn sync_active_agents(host: &mut dyn ConnectHost, tx: &mut Tx) -> bool {
    ensure_active_agents(host, false, tx)
}

/// Like [`sync_active_agents`], optionally retrying a `Failed` location (used when opening the
/// agent picker or cycling agents).
pub fn ensure_active_agents(host: &mut dyn ConnectHost, force_retry: bool, tx: &mut Tx) -> bool {
    if !host.server_connected() {
        return false;
    }
    let dir = host.agent_directory().unwrap_or_default();
    let (need_ensure, need_project) = {
        let agents = &host.picker_reads().agents;
        (agents.needs_ensure(&dir, force_retry), agents.needs_project(&dir))
    };
    if !need_ensure && !need_project {
        return false;
    }
    if need_ensure {
        let effects = step_agents(
            &mut host.picker_reads_mut().agents,
            AgentEvent::Ensure { dir: &dir, force_retry },
        );
        run_agent_effects(host, effects, Some(tx));
    }
    if project_agents(host) {
        tx.instant();
        host.on_models_changed(tx);
        return true;
    }
    false
}

/// Records agents returned by a location-scoped catalog sync (`catalog::apply_read`) into `dir`'s
/// slot and projects onto the picker only if `dir` is the active (or fallback) location.
pub(crate) fn seed_agents(host: &mut dyn ConnectHost, dir: Option<&str>, reply: &Value) {
    let slot = dir.unwrap_or_default();
    let effects = step_agents(&mut host.picker_reads_mut().agents, AgentEvent::Seed { dir: slot, reply });
    run_agent_effects(host, effects, None);
}

/// Dispatches any coalesced single-list catalog reads whose deadline has elapsed and schedules
/// the next wake for pending deadlines.
pub fn poll(host: &mut dyn ConnectHost, now: f64, tx: &mut Tx) {
    let mut fire = Vec::new();
    let mut next_due = None::<f64>;
    {
        let pr = host.picker_reads_mut();
        for list in GLOBAL_LISTS {
            let i = list.idx();
            let Some(due) = pr.due[i] else { continue };
            if due <= now + 1e-9 {
                pr.due[i] = None;
                pr.last_sent[i] = Some(now);
                fire.push((list.picker_list(), pr.next_global(list)));
            } else {
                next_due = Some(next_due.map_or(due, |best| best.min(due)));
            }
        }
    }
    for (list, generation) in fire {
        request(host, generation, list, None, PickerRead::Fresh);
    }
    if let Some(due) = next_due {
        tx.wake_after(Duration::from_secs_f64((due - now).max(0.0)));
    }
    let effects = step_agents(&mut host.picker_reads_mut().agents, AgentEvent::Tick { now });
    run_agent_effects(host, effects, Some(tx));
}

fn request(host: &mut dyn ConnectHost, generation: Attempt, list: PickerList, dir: Option<String>, read: PickerRead) {
    host.spawn_job(ConnectJob::Server {
        delay: read.delay(),
        request: ConnectRequest::PickerRead { generation, list, dir, read },
    });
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
        Err(e) => (None, e.status().is_some_and(|s| matches!(s, 400..=499) && s != 429)),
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
    let Some(global) = list.global() else {
        let slot = dir.as_deref().unwrap_or_default();
        let effects = step_agents(
            &mut host.picker_reads_mut().agents,
            AgentEvent::Reply { dir: slot, attempt: generation, read, value, client_error },
        );
        run_agent_effects(host, effects, Some(tx));
        return;
    };
    if host.picker_reads().current_global(global) != generation {
        return;
    }
    if global.apply(host, value.as_ref()) {
        tx.instant();
        host.on_models_changed(tx);
    } else if !client_error
        && let Some(next) = read.failed()
    {
        request(host, generation, list, None, next);
    }
}
