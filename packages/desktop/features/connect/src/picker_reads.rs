//! The composer's and Connect/Settings' per-location catalogs: `/api/provider`, `/api/config`,
//! `/api/model`, `/api/agent`, and `/api/integration` scoped by `?location[directory]=…` (matching
//! `packages/client/src/solid/data.ts:1067,1460-1528,1572-1588` and
//! `packages/app/src/providers/models/selection.tsx:324-336`). Boot populates the server-default
//! slot (`""`) as initial fallback until the active directory's read lands. Refresh on the
//! stream's new handshake, not by replaying the launch (which also restores tabs and sessions).
//! Each list and location recovers alone.

mod sync;
mod wire;

use std::cell::Cell;
use std::collections::HashMap;
use std::time::Duration;

use opencode_kit::integration::location_query;
use opencode_kit::path::{same as same_path, trim as trim_path};
use rune::machine::{Attempt, Effects, Seq};
use rune::time::Instant;

pub use sync::{
    ensure_active, ensure_active_agents, first, on_updated, poll, recover_missing_model, refresh,
    refresh_if_models_idle, refresh_if_stale, refresh_lists, set_server_directory, sync_active,
    sync_active_stamped, sync_settling,
};
pub(crate) use sync::{apply, drop_evicted, invalidate_non_default, seed, seed_preparsed};
pub use wire::{PickerRead, fetch_boot_staged};
pub(crate) use wire::{
    JsonScanner, PickerReadReply, PreparsedCatalog, ResolvedStaged, canonical_dir, execute,
    fetch_integrations, fetch_staged, take_preparsed,
};

use crate::list_intern::StoredList;

/// Trailing debounce window for SSE `*.updated` bursts (seconds; matches official `settleMs` in
/// `packages/client/src/solid/data.ts:346-356`).
const SETTLE_SECS: f64 = 0.25;
/// Only used if a new location or reconnect answers empty before plugins register.
const CONFIRM_EMPTY_SECS: f64 = 1.0;
const MAX_CONFIRM_EMPTY: u8 = 2;
/// Minimum interval between SSE-triggered refetches for the same catalog list (seconds).
const MIN_GAP_SECS: f64 = 1.0;
/// Maximum number of per-directory slots kept per catalog per server.
pub(crate) const MAX_LOCATIONS: usize = 32;
/// Maximum number of per-server missing-model recovery timestamps retained.
const MAX_MISSING_RECOVERY: usize = 32;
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
    fn plugin_choices(self) -> bool {
        matches!(self, Self::Providers | Self::Models | Self::Agents)
    }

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

/// Per-location fetch state for a single catalog (`/api/{provider,config,model,agent,integration}`).
#[derive(Clone, Debug, Default)]
enum CatalogSlot {
    /// Not yet loaded for this location, or invalidated and waiting to be read.
    #[default]
    Idle,
    /// Waiting for an SSE `*.updated` burst (or empty-list confirmation) to settle before sending
    /// a GET; preserves the last known list so the picker does not flicker empty while waiting.
    Debouncing { due: f64, list: Option<StoredList>, rev: u64, confirm_empty: Option<u8> },
    /// A GET is in flight for this location; preserves the last known list while reloading.
    /// `dirty_at` stores the latest SSE invalidation clock received while in flight so bursts
    /// coalesce into at most one trailing debounced refetch after the reply lands.
    Loading { attempt: Attempt, list: Option<StoredList>, rev: u64, dirty_at: Option<f64> },
    /// Loaded and fresh for this location.
    Loaded { list: StoredList, rev: u64, loaded_at: Instant },
    /// Retries exhausted (or 4xx); retries on invalidation, reconnect, or opening the picker.
    Failed { list: Option<StoredList>, rev: u64, failed_at: Instant },
}

impl CatalogSlot {
    fn is_debouncing(&self) -> bool { matches!(self, Self::Debouncing { .. }) }
    fn is_loading(&self) -> bool { matches!(self, Self::Loading { .. }) }
    fn is_in_flight(&self) -> bool { matches!(self, Self::Loading { .. } | Self::Debouncing { .. }) }

    fn list(&self) -> Option<(&StoredList, u64)> {
        match self {
            Self::Idle => None,
            Self::Debouncing { list, rev, .. } | Self::Loading { list, rev, .. } | Self::Failed { list, rev, .. } => {
                list.as_ref().map(|v| (v, *rev))
            }
            Self::Loaded { list, rev, .. } => Some((list, *rev)),
        }
    }

