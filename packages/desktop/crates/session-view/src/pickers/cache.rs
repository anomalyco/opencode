//! Bounded per-server LRU cache and process-wide `Weak<V>` sharing of immutable pre-parsed picker
//! catalog slices keyed by globally unique `content_id`. Active [`super::PickerCatalog`] instances
//! hold `Arc` views directly so identical catalogs stay deduplicated across all simultaneously
//! connected servers with zero `Arc::unwrap_or_clone` copies. Switching directories swaps `Arc`
//! handles without JSON re-parsing and defers `Model::group` relabeling until
//! [`Pickers::sync_model_groups`].

use std::collections::hash_map::Entry as MapEntry;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use opencode_kit::model::{Model, ModelRef};
use rune::Tracked;
use serde_json::Value;

use super::shared::{
    ParsedAgents, ParsedModels, ParsedProviders, Shrinkable, agents_bytes, empty_agents_arc,
    empty_models_arc, empty_providers_arc, model_ref_bytes, providers_bytes,
};
use super::parse_stream::{
    parse_agents_str, parse_agents_value, parse_config_str, parse_config_value,
    parse_models_stream, parse_models_value, parse_providers_str, parse_providers_value,
};
use super::{PickerCatalog, Pickers, intern_model_groups, wall_ms};

/// Inactive per-server LRU slots per list (active + 2 inactive = 3 distinct catalogs per server
/// before a miss falls back to the cross-server shared table or compact JSON reparsing).
const KEPT: usize = 2;

struct GlobalShared<K, V>(Mutex<HashMap<K, Weak<V>>>);

impl<K: Copy + Eq + Hash, V: Shrinkable> GlobalShared<K, V> {
    fn new() -> Self {
        Self(Mutex::new(HashMap::new()))
    }

    fn get(&self, key: K) -> Option<Arc<V>> {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match map.entry(key) {
            MapEntry::Occupied(entry) => match entry.get().upgrade() {
                Some(hit) => Some(hit),
                None => {
                    entry.remove();
                    None
                }
            },
            MapEntry::Vacant(_) => None,
        }
    }

    fn intern(&self, key: K, mut value: V) -> Arc<V> {
        {
            let map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(hit) = map.get(&key).and_then(Weak::upgrade) {
                drop(map);
                drop(value);
                return hit;
            }
        }
        value.shrink();
        self.intern_arc(key, Arc::new(value))
    }

    fn intern_arc(&self, key: K, arc: Arc<V>) -> Arc<V> {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hit) = map.get(&key).and_then(Weak::upgrade) {
            drop(map);
            drop(arc);
            return hit;
        }
        map.retain(|_, w| w.strong_count() > 0);
        map.insert(key, Arc::downgrade(&arc));
        arc
    }
}

impl GlobalShared<(u64, u64), ParsedModels> {
    fn get_any_models(&self, models_cid: u64) -> Option<Arc<ParsedModels>> {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut hit = None;
        map.retain(|&(m_cid, _), w| match w.upgrade() {
            Some(arc) => {
                if m_cid == models_cid && hit.is_none() {
                    hit = Some(arc);
                }
                true
            }
            None => false,
        });
        hit
    }
}

static GLOBAL_PROVIDERS: OnceLock<GlobalShared<u64, ParsedProviders>> = OnceLock::new();
static GLOBAL_MODELS: OnceLock<GlobalShared<(u64, u64), ParsedModels>> = OnceLock::new();
static GLOBAL_AGENTS: OnceLock<GlobalShared<u64, ParsedAgents>> = OnceLock::new();

fn global_providers() -> &'static GlobalShared<u64, ParsedProviders> {
    GLOBAL_PROVIDERS.get_or_init(GlobalShared::new)
}

fn global_models() -> &'static GlobalShared<(u64, u64), ParsedModels> {
    GLOBAL_MODELS.get_or_init(GlobalShared::new)
}

fn global_agents() -> &'static GlobalShared<u64, ParsedAgents> {
    GLOBAL_AGENTS.get_or_init(GlobalShared::new)
}

