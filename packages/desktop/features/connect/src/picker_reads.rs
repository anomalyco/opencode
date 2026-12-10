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

use crate::list_intern::StoredList;
use crate::{ConnectHost, ConnectJob, ConnectReply, ConnectRequest};

/// Trailing debounce window for SSE `*.updated` bursts (seconds; matches official `settleMs` in
/// `packages/client/src/solid/data.ts:346-356`).
const SETTLE_SECS: f64 = 0.25;
/// Minimum interval between SSE-triggered refetches for the same catalog list (seconds).
const MIN_GAP_SECS: f64 = 1.0;
/// Maximum number of per-directory slots kept per catalog per server.
pub(crate) const MAX_LOCATIONS: usize = 32;
/// Target cap on total non-default per-directory slots retained per catalog on a parked server
/// during [`PickerReads::trim_parked`]. The server-default (`""`) fallback, explicitly pinned
/// `keep_dirs`, and in-flight reads are never evicted, so more than `MAX_PARKED_LOCATIONS`
/// non-default slots may remain when protected.
pub const MAX_PARKED_LOCATIONS: usize = 2;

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

    fn idx(self) -> usize { self as usize }

    fn path(self, dir: Option<&str>) -> String {
        let ep = match self {
            Self::Providers => "provider",
            Self::Config => "config",
            Self::Models => "model",
            Self::Agents => "agent",
            Self::Integrations => "integration",
        };
        format!("/api/{ep}{}", location_query(dir))
    }
}

fn extract_list(reply: Option<&Value>) -> Option<&Value> {
    reply.map(|v| v.get("data").unwrap_or(v)).filter(|v| v.is_array())
}

/// Takes ownership of the array payload (unwrapping `data`) and canonical dir without cloning.
fn extract_list_owned(reply: Option<Value>) -> Option<(Value, Option<String>)> {
    let v = reply?;
    let canon = canonical_dir(Some(&v)).map(str::to_owned);
    let list = match v { Value::Object(mut map) => map.remove("data")?, other => other };
    list.is_array().then_some((list, canon))
}

pub(crate) fn canonical_dir(reply: Option<&Value>) -> Option<&str> {
    reply.and_then(|v| v.get("location")?.get("directory")?.as_str()).filter(|d| !d.is_empty())
}

fn dir_opt(dir: &str) -> Option<String> { (!dir.is_empty()).then(|| dir.to_owned()) }

fn dir_eq(a: &str, b: &str) -> bool { same_path(trim_path(a), trim_path(b)) }

fn shrink_map<V>(map: &mut HashMap<String, V>) {
    if map.is_empty() {
        if map.capacity() > 0 {
            map.shrink_to_fit();
        }
        return;
    }
    let target = map.len().saturating_mul(2).max(4);
    if map.capacity() > target.saturating_add(4) {
        map.shrink_to(target);
    }
}

fn slot_rev(slot: &CatalogSlot) -> Option<u64> {
    match slot {
        CatalogSlot::Idle => Some(0),
        CatalogSlot::Loaded { rev, .. } | CatalogSlot::Failed { rev, .. } => Some(*rev),
        CatalogSlot::Loading { .. } | CatalogSlot::Debouncing { .. } => None,
    }
}

fn is_kept_dir(key: &str, keep_dirs: &[&str]) -> bool {
    !key.is_empty() && keep_dirs.iter().copied().any(|d| !d.is_empty() && (d == key || dir_eq(d, key)))
}

/// Syncs a landed `/api/provider` or `/api/integration` reply into `Catalogs` for `(server, dir)`
/// (and optionally its canonical directory `canon`), parsing the JSON payload once.
fn sync_catalogs_slots(host: &mut dyn ConnectHost, list: PickerList, dir: &str, canon: Option<&str>, value: &Value) {
    let server = host.server_key();
    let dir = (!dir.is_empty()).then_some(dir);
    let canon = canon.filter(|c| !c.is_empty());
    let evicted = match list {
        PickerList::Providers => host.catalogs_mut().store_providers(&server, dir, canon, crate::catalog::parse_providers(value)),
        PickerList::Integrations => host.catalogs_mut().store_integrations(&server, dir, canon, opencode_kit::integration::parse_integrations(value)),
        PickerList::Config | PickerList::Models | PickerList::Agents => return,
    };
    drop_evicted(host, list, &evicted);
}