    fn take_list(self) -> (Option<StoredList>, u64) {
        match self {
            Self::Idle => (None, 0),
            Self::Debouncing { list, rev, .. } | Self::Loading { list, rev, .. } | Self::Failed { list, rev, .. } => {
                (list, rev)
            }
            Self::Loaded { list, rev, .. } => (Some(list), rev),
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
    BootReply { reply: Option<(StoredList, Option<&'a str>)>, now: Instant },
    Ensure { dir: &'a str, force_retry: bool },
    Refresh { active_dir: Option<&'a str> },
    RefreshDir { dir: &'a str },
    RefreshIfStale { dir: &'a str, max_age: Duration, now: Instant },
    Updated { loc: Option<&'a str>, active_dir: Option<&'a str>, server_dir: Option<&'a str>, now: f64 },
    Tick { now: f64 },
    Reply { dir: &'a str, attempt: Attempt, read: PickerRead, payload: Option<(StoredList, Option<&'a str>)>, client_error: bool, connected: bool, now: Instant, clock: f64 },
    Seed { dir: &'a str, stored: StoredList, canon: Option<&'a str>, now: Instant },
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

    fn set_canon_slot(&mut self, dir: &str, alias: Option<&str>, list: StoredList, rev: u64, loaded_at: Instant) {
        if let Some(canon) = alias && !self.slots.get(canon).is_some_and(CatalogSlot::is_in_flight) {
            self.evict_if_full(canon, dir, Some(canon));
            self.set_slot(canon.to_owned(), CatalogSlot::Loaded { list, rev, loaded_at });
        }
    }

    fn store_stored(&mut self, dir: &str, stored: StoredList, canon: Option<&str>, loaded_at: Instant) -> u64 {
        let cid = stored.content_id;
        let alias = canon.filter(|c| !c.is_empty() && *c != dir);
        self.evict_if_full(dir, dir, alias);
        let rev = self.next_rev();
        self.set_slot(dir.to_owned(), CatalogSlot::Loaded { list: stored.clone(), rev, loaded_at });
        self.set_canon_slot(dir, alias, stored, rev, loaded_at);
        cid
    }

    fn schedule_slot(&mut self, dir: &str, now: f64) -> Option<f64> {
        self.schedule_slot_with_fallback(dir, None, now)
    }

    /// Queues a debounced refetch for `dir`, returning `Some(due)` when a `Debouncing` timer is
    /// armed. When `dir` is already `Loading`, keeps the in-flight GET intact and records
    /// `dirty_at` so the invalidation coalesces into at most one trailing refetch after reply.
    fn schedule_slot_with_fallback(
        &mut self,
        dir: &str,
        fallback: Option<(StoredList, u64)>,
        now: f64,
    ) -> Option<f64> {
        if let Some(CatalogSlot::Loading { list, rev, dirty_at, .. }) = self.slots.get_mut(dir) {
            if let Some((fb_list, fb_rev)) = fallback && (list.is_none() || fb_rev > *rev) {
                *list = Some(fb_list);
                *rev = fb_rev;
            }
            *dirty_at = Some(dirty_at.map_or(now, |prev| prev.max(now)));
            return None;
        }
        self.evict_if_full(dir, dir, None);
        let (mut list, mut rev) = self.remove_slot(dir).map_or((None, 0), CatalogSlot::take_list);
        if let Some((fb_list, fb_rev)) = fallback && (list.is_none() || fb_rev > rev) {
            list = Some(fb_list);
            rev = fb_rev;
        }
        // A cold location's first registrations unblock the composer. Coalesce the provider
        // and model notifications in this frame, without the warm catalog's trailing delay.
        let due = if !dir.is_empty() && self.kind.plugin_choices() && list.as_ref().is_none_or(StoredList::is_empty) {
            now
        } else {
            let min_at = self.last_sent.get(dir).map_or(0.0, |last| last + MIN_GAP_SECS);
            (now + SETTLE_SECS).max(min_at)
        };
        self.set_slot(dir.to_owned(), CatalogSlot::Debouncing { due, list, rev, confirm_empty: None });
        Some(due)
    }

    fn start_fetch(&mut self, dir: &str, read: PickerRead) -> CatalogEffect {
        self.evict_if_full(dir, dir, None);
        let (list, rev) = self.remove_slot(dir).map_or((None, 0), CatalogSlot::take_list);
        let attempt = self.seq.next();
        self.set_slot(dir.to_owned(), CatalogSlot::Loading { attempt, list, rev, dirty_at: None });
        CatalogEffect::Fetch { dir: dir_opt(dir), attempt, read }
    }

    fn effective_list(&self, dir: &str) -> Option<&StoredList> {
        if let Some((list, _)) = self.slots.get(dir).and_then(CatalogSlot::list) {
            return Some(list);
        }
        if dir.is_empty() { return None; }
        let (fallback, _) = self.slots.get("")?.list()?;
        // An empty default is no better than a missing one while the exact read runs.
        if self.kind.plugin_choices() && fallback.is_empty() && self.is_in_flight(dir) {
            return None;
        }
        Some(fallback)
    }

    fn needs_ensure(&self, dir: &str, force_retry: bool) -> bool {
        match self.slots.get(dir) {
            None | Some(CatalogSlot::Idle) => true,
            Some(CatalogSlot::Failed { .. }) => force_retry,
            Some(CatalogSlot::Loaded { .. } | CatalogSlot::Loading { .. } | CatalogSlot::Debouncing { .. }) => false,
        }
    }

    fn needs_stale_refresh(&self, dir: &str, max_age: Duration, now: Instant) -> bool {
        match self.slots.get(dir) {
            None | Some(CatalogSlot::Idle) => true,
            Some(CatalogSlot::Loading { .. } | CatalogSlot::Debouncing { .. }) => false,
            Some(CatalogSlot::Loaded { loaded_at, .. }) => now.saturating_duration_since(*loaded_at) >= max_age,
            Some(CatalogSlot::Failed { failed_at, .. }) => now.saturating_duration_since(*failed_at) >= max_age,
        }
    }

    fn is_loading(&self, dir: &str) -> bool {
        self.slots.get(dir).is_some_and(CatalogSlot::is_loading)
    }

    fn is_in_flight(&self, dir: &str) -> bool {
        self.slots.get(dir).is_some_and(CatalogSlot::is_in_flight)
    }

    fn is_recently_failed(&self, dir: &str, cooldown: Duration, now: Instant) -> bool {
        matches!(
            self.slots.get(dir),
            Some(CatalogSlot::Failed { failed_at, .. }) if now.saturating_duration_since(*failed_at) < cooldown
        )
    }

    /// Whether `dir`'s own slot is `Loaded` and currently projected onto the host's pickers
    /// (ensuring missing-model recovery never evaluates against another directory's catalog).
    fn is_exact_loaded_and_projected(&self, dir: &str) -> bool {
        matches!(
            self.slots.get(dir),
            Some(CatalogSlot::Loaded { list, .. }) if self.projected_cid == list.content_id
        )
    }

    fn needs_project(&self, dir: &str) -> bool {
        if self.kind == PickerList::Integrations { return false; }
        self.effective_list(dir).is_some_and(|s| self.projected_cid != s.content_id)
    }
}

fn step_catalog(state: &mut LocationCatalog, event: CatalogEvent<'_>) -> Effects<CatalogEffect> {
    let mut effects = Effects::none();
    match event {
        CatalogEvent::BootReply { reply, now } => {
            if let Some((stored, canon)) = reply {
                let cid = state.store_stored("", stored, canon, now);
                effects.push(CatalogEffect::Changed(cid));
            } else {
                effects.push(state.start_fetch("", PickerRead::Retry(0)));
            }
        }
        CatalogEvent::Ensure { dir, force_retry } => {
            if state.needs_ensure(dir, force_retry) {
                let initial = !dir.is_empty() && state.kind.plugin_choices() && !state.slots.contains_key(dir);
                effects.push(state.start_fetch(dir, if initial { PickerRead::Initial } else { PickerRead::Fresh }));
            }
        }
        CatalogEvent::Refresh { active_dir } => {
            let target = active_dir.filter(|d| !d.is_empty()).unwrap_or("");
            state.retain_locations(|k| k == target);
            effects.push(state.start_fetch(target, PickerRead::Fresh));
        }
        CatalogEvent::RefreshDir { dir } => {
            if !state.is_in_flight(dir) {
                effects.push(state.start_fetch(dir, PickerRead::Fresh));
            }
        }
        CatalogEvent::RefreshIfStale { dir, max_age, now } => {
            if state.needs_stale_refresh(dir, max_age, now) {
                effects.push(state.start_fetch(dir, PickerRead::Fresh));
            }
        }
        CatalogEvent::Updated { loc, active_dir, server_dir, now } => {
            let active = active_dir.filter(|d| !d.is_empty());
            let server = server_dir.filter(|d| !d.is_empty());
            let active_is_default = active.is_some_and(|a| server.is_some_and(|s| dir_eq(a, s)));
            let mut due = None;
            let mut push_due = |next: Option<f64>| {
                if let Some(d) = next {
                    due = Some(due.map_or(d, |at: f64| at.min(d)));
                }
            };
            match loc.filter(|d| !d.is_empty()) {
                None => {
                    if let Some(dir) = active && !active_is_default {
                        // A distinct directory may carry project-scoped config, providers, models,
                        // or agents, so refresh it. Only also refresh `""` when already cached;
                        // when absent, skip the speculative second GET (Home/Settings load lazily).
                        let keep_default = state.slots.contains_key("");
                        state.retain_locations(|k| (keep_default && k.is_empty()) || k == dir);
                        if keep_default {
                            push_due(state.schedule_slot("", now));
                        }
                        push_due(state.schedule_slot(dir, now));
                    } else if let Some(dir) = active && state.is_loading(dir) {
                        // `active` aliases `server_dir` and already has an in-flight read:
                        // preserve it and mark it dirty even when `""` already exists.
                        let fallback = state.slots.get("").and_then(CatalogSlot::list).map(|(l, r)| (l.clone(), r));
                        state.retain_locations(|k| k == dir);
                        push_due(state.schedule_slot_with_fallback(dir, fallback, now));
                    } else {
                        // Either no active directory, or `active` aliases `server_dir` (both hit
                        // the same server default location, and `""`'s reply aliases `canon`).
                        let fallback = active.and_then(|dir| {
                            state.slots.get(dir).and_then(CatalogSlot::list).map(|(l, r)| (l.clone(), r))
                        });
                        state.retain_locations(str::is_empty);
                        push_due(state.schedule_slot_with_fallback("", fallback, now));
                    }
                }
                Some(dir) => {
                    let is_default = server.is_some_and(|s| dir_eq(s, dir));
                    if let Some(a) = active.filter(|a| dir_eq(a, dir)) {
                        if is_default {
                            if state.is_loading(a) {
                                let fallback = state.slots.get("").and_then(CatalogSlot::list).map(|(l, r)| (l.clone(), r));
                                state.retain_locations(|k| k == a || (!k.is_empty() && !dir_eq(k, dir)));
                                push_due(state.schedule_slot_with_fallback(a, fallback, now));
                            } else {
                                let fallback = state.slots.get(a).and_then(CatalogSlot::list).map(|(l, r)| (l.clone(), r));
                                state.retain_locations(|k| k.is_empty() || !dir_eq(k, dir));
                                push_due(state.schedule_slot_with_fallback("", fallback, now));
                            }
                        } else {
                            push_due(state.schedule_slot(a, now));
                        }
                    } else {
                        state.retain_locations(|k| k.is_empty() || !dir_eq(k, dir));
                        if is_default && (active.is_none() || state.slots.contains_key("")) {
                            push_due(state.schedule_slot("", now));
                        }
                    }
                }
            }
            if let Some(at) = due {
                effects.push(CatalogEffect::WakeAfter(Duration::from_secs_f64((at - now).max(0.0))));
            }
        }
        CatalogEvent::Tick { now } => {
            let mut due_keys = Vec::new();
            let mut next_due = None::<f64>;
            for (k, slot) in &state.slots {
                if let CatalogSlot::Debouncing { due, confirm_empty, .. } = slot {
                    if *due <= now + 1e-9 {
                        due_keys.push((k.clone(), *confirm_empty));
                    } else {
                        next_due = Some(next_due.map_or(*due, |best| best.min(*due)));
                    }
                }
            }
            for (key, confirm_empty) in due_keys {
                state.last_sent.insert(key.clone(), now);
                let read = confirm_empty.map_or(PickerRead::Fresh, PickerRead::ConfirmEmpty);
                effects.push(state.start_fetch(&key, read));
            }
            if let Some(due) = next_due {
                effects.push(CatalogEffect::WakeAfter(Duration::from_secs_f64((due - now).max(0.0))));
            }
        }
        CatalogEvent::Reply { dir, attempt, read, payload, client_error, connected, now, clock } => {
            let dirty_at = match state.slots.get(dir) {
                Some(CatalogSlot::Loading { attempt: cur, dirty_at, .. }) if *cur == attempt => *dirty_at,
                _ => return effects,
            };
            if let Some((stored, canon)) = payload {
                let prev_non_empty = match state.slots.get(dir).and_then(CatalogSlot::list) {
                    Some((l, _)) if !l.is_empty() => true,
                    _ => !dir.is_empty()
                        && state.slots.get("").and_then(CatalogSlot::list).is_some_and(|(l, _)| !l.is_empty()),
                };
                let next_confirm = if state.kind.plugin_choices() && stored.is_empty() {
                    match read {
                        PickerRead::Initial | PickerRead::Fresh if prev_non_empty => Some(0),
                        PickerRead::Initial => Some(MAX_CONFIRM_EMPTY),
                        PickerRead::ConfirmEmpty(n) if prev_non_empty && n < MAX_CONFIRM_EMPTY => Some(n + 1),
                        _ => None,
                    }
                } else {
                    None
                };
                if state.kind.plugin_choices() && stored.is_empty() && (dirty_at.is_some() || next_confirm.is_some()) {
                    let (prev_list, prev_rev) = state.remove_slot(dir).map_or((None, 0), CatalogSlot::take_list);
                    if let Some(at) = dirty_at {
                        let min_at = state.last_sent.get(dir).map_or(0.0, |last| last + MIN_GAP_SECS);
                        let due = (at + SETTLE_SECS).max(min_at);
                        state.set_slot(dir.to_owned(), CatalogSlot::Debouncing { due, list: prev_list, rev: prev_rev, confirm_empty: None });
                        effects.push(CatalogEffect::WakeAfter(Duration::from_secs_f64((due - clock).max(0.0))));
                    } else if let Some(step) = next_confirm {
                        let wait = if prev_non_empty { CONFIRM_EMPTY_SECS * f64::from(step + 1) } else { CONFIRM_EMPTY_SECS };
                        state.set_slot(dir.to_owned(), CatalogSlot::Debouncing { due: clock + wait, list: prev_list, rev: prev_rev, confirm_empty: Some(step) });
                        effects.push(CatalogEffect::WakeAfter(Duration::from_secs_f64(wait)));
                    }
                    return effects;
                }
                effects.push(CatalogEffect::Changed(state.store_stored(dir, stored, canon, now)));
                if let Some(at) = dirty_at && let Some(due) = state.schedule_slot(dir, at) {
                    effects.push(CatalogEffect::WakeAfter(Duration::from_secs_f64((due - clock).max(0.0))));
                }
            } else {
                let (list, rev) = state.remove_slot(dir).map_or((None, 0), CatalogSlot::take_list);
                if connected && !client_error {
                    // The scheduled retry starts strictly after `dirty_at`, so it will observe any
                    // invalidation that arrived while this failed attempt was in flight.
                    state.set_slot(dir.to_owned(), CatalogSlot::Loading { attempt, list, rev, dirty_at: None });
                    effects.push(CatalogEffect::Fetch { dir: dir_opt(dir), attempt, read: read.failed() });
                } else {
                    state.set_slot(dir.to_owned(), CatalogSlot::Failed { list, rev, failed_at: now });
                    if connected && let Some(at) = dirty_at && let Some(due) = state.schedule_slot(dir, at) {
                        effects.push(CatalogEffect::WakeAfter(Duration::from_secs_f64((due - clock).max(0.0))));
                    }
                }
            }
        }
        CatalogEvent::Seed { dir, stored, canon, now } => {
            let alias = canon.filter(|c| !c.is_empty() && *c != dir);
            let cid = stored.content_id;
            let rev = state.next_rev();
            match state.slots.get_mut(dir) {
                Some(
                    CatalogSlot::Debouncing { list: cur, rev: cur_rev, .. }
                    | CatalogSlot::Loading { list: cur, rev: cur_rev, .. },
                ) => {
                    *cur = Some(stored.clone());
                    *cur_rev = rev;
                }
                _ => {
                    state.evict_if_full(dir, dir, alias);
                    state.set_slot(dir.to_owned(), CatalogSlot::Loaded { list: stored.clone(), rev, loaded_at: now });
                }
            }
            state.set_canon_slot(dir, alias, stored, rev, now);
            effects.push(CatalogEffect::Changed(cid));
        }
    }
    effects
}

/// Monotonic input stamp gating [`sync_active_stamped`] to O(1) with zero allocations on frames
/// where route, tabs, default draft directory, settings screen, Connect dialog, sessions lineage,
/// server checkout, connection status, active server, and [`PickerReads`] state have not changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncActiveStamp {
    pub route_ver: u64,
    pub tabs_ver: u64,
    pub default_dir_ver: u64,
    pub settings_ver: u64,
    pub connect_ver: u64,
    pub sessions_lineage_ver: (u64, u64),
    pub checkout_ver: u64,
    pub source_ver: (u64, u64),
    pub active_server_hash: u64,
    pub picker_reads_rev: u64,
}

/// Per-list, per-location generation & coalescing state for catalog reads. Each catalog
/// (`Providers`, `Config`, `Models`, `Agents`, `Integrations`) tracks workspace directories
/// independently so refreshing one list or directory never drops another's in-flight reply.
pub struct PickerReads {
    catalogs: [LocationCatalog; 5],
    /// Monotonic revision incremented on every catalog mutation or parked-slot eviction.
    rev: u64,
    /// Last verified [`SyncActiveStamp`] (stored in `Cell` for untracked O(1) fast-path hits).
    last_sync: Cell<Option<SyncActiveStamp>>,
    /// Server's reported default directory (`GET /api/location`), so reads against that directory
    /// share the server-default (`""`) slot instead of issuing duplicate GETs.
    default_dir: Option<String>,
    /// Per-server bounded throttle of missing-model recovery attempts keyed by `(dir, model_key)`.
    missing_recovery: HashMap<(String, String), Instant>,
}

impl Default for PickerReads {
    fn default() -> Self {
        Self {
            catalogs: PickerList::POLL_ALL.map(LocationCatalog::new),
            rev: 0,
            last_sync: Cell::new(None),
            default_dir: None,
            missing_recovery: HashMap::new(),
        }
    }
}

impl PickerReads {
    /// Records the server's reported default directory and returns `true` when it changed away
    /// from a previously known directory (after dropping obsolete `""` default-alias slots).
    pub fn set_server_dir(&mut self, dir: &str) -> bool {
        let next = (!dir.is_empty()).then_some(dir);
        if self.default_dir.as_deref() == next {
            return false;
        }
        // Preserve an initial cold-boot `""` slot when learning `default_dir` for the first time
        // (`None -> Some`), and drop obsolete `""` aliases whenever a known default changes or clears.
        let changed_from_known = match (self.default_dir.as_deref(), next) {
            (Some(old), Some(new)) => !dir_eq(old, new),
            (Some(_), None) => true,
            (None, _) => false,
        };
        if changed_from_known {
            for cat in &mut self.catalogs {
                cat.remove_slot("");
                cat.last_sent.remove("");
                shrink_map(&mut cat.slots);
                shrink_map(&mut cat.last_sent);
            }
        }
        self.default_dir = next.map(str::to_owned);
        self.rev = self.rev.wrapping_add(1);
        changed_from_known
    }

    fn default_dir(&self) -> Option<&str> {
        self.default_dir.as_deref()
    }

    fn is_default_alias_covered(&self, list: PickerList, force_retry: bool) -> bool {
        let Some(default) = self.default_dir.as_deref() else { return false };
        let cat = self.catalog(list);
        cat.slots.keys().any(|k| !k.is_empty() && dir_eq(k, default) && !cat.needs_ensure(k, force_retry))
    }

    fn is_default_dir(&self, dir: &str) -> bool {
        !dir.is_empty() && self.default_dir.as_deref().is_some_and(|s| dir_eq(dir, s))
    }

    fn effective_needs_ensure(&self, list: PickerList, dir: &str, force_retry: bool) -> bool {
        let cat = self.catalog(list);
        if !cat.needs_ensure(dir, force_retry) {
            return false;
        }
        !(self.is_default_dir(dir) && !cat.needs_ensure("", force_retry))
    }

    fn effective_needs_stale_refresh(&self, list: PickerList, dir: &str, max_age: Duration, now: Instant) -> bool {
        let cat = self.catalog(list);
        if !cat.needs_stale_refresh(dir, max_age, now) {
            return false;
        }
        !(self.is_default_dir(dir) && !cat.needs_stale_refresh("", max_age, now))
    }

    /// The server default is a display fallback, not permission to send with another
    /// location's model or agent. When `dir` matches this server's own reported default directory,
    /// the `""` slot represents the exact same location. A refresh with an exact list needn't
    /// hold a submission.
    pub fn draft_choices(&self, dir: &str) -> DraftChoices {
        let mut result = DraftChoices::Ready;
        let use_default = self.is_default_dir(dir);
        for kind in [PickerList::Models, PickerList::Agents] {
            let catalog = self.catalog(kind);
            let Some(slot) = catalog
                .slots
                .get(dir)
                .or_else(|| use_default.then(|| catalog.slots.get("")).flatten())
            else {
                return DraftChoices::Unavailable;
            };
            if slot.list().is_some_and(|(list, _)| list.content_id == catalog.projected_cid) {
                continue;
            }
            if !slot.is_in_flight() { return DraftChoices::Unavailable; }
            result = DraftChoices::Loading;
        }
        result
    }

    fn catalog(&self, list: PickerList) -> &LocationCatalog { &self.catalogs[list.idx()] }
    fn catalog_mut(&mut self, list: PickerList) -> &mut LocationCatalog {
        self.rev = self.rev.wrapping_add(1);
        &mut self.catalogs[list.idx()]
    }
    fn has_debouncing(&self) -> bool { self.catalogs.iter().any(|c| c.debouncing_count > 0) }

    /// Earliest pending catalog debounce deadline (`None` in O(1) when nothing is debouncing).
    pub fn next_debounce_due(&self) -> Option<f64> {
        if !self.has_debouncing() { return None; }
        self.catalogs
            .iter()
            .filter(|c| c.debouncing_count > 0)
            .flat_map(|c| c.slots.values())
            .filter_map(|s| match *s { CatalogSlot::Debouncing { due, .. } => Some(due), _ => None })
            .reduce(f64::min)
    }

    /// Monotonic revision of this server's catalog cache (advances on every catalog mutation).
    pub fn rev(&self) -> u64 { self.rev }

    fn can_recover_missing(&self, dir: &str, model_key: &str, cooldown: Duration, now: Instant) -> bool {
        !self
            .missing_recovery
            .iter()
            .any(|((d, k), at)| d == dir && k == model_key && now.saturating_duration_since(*at) < cooldown)
    }

    fn record_missing_recovery(&mut self, dir: &str, model_key: &str, cooldown: Duration, now: Instant) {
        self.missing_recovery.retain(|_, at| now.saturating_duration_since(*at) < cooldown);
        while self.missing_recovery.len() >= MAX_MISSING_RECOVERY {
            let Some(oldest) = self.missing_recovery.iter().min_by_key(|(_, at)| *at).map(|(k, _)| k.clone()) else {
                break;
            };
            self.missing_recovery.remove(&oldest);
        }
        self.missing_recovery.insert((dir.to_owned(), model_key.to_owned()), now);
    }

    /// Clears throttled missing-model recovery timestamps (e.g. on reconnect) so newly
    /// restored servers recover immediately instead of waiting out an older cooldown.
    pub fn clear_missing_recovery(&mut self) { sync::clear_missing_recovery(self); }

    /// Whether `Providers` or `Models` for `dir` (or the server-default `""` fallback when `dir`
    /// has no exact slot yet) is currently `Loading` or `Debouncing`.
    pub fn is_catalog_settling(&self, dir: &str) -> bool { sync::is_catalog_settling(self, dir) }

    /// Trims non-default cached locations on a parked server down to [`MAX_PARKED_LOCATIONS`]
    /// most-recent slots per catalog while preserving the server-default (`""`) fallback, any
    /// directory in `keep_dirs`, and all in-flight (`Loading` / `Debouncing`) reads, then shrinks
    /// over-allocated map capacity. Returns the number of evicted slot entries.
    pub fn trim_parked(&mut self, keep_dirs: &[&str]) -> usize {
        let evicted = self.catalogs.iter_mut().fold(0usize, |acc, cat| acc.saturating_add(cat.trim_parked(keep_dirs)));
        if !self.missing_recovery.is_empty() {
            self.missing_recovery.clear();
            self.missing_recovery.shrink_to_fit();
        }
        if evicted > 0 {
            self.rev = self.rev.wrapping_add(1);
        }
        evicted
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DraftChoices {
    Loading,
    Ready,
    Unavailable,
}