struct Entry<K, V> {
    key: K,
    value: V,
    last_used: u64,
}

struct ParsedLru<K, V> {
    tick: u64,
    entries: Vec<Entry<K, V>>,
}

impl<K, V> Default for ParsedLru<K, V> {
    fn default() -> Self {
        Self { tick: 0, entries: Vec::new() }
    }
}

impl<K, V> ParsedLru<K, V> {
    fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.entries.capacity() == 0
    }

    fn clear_and_shrink(&mut self) -> bool {
        if self.is_empty() {
            return false;
        }
        self.entries.clear();
        self.entries.shrink_to_fit();
        true
    }
}

impl<K: Copy + Eq, V> ParsedLru<K, V> {
    fn contains(&self, key: K) -> bool {
        self.entries.iter().any(|e| e.key == key)
    }

    fn take(&mut self, key: K) -> Option<V> {
        let idx = self.entries.iter().position(|e| e.key == key)?;
        Some(self.entries.swap_remove(idx).value)
    }

    fn insert(&mut self, key: K, value: V) {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if let Some(slot) = self.entries.iter_mut().find(|e| e.key == key) {
            slot.value = value;
            slot.last_used = tick;
            return;
        }
        let entry = Entry { key, value, last_used: tick };
        if self.entries.len() >= KEPT {
            let victim = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map_or(0, |(i, _)| i);
            self.entries[victim] = entry;
        } else {
            self.entries.push(entry);
        }
    }
}

impl<V> ParsedLru<(u64, u64), V> {
    fn contains_models(&self, models_cid: u64) -> bool {
        self.entries.iter().any(|e| e.key.0 == models_cid)
    }

    fn take_models(&mut self, models_cid: u64, providers_cid: u64) -> Option<V> {
        let exact = self.entries.iter().position(|e| e.key == (models_cid, providers_cid));
        let idx = exact.or_else(|| self.entries.iter().position(|e| e.key.0 == models_cid))?;
        Some(self.entries.swap_remove(idx).value)
    }
}

fn cache_models_entry(cid: u64, mut parsed: ParsedModels) -> Arc<ParsedModels> {
    // Never publish models labeled against uncached (`providers_cid == 0`) provider names into the
    // cross-server table, so another server also at `active_providers == 0` cannot inherit them.
    if parsed.providers_cid != 0 {
        global_models().intern((cid, parsed.providers_cid), parsed)
    } else {
        parsed.shrink();
        Arc::new(parsed)
    }
}

/// Per-server LRU cache of parsed catalog slices stored alongside [`super::PickerCatalog`].
/// `active_* == 0` denotes uncached state (initial empty, saved boot catalog, fixture, or story).
#[derive(Default)]
pub(crate) struct ParsedCache {
    pub(crate) active_providers: u64,
    pub(crate) active_config: u64,
    pub(crate) active_models: u64,
    pub(crate) active_models_providers: u64,
    pub(crate) active_agents: u64,
    providers: ParsedLru<u64, Arc<ParsedProviders>>,
    config: ParsedLru<u64, Option<ModelRef>>,
    models: ParsedLru<(u64, u64), Arc<ParsedModels>>,
    agents: ParsedLru<u64, Arc<ParsedAgents>>,
}

impl PickerCatalog {
    pub(super) fn set_providers_arc(&mut self, arc: Arc<ParsedProviders>) {
        self.provider_order.0 = Arc::clone(&arc);
        self.provider_integrations.0 = Arc::clone(&arc);
        self.providers.0 = arc;
    }

    pub(super) fn take_providers_arc(&mut self) -> Arc<ParsedProviders> {
        let empty = empty_providers_arc();
        self.provider_order.0 = Arc::clone(&empty);
        self.provider_integrations.0 = Arc::clone(&empty);
        std::mem::replace(&mut self.providers.0, empty)
    }

    pub(super) fn set_models_arc(&mut self, arc: Arc<ParsedModels>) {
        self.limits.0 = Arc::clone(&arc);
        self.input_costs.0 = Arc::clone(&arc);
        self.paid.0 = Arc::clone(&arc);
        self.models.0 = arc;
    }