/// Per-location fetch state for a single catalog (`/api/{provider,config,model,agent,integration}`).
#[derive(Clone, Debug, Default)]
enum CatalogSlot {
    /// Not yet loaded for this location, or invalidated and waiting to be read.
    #[default]
    Idle,
    /// Waiting for an SSE `*.updated` burst to settle before sending a GET; preserves the
    /// last known list so the picker does not flicker empty while waiting.
    Debouncing { due: f64, list: Option<StoredList>, rev: u64 },
    /// A GET is in flight for this location; preserves the last known list while reloading.
    Loading { attempt: Attempt, list: Option<StoredList>, rev: u64 },
    /// Loaded and fresh for this location.
    Loaded { list: StoredList, rev: u64 },
    /// Retries exhausted (or 4xx); retries on invalidation, reconnect, or opening the picker.
    Failed { list: Option<StoredList>, rev: u64 },
}

impl CatalogSlot {
    fn is_debouncing(&self) -> bool { matches!(self, Self::Debouncing { .. }) }
    fn is_in_flight(&self) -> bool { matches!(self, Self::Loading { .. } | Self::Debouncing { .. }) }

    fn list(&self) -> Option<(&StoredList, u64)> {
        match self {
            Self::Idle => None,
            Self::Debouncing { list, rev, .. } | Self::Loading { list, rev, .. } | Self::Failed { list, rev } => {
                list.as_ref().map(|v| (v, *rev))
            }
            Self::Loaded { list, rev } => Some((list, *rev)),
        }
    }

    fn take_list(self) -> (Option<StoredList>, u64) {
        match self {
            Self::Idle => (None, 0),
            Self::Debouncing { list, rev, .. } | Self::Loading { list, rev, .. } | Self::Failed { list, rev } => {
                (list, rev)
            }
            Self::Loaded { list, rev } => (Some(list), rev),
        }
    }
}

/// Server-scoped per-location catalog cache and fetch state machine.
struct LocationCatalog {
    kind: PickerList,
    seq: Seq,
    rev: u64,
    /// Keyed by directory path (`""` = server default location).
    slots: HashMap<String, CatalogSlot>,
    /// Number of entries in `slots` currently in `CatalogSlot::Debouncing` (O(1) idle poll skip).
    debouncing_count: usize,
    /// Last SSE-triggered send timestamp per directory, for `MIN_GAP_SECS` throttling.
    last_sent: HashMap<String, f64>,
    /// Non-zero `content_id` currently projected onto the host's picker state (`0` = none).
    projected_cid: u64,
}

impl LocationCatalog {
    fn new(kind: PickerList) -> Self {
        Self { kind, seq: Seq::default(), rev: 0, slots: HashMap::new(), debouncing_count: 0, last_sent: HashMap::new(), projected_cid: 0 }
    }
}