    pub(super) fn take_models_arc(&mut self) -> Arc<ParsedModels> {
        let empty = empty_models_arc();
        self.limits.0 = Arc::clone(&empty);
        self.input_costs.0 = Arc::clone(&empty);
        self.paid.0 = Arc::clone(&empty);
        std::mem::replace(&mut self.models.0, empty)
    }

    pub(super) fn set_agents_arc(&mut self, arc: Arc<ParsedAgents>) {
        self.agent_models.0 = Arc::clone(&arc);
        self.agents.0 = arc;
    }

    pub(super) fn take_agents_arc(&mut self) -> Arc<ParsedAgents> {
        let empty = empty_agents_arc();
        self.agent_models.0 = Arc::clone(&empty);
        std::mem::replace(&mut self.agents.0, empty)
    }

    /// Replaces the active model list with an uncached slice (used by preview scenes and stories).
    pub fn set_models(&mut self, models: Vec<Model>) {
        self.set_models_arc(Arc::new(ParsedModels::from_models(models, self.cache.active_providers)));
        self.cache.active_models = 0;
        self.cache.active_models_providers = self.cache.active_providers;
    }

    /// Mutates the active model list copy-on-write and marks it uncached (used by preview scenes).
    pub fn mutate_models(&mut self, f: impl FnOnce(&mut Vec<Model>)) {
        let mut arc = self.take_models_arc();
        Arc::make_mut(&mut arc).mutate_models(f);
        self.set_models_arc(arc);
        self.cache.active_models = 0;
        self.cache.active_models_providers = 0;
    }

    /// Replaces the active connected provider id order copy-on-write (used by preview scenes).
    pub fn set_provider_order(&mut self, order: Vec<String>) {
        let mut arc = self.take_providers_arc();
        Arc::make_mut(&mut arc).provider_order = order.into_boxed_slice();
        self.set_providers_arc(arc);
        self.cache.active_providers = 0;
    }

    /// Whether this catalog retains any inactive per-server LRU entries or spare capacity.
    pub fn has_inactive_lru(&self) -> bool {
        !self.cache.providers.is_empty()
            || !self.cache.config.is_empty()
            || !self.cache.models.is_empty()
            || !self.cache.agents.is_empty()
    }

    /// Clears inactive per-server parsed picker LRU slots and shrinks their backing vectors,
    /// leaving the active `providers`/`configured`/`models`/`agents` `Arc` views untouched.
    pub fn clear_inactive_lru(&mut self) -> bool {
        let mut cleared = false;
        cleared |= self.cache.providers.clear_and_shrink();
        cleared |= self.cache.config.clear_and_shrink();
        cleared |= self.cache.models.clear_and_shrink();
        cleared |= self.cache.agents.clear_and_shrink();
        cleared
    }

    /// Approximate heap bytes owned by this server's active picker catalog and cached LRU slices,
    /// deduplicating shared `Arc` slices (and interned `group`/`variants` handles) across servers
    /// via `seen_ptrs`.
    pub fn estimated_bytes(&self, seen_ptrs: &mut HashSet<usize>) -> usize {
        let mut total = self.configured.as_ref().map_or(0, model_ref_bytes);
        for arc in std::iter::once(&self.providers.0).chain(self.cache.providers.entries.iter().map(|e| &e.value)) {
            if seen_ptrs.insert(Arc::as_ptr(arc).addr()) {
                total = total.saturating_add(providers_bytes(arc));
            }
        }
        for arc in std::iter::once(&self.models.0).chain(self.cache.models.entries.iter().map(|e| &e.value)) {
            if seen_ptrs.insert(Arc::as_ptr(arc).addr()) {
                total = total.saturating_add(arc.heap_bytes(seen_ptrs));
            }
        }
        for arc in std::iter::once(&self.agents.0).chain(self.cache.agents.entries.iter().map(|e| &e.value)) {
            if seen_ptrs.insert(Arc::as_ptr(arc).addr()) {
                total = total.saturating_add(agents_bytes(arc));
            }
        }
        total
    }
}

impl Pickers {
    fn try_apply_simple_slice<V: Shrinkable>(
        &mut self,
        content_id: u64,
        global: &GlobalShared<u64, V>,
        read_local: impl FnOnce(&ParsedCache) -> (u64, bool),
        take_local: impl FnOnce(&mut ParsedCache) -> Option<Arc<V>>,
        install: impl FnOnce(&mut Self, u64, Arc<V>),
    ) -> bool {
        if content_id == 0 {
            return false;
        }
        let (active_cid, has_local) = read_local(&Tracked::untracked(&self.catalog).cache);
        if active_cid == content_id {
            return true;
        }
        let hit = if has_local { take_local(&mut self.catalog.cache) } else { global.get(content_id) };
        let Some(hit) = hit else { return false };
        install(self, content_id, hit);
        true
    }

    /// Installs `/api/provider` identified by `content_id` if already cached in this server's
    /// 2-slot LRU or the process-wide shared table, without touching `Tracked<PickerCatalog>` on
    /// miss. Non-zero `content_id` values **must be process-wide unique** across all servers.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn try_apply_cached_providers(&mut self, content_id: u64) -> bool {
        self.try_apply_simple_slice(
            content_id,
            global_providers(),
            |c| (c.active_providers, c.providers.contains(content_id)),
            |c| c.providers.take(content_id),
            Self::install_providers_arc,
        )
    }

    /// Installs `/api/provider` identified by `content_id`, sharing one `Arc` across all servers.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn apply_cached_providers(&mut self, content_id: u64, providers: &Value) {
        if content_id == 0 {
            self.load_providers(providers);
            return;
        }
        if self.try_apply_cached_providers(content_id) {
            return;
        }
        let (providers, provider_order, provider_integrations) = parse_providers_value(providers);
        let arc = global_providers().intern(content_id, ParsedProviders { providers, provider_order, provider_integrations });
        self.install_providers_arc(content_id, arc);
    }

    /// Streams `/api/provider` JSON identified by `content_id` directly from `&str` on cache miss,
    /// sharing one `Arc` across all servers without building a `serde_json::Value` DOM.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn apply_cached_providers_str(&mut self, content_id: u64, raw: &str) {
        if content_id == 0 {
            self.load_providers_str(raw);
            return;
        }
        if self.try_apply_cached_providers(content_id) {
            return;
        }
        let (providers, provider_order, provider_integrations) = parse_providers_str(raw);
        let arc = global_providers().intern(content_id, ParsedProviders { providers, provider_order, provider_integrations });
        self.install_providers_arc(content_id, arc);
    }

    fn install_providers_arc(&mut self, content_id: u64, next: Arc<ParsedProviders>) {
        let cat = &mut *self.catalog;
        let prev_cid = std::mem::replace(&mut cat.cache.active_providers, content_id);
        let prev = cat.take_providers_arc();
        if prev_cid != 0 {
            cat.cache.providers.insert(prev_cid, global_providers().intern_arc(prev_cid, prev));
        }
        cat.set_providers_arc(next);
    }

    /// Installs `/api/config` identified by `content_id` if already cached in this server's
    /// 2-slot LRU, without touching `Tracked<PickerCatalog>` on miss or when already active.
    /// Non-zero `content_id` values **must be process-wide unique** across all servers.
    pub fn try_apply_cached_config(&mut self, content_id: u64) -> bool {
        if content_id == 0 {
            return false;
        }
        let (active_cid, has_local) = {
            let c = &Tracked::untracked(&self.catalog).cache;
            (c.active_config, c.config.contains(content_id))
        };
        if active_cid == content_id {
            return true;
        }
        if !has_local {
            return false;
        }
        let Some(next) = self.catalog.cache.config.take(content_id) else {
            return false;
        };
        self.install_config(content_id, next);
        true
    }

    fn install_config(&mut self, content_id: u64, next: Option<ModelRef>) {
        let cat = &mut *self.catalog;
        let prev_cid = std::mem::replace(&mut cat.cache.active_config, content_id);
        let prev = std::mem::replace(&mut cat.configured, next);
        if prev_cid != 0 {
            cat.cache.config.insert(prev_cid, prev);
        }
    }

    /// Installs `/api/config` identified by `content_id`, swapping from the 2-slot LRU on hit.
    /// Non-zero `content_id` values **must be process-wide unique** across all servers.
    pub fn apply_cached_config(&mut self, content_id: u64, config: &Value) {
        if content_id == 0 {
            self.load_config(config);
            return;
        }
        if self.try_apply_cached_config(content_id) {
            return;
        }
        self.install_config(content_id, parse_config_value(config));
    }

    /// Streams `/api/config` JSON identified by `content_id` directly from `&str` on cache miss,
    /// swapping from the 2-slot LRU on hit without building a `serde_json::Value` DOM.
    /// Non-zero `content_id` values **must be process-wide unique** across all servers.
    pub fn apply_cached_config_str(&mut self, content_id: u64, raw: &str) {
        if content_id == 0 {
            self.load_config_str(raw);
            return;
        }
        if self.try_apply_cached_config(content_id) {
            return;
        }
        self.install_config(content_id, parse_config_str(raw));
    }

    /// Installs `/api/model` identified by `content_id` if already cached in this server's 2-slot
    /// LRU or the process-wide shared table, without touching `Tracked<PickerCatalog>` on miss.
    /// Non-zero `content_id` values **must be process-wide unique** across all servers.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn try_apply_cached_models(&mut self, content_id: u64) -> bool {
        if content_id == 0 {
            return false;
        }
        let (has_local, active_providers) = {
            let cat = Tracked::untracked(&self.catalog);
            if cat.cache.active_models == content_id {
                return true;
            }
            (cat.cache.models.contains_models(content_id), cat.cache.active_providers)
        };
        let hit = if has_local {
            self.catalog.cache.models.take_models(content_id, active_providers)
        } else if active_providers != 0 {
            global_models()
                .get((content_id, active_providers))
                .or_else(|| global_models().get_any_models(content_id))
        } else {
            global_models().get_any_models(content_id)
        };
        let Some(hit) = hit else { return false };
        self.install_models_arc(content_id, hit);
        true
    }

    /// Installs `/api/model` identified by `content_id`, sharing one `Arc` across all servers.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn apply_cached_models(&mut self, content_id: u64, models: &Value) {
        if content_id == 0 {
            self.load_models(models);
            return;
        }
        if self.try_apply_cached_models(content_id) {
            return;
        }
        let parsed = {
            let cat = Tracked::untracked(&self.catalog);
            parse_models_value(models, &cat.providers, wall_ms(), cat.cache.active_providers)
        };
        let arc = cache_models_entry(content_id, parsed);
        self.install_models_arc(content_id, arc);
    }

    /// Streams `/api/model` JSON identified by `content_id` directly from `&str` on cache miss,
    /// sharing one `Arc` across all servers without building a `serde_json::Value` DOM.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn apply_cached_models_str(&mut self, content_id: u64, raw: &str) {
        if content_id == 0 {
            self.load_models_str(raw);
            return;
        }
        if self.try_apply_cached_models(content_id) {
            return;
        }
        let parsed = {
            let cat = Tracked::untracked(&self.catalog);
            parse_models_stream(raw, &cat.providers, wall_ms(), cat.cache.active_providers)
        };
        let arc = cache_models_entry(content_id, parsed);
        self.install_models_arc(content_id, arc);
    }

    fn install_models_arc(&mut self, content_id: u64, next: Arc<ParsedModels>) {
        let cat = &mut *self.catalog;
        let prev_cid = cat.cache.active_models;
        let prev_p_cid = cat.cache.active_models_providers;
        let next_p_cid = next.providers_cid;
        let prev = cat.take_models_arc();
        if prev_cid != 0 {
            let shared = if prev_p_cid != 0 {
                global_models().intern_arc((prev_cid, prev_p_cid), prev)
            } else {
                prev
            };
            cat.cache.models.insert((prev_cid, prev_p_cid), shared);
        }
        cat.set_models_arc(next);
        cat.models_loaded = true;
        cat.cache.active_models = content_id;
        cat.cache.active_models_providers = next_p_cid;
    }

    /// Installs `/api/agent` identified by `content_id` if already cached in this server's 2-slot
    /// LRU or the process-wide shared table, without touching `Tracked<PickerCatalog>` on miss.
    /// Non-zero `content_id` values **must be process-wide unique** across all servers.
    pub fn try_apply_cached_agents(&mut self, content_id: u64) -> bool {
        self.try_apply_simple_slice(
            content_id,
            global_agents(),
            |c| (c.active_agents, c.agents.contains(content_id)),
            |c| c.agents.take(content_id),
            Self::install_agents_arc,
        )
    }

    /// Installs `/api/agent` identified by `content_id`, sharing one `Arc` across all servers.
    pub fn apply_cached_agents(&mut self, content_id: u64, agents: &Value) {
        if content_id == 0 {
            self.load_agents(agents);
            return;
        }
        if self.try_apply_cached_agents(content_id) {
            return;
        }
        let (agents, agent_models) = parse_agents_value(agents);
        let arc = global_agents().intern(content_id, ParsedAgents { agents, agent_models });
        self.install_agents_arc(content_id, arc);
    }

    /// Streams `/api/agent` JSON identified by `content_id` directly from `&str` on cache miss,
    /// sharing one `Arc` across all servers without building a `serde_json::Value` DOM.
    pub fn apply_cached_agents_str(&mut self, content_id: u64, raw: &str) {
        if content_id == 0 {
            self.load_agents_str(raw);
            return;
        }
        if self.try_apply_cached_agents(content_id) {
            return;
        }
        let (agents, agent_models) = parse_agents_str(raw);
        let arc = global_agents().intern(content_id, ParsedAgents { agents, agent_models });
        self.install_agents_arc(content_id, arc);
    }

    fn install_agents_arc(&mut self, content_id: u64, next: Arc<ParsedAgents>) {
        let cat = &mut *self.catalog;
        let prev_cid = std::mem::replace(&mut cat.cache.active_agents, content_id);
        let prev = cat.take_agents_arc();
        if prev_cid != 0 {
            cat.cache.agents.insert(prev_cid, global_agents().intern_arc(prev_cid, prev));
        }
        cat.set_agents_arc(next);
    }

    /// Relabels `catalog.models[*].group` from `catalog.providers` once when the active models
    /// slice was parsed against a different (or uncached `0`) provider list. Reuses any already
    /// relabeled shared `Arc` for `(active_models, active_providers)` before cloning on write.
    /// Does not touch `Tracked<PickerCatalog>` when already synchronized.
    pub fn sync_model_groups(&mut self) {
        let (needs_sync, models_cid, providers_cid) = {
            let cat = Tracked::untracked(&self.catalog);
            let sync = !cat.models.is_empty()
                && (cat.cache.active_models_providers != cat.cache.active_providers
                    || (cat.cache.active_models_providers == 0 && !cat.providers.is_empty()))
                && (cat.cache.active_models != 0 || !cat.providers.is_empty());
            (sync, cat.cache.active_models, cat.cache.active_providers)
        };
        if !needs_sync {
            return;
        }
        if models_cid != 0
            && providers_cid != 0
            && let Some(hit) = self
                .catalog
                .cache
                .models
                .take((models_cid, providers_cid))
                .or_else(|| global_models().get((models_cid, providers_cid)))
        {
            let cat = &mut *self.catalog;
            cat.set_models_arc(hit);
            cat.cache.active_models_providers = providers_cid;
            return;
        }
        let cat = &mut *self.catalog;
        let mut arc = cat.take_models_arc();
        let inner = Arc::make_mut(&mut arc);
        intern_model_groups(&mut inner.models, &cat.providers);
        inner.providers_cid = providers_cid;
        let next = if models_cid != 0 && providers_cid != 0 {
            global_models().intern_arc((models_cid, providers_cid), arc)
        } else {
            arc
        };
        cat.set_models_arc(next);
        cat.cache.active_models_providers = providers_cid;
    }
}