enum CatalogEvent<'a> {
    BootReply(Option<(&'a Value, Option<&'a str>)>),
    Ensure { dir: &'a str, force_retry: bool },
    Refresh { active_dir: Option<&'a str> },
    Updated { loc: Option<&'a str>, active_dir: Option<&'a str>, server_dir: Option<&'a str>, now: f64 },
    Tick { now: f64 },
    Reply { dir: &'a str, attempt: Attempt, read: PickerRead, value: Option<(&'a Value, Option<&'a str>)>, client_error: bool, connected: bool },
    Seed { dir: &'a str, reply: &'a Value },
}

enum CatalogEffect {
    Fetch { dir: Option<String>, attempt: Attempt, read: PickerRead },
    WakeAfter(Duration),
    /// Carries the newly stored `content_id` so callers can project the fresh raw `Value` without
    /// deserializing compact bytes.
    Changed(u64),
}

impl LocationCatalog {
    fn next_rev(&mut self) -> u64 {
        self.rev += 1;
        self.rev
    }

    fn set_slot(&mut self, key: String, slot: CatalogSlot) {
        if slot.is_debouncing() { self.debouncing_count += 1; }
        if self.slots.insert(key, slot).as_ref().is_some_and(CatalogSlot::is_debouncing) { self.debouncing_count -= 1; }
    }

    fn remove_slot(&mut self, key: &str) -> Option<CatalogSlot> {
        let prev = self.slots.remove(key);
        if prev.as_ref().is_some_and(CatalogSlot::is_debouncing) { self.debouncing_count -= 1; }
        prev
    }

    fn retain_locations(&mut self, mut keep: impl FnMut(&str) -> bool) {
        let count = &mut self.debouncing_count;
        self.slots.retain(|k, v| {
            let kept = keep(k.as_str());
            if !kept && v.is_debouncing() { *count -= 1; }
            kept
        });
        self.last_sent.retain(|k, _| keep(k.as_str()));
        shrink_map(&mut self.slots);
        shrink_map(&mut self.last_sent);
    }

    fn evict_if_full(&mut self, target: &str, keep_a: &str, keep_b: Option<&str>) {
        if self.slots.contains_key(target) {
            return;
        }
        while self.slots.len() >= MAX_LOCATIONS {
            let min_rev = self.slots.iter()
                .filter(|(k, _)| !k.is_empty() && k.as_str() != keep_a && keep_b != Some(k.as_str()))
                .filter_map(|(_, v)| slot_rev(v))
                .min();
            let Some(min_rev) = min_rev else { break };
            let last_sent = &mut self.last_sent;
            self.slots.retain(|k, v| {
                let drop_it = !k.is_empty() && k.as_str() != keep_a && keep_b != Some(k.as_str()) && slot_rev(v) == Some(min_rev);
                if drop_it { last_sent.remove(k); }
                !drop_it
            });
        }
    }

    fn trim_parked(&mut self, keep_dirs: &[&str]) -> usize {
        let before = self.slots.len();
        let mut excess = self.slots.keys().filter(|k| !k.is_empty()).count().saturating_sub(MAX_PARKED_LOCATIONS);
        while excess > 0 {
            let min_rev = self.slots.iter()
                .filter(|(k, _)| !k.is_empty() && !is_kept_dir(k.as_str(), keep_dirs))
                .filter_map(|(_, v)| slot_rev(v))
                .min();
            let Some(min_rev) = min_rev else { break };
            let last_sent = &mut self.last_sent;
            self.slots.retain(|k, v| {
                let drop_it = excess > 0 && !k.is_empty() && !is_kept_dir(k.as_str(), keep_dirs) && slot_rev(v) == Some(min_rev);
                if drop_it {
                    last_sent.remove(k);
                    excess -= 1;
                }
                !drop_it
            });
        }
        self.last_sent.retain(|k, _| self.slots.contains_key(k));
        shrink_map(&mut self.slots);
        shrink_map(&mut self.last_sent);
        before.saturating_sub(self.slots.len())
    }

    fn set_canon_slot(&mut self, dir: &str, alias: Option<&str>, list: StoredList, rev: u64) {
        if let Some(canon) = alias && !self.slots.get(canon).is_some_and(CatalogSlot::is_in_flight) {
            self.evict_if_full(canon, dir, Some(canon));
            self.set_slot(canon.to_owned(), CatalogSlot::Loaded { list, rev });
        }
    }

    fn store_loaded(&mut self, dir: &str, list: &Value, canon: Option<&str>) -> u64 {
        let stored = StoredList::intern(self.kind, list);
        let cid = stored.content_id;
        let alias = canon.filter(|c| !c.is_empty() && *c != dir);
        self.evict_if_full(dir, dir, alias);
        let rev = self.next_rev();
        self.set_slot(dir.to_owned(), CatalogSlot::Loaded { list: stored.clone(), rev });
        self.set_canon_slot(dir, alias, stored, rev);
        cid
    }

    fn schedule_slot(&mut self, dir: &str, now: f64) {
        self.evict_if_full(dir, dir, None);
        let min_at = self.last_sent.get(dir).map_or(0.0, |last| last + MIN_GAP_SECS);
        let due = (now + SETTLE_SECS).max(min_at);
        let (list, rev) = self.remove_slot(dir).map_or((None, 0), CatalogSlot::take_list);
        self.set_slot(dir.to_owned(), CatalogSlot::Debouncing { due, list, rev });
    }

    fn start_fetch(&mut self, dir: &str, read: PickerRead) -> CatalogEffect {
        self.evict_if_full(dir, dir, None);
        let (list, rev) = self.remove_slot(dir).map_or((None, 0), CatalogSlot::take_list);
        let attempt = self.seq.next();
        self.set_slot(dir.to_owned(), CatalogSlot::Loading { attempt, list, rev });
        CatalogEffect::Fetch { dir: dir_opt(dir), attempt, read }
    }

    fn effective_list(&self, dir: &str) -> Option<&StoredList> {
        self.slots
            .get(dir)
            .and_then(CatalogSlot::list)
            .map(|(v, _)| v)
            .or_else(|| (!dir.is_empty()).then(|| self.slots.get("").and_then(CatalogSlot::list).map(|(v, _)| v)).flatten())
    }

    fn needs_ensure(&self, dir: &str, force_retry: bool) -> bool {
        match self.slots.get(dir) {
            None | Some(CatalogSlot::Idle) => true,
            Some(CatalogSlot::Failed { .. }) => force_retry,
            Some(CatalogSlot::Loaded { .. } | CatalogSlot::Loading { .. } | CatalogSlot::Debouncing { .. }) => false,
        }
    }

    fn needs_project(&self, dir: &str) -> bool {
        if self.kind == PickerList::Integrations { return false; }
        self.effective_list(dir).is_some_and(|s| self.projected_cid != s.content_id)
    }
}

fn step_catalog(state: &mut LocationCatalog, event: CatalogEvent<'_>) -> Effects<CatalogEffect> {
    let mut effects = Effects::none();
    match event {
        CatalogEvent::BootReply(reply) => {
            if let Some((list, canon)) = reply {
                let cid = state.store_loaded("", list, canon);
                effects.push(CatalogEffect::Changed(cid));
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
            let target = active_dir.filter(|d| !d.is_empty()).unwrap_or("");
            state.retain_locations(|k| k == target);
            effects.push(state.start_fetch(target, PickerRead::Fresh));
        }
        CatalogEvent::Updated { loc, active_dir, server_dir, now } => {
            let active = active_dir.filter(|d| !d.is_empty());
            match loc.filter(|d| !d.is_empty()) {
                None => {
                    state.retain_locations(|k| k.is_empty() || active.is_some_and(|a| k == a));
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
                        state.retain_locations(|k| k.is_empty() || !dir_eq(k, dir));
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
            if let Some((list, canon)) = value {
                let cid = state.store_loaded(dir, list, canon);
                effects.push(CatalogEffect::Changed(cid));
            } else {
                let (list, rev) = state.remove_slot(dir).map_or((None, 0), CatalogSlot::take_list);
                if connected && !client_error {
                    let next = read.failed();
                    state.set_slot(dir.to_owned(), CatalogSlot::Loading { attempt, list, rev });
                    effects.push(CatalogEffect::Fetch { dir: dir_opt(dir), attempt, read: next });
                } else {
                    state.set_slot(dir.to_owned(), CatalogSlot::Failed { list, rev });
                }
            }
        }
        CatalogEvent::Seed { dir, reply } => {
            let Some(raw) = extract_list(Some(reply)) else {
                return effects;
            };
            let canon = canonical_dir(Some(reply)).map(str::to_owned);
            let alias = canon.as_deref().filter(|c| !c.is_empty() && *c != dir);
            let stored = StoredList::intern(state.kind, raw);
            let cid = stored.content_id;
            let rev = state.next_rev();
            match state.slots.get_mut(dir) {
                Some(CatalogSlot::Debouncing { list: cur, rev: cur_rev, .. }) => {
                    *cur = Some(stored.clone());
                    *cur_rev = rev;
                }
                _ => {
                    state.evict_if_full(dir, dir, alias);
                    state.set_slot(dir.to_owned(), CatalogSlot::Loaded { list: stored.clone(), rev });
                }
            }
            state.set_canon_slot(dir, alias, stored, rev);
            effects.push(CatalogEffect::Changed(cid));
        }
    }
    effects
}

/// Per-list, per-location generation & coalescing state for catalog reads. Each catalog
/// (`Providers`, `Config`, `Models`, `Agents`, `Integrations`) tracks workspace directories
/// independently so refreshing one list or directory never drops another's in-flight reply.
pub struct PickerReads {
    catalogs: [LocationCatalog; 5],
}

impl Default for PickerReads {
    fn default() -> Self {
        Self { catalogs: PickerList::POLL_ALL.map(LocationCatalog::new) }
    }
}

impl PickerReads {
    fn catalog(&self, list: PickerList) -> &LocationCatalog { &self.catalogs[list.idx()] }
    fn catalog_mut(&mut self, list: PickerList) -> &mut LocationCatalog { &mut self.catalogs[list.idx()] }
    fn has_debouncing(&self) -> bool { self.catalogs.iter().any(|c| c.debouncing_count > 0) }

    /// Trims non-default cached locations on a parked server down to [`MAX_PARKED_LOCATIONS`]
    /// most-recent slots per catalog while preserving the server-default (`""`) fallback, any
    /// directory in `keep_dirs`, and all in-flight (`Loading` / `Debouncing`) reads, then shrinks
    /// over-allocated map capacity. Returns the number of evicted slot entries.
    pub fn trim_parked(&mut self, keep_dirs: &[&str]) -> usize {
        self.catalogs.iter_mut().fold(0usize, |acc, cat| acc.saturating_add(cat.trim_parked(keep_dirs)))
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

fn projection_dir(host: &dyn ConnectHost) -> String {
    crate::connect_target_dir(host).map_or_else(|| host.agent_directory().unwrap_or_default(), |d| d.unwrap_or_default().to_owned())
}

/// Projects the active directory's resolved list for `list` (falling back to server default `""`)
/// onto the host's picker state when its `content_id` differs from what was last projected.
/// Callers must follow any `true` return with `host.finish_picker_batch()`.
fn project_list(host: &mut dyn ConnectHost, list: PickerList, fresh: Option<(u64, &Value)>) -> bool {
    if list == PickerList::Integrations {
        return false;
    }
    let dir = projection_dir(host);
    let stored = {
        let cat = host.picker_reads().catalog(list);
        let Some(stored) = cat.effective_list(&dir) else {
            return false;
        };
        if cat.projected_cid == stored.content_id {
            return false;
        }
        stored.clone()
    };
    if let Some((fresh_cid, fresh_val)) = fresh
        && fresh_cid == stored.content_id
    {
        host.apply_picker_list(list, stored.content_id, fresh_val);
    } else if !host.try_apply_cached_picker_list(list, stored.content_id) {
        let materialized = stored.materialize();
        host.apply_picker_list(list, stored.content_id, &materialized);
    }
    host.picker_reads_mut().catalog_mut(list).projected_cid = stored.content_id;
    true
}

fn dispatch_effects(
    host: &mut dyn ConnectHost,
    list: PickerList,
    effects: Effects<CatalogEffect>,
    fresh: Option<&Value>,
    mut tx: Option<&mut Tx>,
) -> (bool, bool) {
    let (mut changed, mut armed) = (false, false);
    for effect in effects {
        match effect {
            CatalogEffect::Fetch { dir, attempt, read } => request(host, attempt, list, dir, read),
            CatalogEffect::WakeAfter(delay) => {
                armed = true;
                if let Some(tx) = tx.as_deref_mut() {
                    tx.wake_after(delay);
                }
            }
            CatalogEffect::Changed(cid) => changed |= project_list(host, list, fresh.map(|v| (cid, v))),
        }
    }
    (changed, armed)
}

fn finish_projection(host: &mut dyn ConnectHost, tx: Option<&mut Tx>) {
    host.finish_picker_batch();
    if let Some(tx) = tx {
        tx.instant();
        host.on_models_changed(tx);
    }
}

fn run_effects(host: &mut dyn ConnectHost, list: PickerList, effects: Effects<CatalogEffect>, fresh: Option<&Value>, mut tx: Option<&mut Tx>) -> bool {
    let (changed, _) = dispatch_effects(host, list, effects, fresh, tx.as_deref_mut());
    if changed {
        finish_projection(host, tx);
    }
    changed
}

fn step_and_run(host: &mut dyn ConnectHost, list: PickerList, event: CatalogEvent<'_>, fresh: Option<&Value>, tx: Option<&mut Tx>) {
    let effects = step_catalog(host.picker_reads_mut().catalog_mut(list), event);
    run_effects(host, list, effects, fresh, tx);
}

/// Applies the launch read's `[providers, config, models, agents]` replies to each catalog's
/// server-default (`""`) fallback slot and schedules retries for any list that didn't arrive.
pub fn first(host: &mut dyn ConnectHost, replies: [Option<Value>; 4]) {
    for (list, reply) in PickerList::ALL.into_iter().zip(replies) {
        let extracted = extract_list_owned(reply);
        if list == PickerList::Providers && let Some((v, canon)) = &extracted {
            sync_catalogs_slots(host, list, "", canon.as_deref(), v);
        }
        let borrowed = extracted.as_ref().map(|(v, c)| (v, c.as_deref()));
        step_and_run(host, list, CatalogEvent::BootReply(borrowed), extracted.as_ref().map(|(v, _)| v), None);
    }
}

/// Refreshes all catalogs against the active server immediately (reconnect / one-shot empty-model
/// boot), including the active directory's location-scoped reads.
pub fn refresh(host: &mut dyn ConnectHost) {
    let active_dir = host.agent_directory();
    for list in PickerList::POLL_ALL {
        step_and_run(host, list, CatalogEvent::Refresh { active_dir: active_dir.as_deref() }, None, None);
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
    tx: Option<&mut Tx>,
) -> bool {
    let active_dir = host.agent_directory();
    let effects = step_catalog(
        host.picker_reads_mut().catalog_mut(list),
        CatalogEvent::Updated { loc, active_dir: active_dir.as_deref(), server_dir, now },
    );
    let (changed, armed) = dispatch_effects(host, list, effects, None, tx);
    if changed {
        host.finish_picker_batch();
    }
    armed
}

/// Ensures the active composer directory's location-scoped providers, config, models, and agents
/// are loaded and projected onto the host's picker state. Runs on the active server in `poll_jobs`.
pub fn sync_active(host: &mut dyn ConnectHost, tx: &mut Tx) -> bool {
    ensure_active(host, &PickerList::ALL, false, tx)
}

/// Ensures only the active composer directory's agents are loaded and projected, optionally
/// retrying a `Failed` location (used when opening the agent picker or cycling agents).
pub fn ensure_active_agents(host: &mut dyn ConnectHost, force_retry: bool, tx: &mut Tx) -> bool {
    ensure_active(host, &[PickerList::Agents], force_retry, tx)
}

/// Ensures each catalog in `lists` is loaded and projected for the active composer directory,
/// optionally retrying `Failed` slots when `force_retry` is true.
pub fn ensure_active(host: &mut dyn ConnectHost, lists: &[PickerList], force_retry: bool, tx: &mut Tx) -> bool {
    if !host.server_connected() {
        return false;
    }
    let dir = projection_dir(host);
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
            changed |= dispatch_effects(host, list, effects, None, Some(tx)).0;
        }
        changed |= project_list(host, list, None);
    }
    // Refetch `Integrations` when opening the model picker on a directory evicted from `Catalogs`.
    if force_retry && !dir.is_empty() && lists.contains(&PickerList::Providers) {
        let server = host.server_key();
        if !host.catalogs().has_exact_integrations(&server, Some(&dir))
            && host.picker_reads().catalog(PickerList::Integrations).needs_ensure(&dir, false)
        {
            step_and_run(host, PickerList::Integrations, CatalogEvent::Ensure { dir: &dir, force_retry: false }, None, Some(tx));
        }
    }
    if changed {
        finish_projection(host, Some(tx));
    }
    changed
}

/// Drops non-in-flight `PickerReads` slots evicted from `Catalogs` so both caches stay aligned.
pub(crate) fn drop_evicted(host: &mut dyn ConnectHost, list: PickerList, keys: &[String]) {
    let cat = host.picker_reads_mut().catalog_mut(list);
    for key in keys.iter().filter(|k| !k.is_empty()) {
        if !cat.slots.get(key).is_some_and(CatalogSlot::is_in_flight) {
            cat.remove_slot(key);
            cat.last_sent.remove(key);
        }
    }
}

/// Drops cached non-default slots after a server-default credential mutation sync.
pub(crate) fn invalidate_non_default(host: &mut dyn ConnectHost) {
    for list in [PickerList::Integrations, PickerList::Providers, PickerList::Models] {
        host.picker_reads_mut().catalog_mut(list).retain_locations(str::is_empty);
    }
}

/// Records a catalog returned by a location-scoped catalog sync (`catalog::apply_read`) into
/// `dir`'s slot and projects onto the picker only if `dir` is the active (or fallback) location.
pub(crate) fn seed(host: &mut dyn ConnectHost, list: PickerList, dir: Option<&str>, reply: &Value) {
    step_and_run(host, list, CatalogEvent::Seed { dir: dir.unwrap_or_default(), reply }, extract_list(Some(reply)), None);
}

/// Dispatches any coalesced catalog reads whose deadline has elapsed and schedules the next wake.
pub fn poll(host: &mut dyn ConnectHost, now: f64, tx: &mut Tx) {
    if !host.picker_reads().has_debouncing() { return; }
    for list in PickerList::POLL_ALL {
        if host.picker_reads().catalog(list).debouncing_count == 0 { continue; }
        step_and_run(host, list, CatalogEvent::Tick { now }, None, Some(tx));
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
        WireKind::Redirected { .. } | WireKind::NotOpenCode { .. } | WireKind::Shape(_) | WireKind::TooLarge { .. } | WireKind::PartialOutput { .. } => false,
    }
}

pub(crate) fn execute(server: &Server, generation: Attempt, list: PickerList, dir: Option<String>, read: PickerRead) -> ConnectReply {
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
    let extracted = extract_list_owned(value);
    let connected = host.server_connected();
    let borrowed = extracted.as_ref().map(|(v, c)| (v, c.as_deref()));
    let effects = step_catalog(
        host.picker_reads_mut().catalog_mut(list),
        CatalogEvent::Reply { dir: slot, attempt: generation, read, value: borrowed, client_error, connected },
    );
    let landed = match &effects {
        Effects::None => false,
        Effects::One(e) => matches!(e, CatalogEffect::Changed(_)),
        Effects::Two(a, b) => matches!(a, CatalogEffect::Changed(_)) || matches!(b, CatalogEffect::Changed(_)),
        Effects::Many(v) => v.iter().any(|e| matches!(e, CatalogEffect::Changed(_))),
    };
    let mut catalog_updated = false;
    if landed
        && matches!(list, PickerList::Providers | PickerList::Integrations)
        && let Some((list_val, canon)) = &extracted
    {
        let canon = canon.as_deref().filter(|c| {
            !c.is_empty() && *c != slot && !host.picker_reads().catalog(list).slots.get(*c).is_some_and(CatalogSlot::is_in_flight)
        });
        sync_catalogs_slots(host, list, slot, canon, list_val);
        catalog_updated = true;
    }
    let projected = run_effects(host, list, effects, extracted.as_ref().map(|(v, _)| v), Some(tx));
    if catalog_updated {
        if !projected {
            tx.instant();
        }
        crate::catalogs_changed(host, tx);
    }
}