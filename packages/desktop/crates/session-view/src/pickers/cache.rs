//! Bounded per-server LRU cache of pre-parsed picker catalog slices keyed by globally unique
//! `content_id`, backed by process-wide `Weak<V>` tables so identical inactive catalogs share one
//! `Arc` across all connected servers. Switching between directories swaps the active
//! [`super::PickerCatalog`] fields with zero JSON re-parsing (and zero cloning when refcount is 1)
//! and defers `Model::group` relabeling until [`Pickers::sync_model_groups`].

use std::collections::hash_map::Entry as MapEntry;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use opencode_kit::model::{Model, ModelRef};
use rune::Tracked;
use serde_json::Value;

use super::{
    Pickers, accumulate_limits, parse_agents_parts, parse_config_value, parse_model_list,
    parse_providers_parts, wall_ms,
};

/// Inactive per-server LRU slots per list (active + 2 inactive = 3 distinct catalogs per server
/// before a miss falls back to the cross-server shared table or compact JSON reparsing).
const KEPT: usize = 2;

trait Shrinkable {
    fn shrink(&mut self);
}

struct GlobalShared<V>(Mutex<HashMap<u64, Weak<V>>>);

impl<V: Shrinkable> GlobalShared<V> {
    fn new() -> Self {
        Self(Mutex::new(HashMap::new()))
    }

    fn get(&self, cid: u64) -> Option<Arc<V>> {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match map.entry(cid) {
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

    fn intern(&self, cid: u64, mut value: V) -> Arc<V> {
        {
            let map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(hit) = map.get(&cid).and_then(Weak::upgrade) {
                drop(map);
                drop(value);
                return hit;
            }
        }
        value.shrink();
        let arc = Arc::new(value);
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hit) = map.get(&cid).and_then(Weak::upgrade) {
            drop(map);
            drop(arc);
            return hit;
        }
        map.retain(|_, w| w.strong_count() > 0);
        map.insert(cid, Arc::downgrade(&arc));
        arc
    }
}

static GLOBAL_PROVIDERS: OnceLock<GlobalShared<ParsedProviders>> = OnceLock::new();
static GLOBAL_MODELS: OnceLock<GlobalShared<ParsedModels>> = OnceLock::new();
static GLOBAL_AGENTS: OnceLock<GlobalShared<ParsedAgents>> = OnceLock::new();

fn global_providers() -> &'static GlobalShared<ParsedProviders> {
    GLOBAL_PROVIDERS.get_or_init(GlobalShared::new)
}

fn global_models() -> &'static GlobalShared<ParsedModels> {
    GLOBAL_MODELS.get_or_init(GlobalShared::new)
}

fn global_agents() -> &'static GlobalShared<ParsedAgents> {
    GLOBAL_AGENTS.get_or_init(GlobalShared::new)
}

struct Entry<V> {
    cid: u64,
    value: V,
    last_used: u64,
}

struct ParsedLru<V> {
    tick: u64,
    entries: Vec<Entry<V>>,
}

impl<V> Default for ParsedLru<V> {
    fn default() -> Self {
        Self { tick: 0, entries: Vec::new() }
    }
}

impl<V> ParsedLru<V> {
    fn contains(&self, cid: u64) -> bool {
        self.entries.iter().any(|e| e.cid == cid)
    }

    fn take(&mut self, cid: u64) -> Option<V> {
        let idx = self.entries.iter().position(|e| e.cid == cid)?;
        Some(self.entries.swap_remove(idx).value)
    }

    fn insert(&mut self, cid: u64, value: V) {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        if let Some(slot) = self.entries.iter_mut().find(|e| e.cid == cid) {
            slot.value = value;
            slot.last_used = tick;
            return;
        }
        let entry = Entry { cid, value, last_used: tick };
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

#[derive(Clone)]
struct ParsedProviders {
    providers: HashMap<String, String>,
    provider_order: Vec<String>,
    provider_integrations: HashMap<String, String>,
}

impl Shrinkable for ParsedProviders {
    fn shrink(&mut self) {
        self.providers.shrink_to_fit();
        self.provider_order.shrink_to_fit();
        self.provider_integrations.shrink_to_fit();
    }
}

#[derive(Clone)]
struct ParsedModels {
    models: Vec<Model>,
    limits: HashMap<String, u64>,
    input_costs: HashMap<String, f64>,
    paid: HashSet<String>,
    /// `content_id` of `Providers` whose names are currently baked into `models[*].group`.
    providers_cid: u64,
}

impl Shrinkable for ParsedModels {
    fn shrink(&mut self) {
        self.models.shrink_to_fit();
        self.limits.shrink_to_fit();
        self.input_costs.shrink_to_fit();
        self.paid.shrink_to_fit();
    }
}

#[derive(Clone)]
struct ParsedAgents {
    agents: Vec<String>,
    agent_models: HashMap<String, ModelRef>,
    has_custom_agent: bool,
}

impl Shrinkable for ParsedAgents {
    fn shrink(&mut self) {
        self.agents.shrink_to_fit();
        self.agent_models.shrink_to_fit();
    }
}

fn cache_models_entry(prev_cid: u64, mut prev: ParsedModels) -> Arc<ParsedModels> {
    // Never publish models labeled against uncached (`providers_cid == 0`) provider names into the
    // cross-server table, so another server also at `active_providers == 0` cannot inherit them.
    if prev.providers_cid != 0 {
        global_models().intern(prev_cid, prev)
    } else {
        prev.shrink();
        Arc::new(prev)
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
    providers: ParsedLru<Arc<ParsedProviders>>,
    config: ParsedLru<Option<ModelRef>>,
    models: ParsedLru<Arc<ParsedModels>>,
    agents: ParsedLru<Arc<ParsedAgents>>,
}

impl Pickers {
    /// Installs `/api/provider` identified by `content_id` if already cached in this server's
    /// 2-slot LRU or the process-wide shared table, without touching `Tracked<PickerCatalog>` on
    /// miss. Non-zero `content_id` values **must be process-wide unique** across all servers.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn try_apply_cached_providers(&mut self, content_id: u64) -> bool {
        if content_id == 0 {
            return false;
        }
        let has_local = {
            let cat = Tracked::untracked(&self.catalog);
            if cat.cache.active_providers == content_id {
                return true;
            }
            cat.cache.providers.contains(content_id)
        };
        let hit = if has_local {
            self.catalog.cache.providers.take(content_id)
        } else {
            global_providers().get(content_id)
        };
        let Some(hit) = hit else { return false };
        self.install_providers(content_id, Arc::unwrap_or_clone(hit));
        true
    }

    /// Installs `/api/provider` identified by `content_id`, swapping from the 2-slot per-server
    /// LRU or process-wide shared cache on hit. Non-zero `content_id` values **must be
    /// process-wide unique** across all servers.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn apply_cached_providers(&mut self, content_id: u64, providers: &Value) {
        if content_id == 0 {
            self.load_providers(providers);
            return;
        }
        if self.try_apply_cached_providers(content_id) {
            return;
        }
        let (providers, provider_order, provider_integrations) = parse_providers_parts(providers);
        self.install_providers(content_id, ParsedProviders { providers, provider_order, provider_integrations });
    }

    fn install_providers(&mut self, content_id: u64, next: ParsedProviders) {
        let cat = &mut *self.catalog;
        let prev_cid = cat.cache.active_providers;
        let prev = ParsedProviders {
            providers: std::mem::replace(&mut cat.providers, next.providers),
            provider_order: std::mem::replace(&mut cat.provider_order, next.provider_order),
            provider_integrations: std::mem::replace(&mut cat.provider_integrations, next.provider_integrations),
        };
        if prev_cid != 0 {
            cat.cache.providers.insert(prev_cid, global_providers().intern(prev_cid, prev));
        }
        cat.cache.active_providers = content_id;
    }

    /// Installs `/api/config` identified by `content_id`, swapping from the 2-slot LRU on hit.
    /// Non-zero `content_id` values **must be process-wide unique** across all servers.
    pub fn apply_cached_config(&mut self, content_id: u64, config: &Value) {
        if content_id == 0 {
            self.load_config(config);
            return;
        }
        if Tracked::untracked(&self.catalog).cache.active_config == content_id {
            return;
        }
        let cat = &mut *self.catalog;
        let prev_cid = cat.cache.active_config;
        let next = cat.cache.config.take(content_id).unwrap_or_else(|| parse_config_value(config));
        let prev = std::mem::replace(&mut cat.configured, next);
        if prev_cid != 0 {
            cat.cache.config.insert(prev_cid, prev);
        }
        cat.cache.active_config = content_id;
    }

    /// Installs `/api/model` identified by `content_id` if already cached in this server's 2-slot
    /// LRU or the process-wide shared table, without touching `Tracked<PickerCatalog>` on miss.
    /// Non-zero `content_id` values **must be process-wide unique** across all servers.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn try_apply_cached_models(&mut self, content_id: u64) -> bool {
        if content_id == 0 {
            return false;
        }
        let has_local = {
            let cat = Tracked::untracked(&self.catalog);
            if cat.cache.active_models == content_id {
                return true;
            }
            cat.cache.models.contains(content_id)
        };
        let hit = if has_local {
            self.catalog.cache.models.take(content_id)
        } else {
            global_models().get(content_id)
        };
        let Some(hit) = hit else { return false };
        self.install_models(content_id, Arc::unwrap_or_clone(hit));
        true
    }

    /// Installs `/api/model` identified by `content_id`, swapping from the 2-slot per-server LRU
    /// or process-wide shared cache on hit. Non-zero `content_id` values **must be process-wide
    /// unique** across all servers.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn apply_cached_models(&mut self, content_id: u64, models: &Value) {
        if content_id == 0 {
            self.load_models(models);
            return;
        }
        if self.try_apply_cached_models(content_id) {
            return;
        }
        let (parsed, providers_cid) = {
            let cat = Tracked::untracked(&self.catalog);
            (parse_model_list(models, &cat.providers, wall_ms()), cat.cache.active_providers)
        };
        let mut limits = HashMap::new();
        let mut input_costs = HashMap::new();
        let mut paid = HashSet::new();
        accumulate_limits(models, &mut limits, &mut input_costs, &mut paid);
        self.install_models(content_id, ParsedModels { models: parsed, limits, input_costs, paid, providers_cid });
    }

    fn install_models(&mut self, content_id: u64, next: ParsedModels) {
        let cat = &mut *self.catalog;
        let prev_cid = cat.cache.active_models;
        let prev_p_cid = cat.cache.active_models_providers;
        let next_p_cid = next.providers_cid;
        let prev = ParsedModels {
            models: std::mem::replace(&mut cat.models, next.models),
            limits: std::mem::replace(&mut cat.limits, next.limits),
            input_costs: std::mem::replace(&mut cat.input_costs, next.input_costs),
            paid: std::mem::replace(&mut cat.paid, next.paid),
            providers_cid: prev_p_cid,
        };
        if prev_cid != 0 {
            cat.cache.models.insert(prev_cid, cache_models_entry(prev_cid, prev));
        }
        cat.cache.active_models = content_id;
        cat.cache.active_models_providers = next_p_cid;
    }

    /// Installs `/api/agent` identified by `content_id` if already cached in this server's 2-slot
    /// LRU or the process-wide shared table, without touching `Tracked<PickerCatalog>` on miss.
    /// Non-zero `content_id` values **must be process-wide unique** across all servers.
    pub fn try_apply_cached_agents(&mut self, content_id: u64) -> bool {
        if content_id == 0 {
            return false;
        }
        let has_local = {
            let cat = Tracked::untracked(&self.catalog);
            if cat.cache.active_agents == content_id {
                return true;
            }
            cat.cache.agents.contains(content_id)
        };
        let hit = if has_local {
            self.catalog.cache.agents.take(content_id)
        } else {
            global_agents().get(content_id)
        };
        let Some(hit) = hit else { return false };
        self.install_agents(content_id, Arc::unwrap_or_clone(hit));
        true
    }

    /// Installs `/api/agent` identified by `content_id`, swapping from the 2-slot per-server LRU
    /// or process-wide shared cache on hit. Non-zero `content_id` values **must be process-wide
    /// unique** across all servers.
    pub fn apply_cached_agents(&mut self, content_id: u64, agents: &Value) {
        if content_id == 0 {
            self.load_agents(agents);
            return;
        }
        if self.try_apply_cached_agents(content_id) {
            return;
        }
        let (agents, agent_models, has_custom_agent) = parse_agents_parts(agents);
        self.install_agents(content_id, ParsedAgents { agents, agent_models, has_custom_agent });
    }

    fn install_agents(&mut self, content_id: u64, next: ParsedAgents) {
        let cat = &mut *self.catalog;
        let prev_cid = cat.cache.active_agents;
        let prev = ParsedAgents {
            agents: std::mem::replace(&mut cat.agents, next.agents),
            agent_models: std::mem::replace(&mut cat.agent_models, next.agent_models),
            has_custom_agent: std::mem::replace(&mut cat.has_custom_agent, next.has_custom_agent),
        };
        if prev_cid != 0 {
            cat.cache.agents.insert(prev_cid, global_agents().intern(prev_cid, prev));
        }
        cat.cache.active_agents = content_id;
    }

    /// Relabels `catalog.models[*].group` from `catalog.providers` once when the active models
    /// slice was parsed against a different (or uncached `0`) provider list. Does not touch
    /// `Tracked<PickerCatalog>` when already synchronized.
    pub fn sync_model_groups(&mut self) {
        let needs_sync = {
            let cat = Tracked::untracked(&self.catalog);
            !cat.models.is_empty()
                && (cat.cache.active_models_providers != cat.cache.active_providers
                    || (cat.cache.active_models_providers == 0 && !cat.providers.is_empty()))
                && (cat.cache.active_models != 0 || !cat.providers.is_empty())
        };
        if !needs_sync {
            return;
        }
        let cat = &mut *self.catalog;
        for m in &mut cat.models {
            m.group = cat.providers.get(&m.provider).cloned().unwrap_or_else(|| m.provider.clone());
        }
        cat.cache.active_models_providers = cat.cache.active_providers;
    }
}

fn model_heap_bytes(m: &Model) -> usize {
    m.key
        .capacity()
        .saturating_add(m.id.capacity())
        .saturating_add(m.provider.capacity())
        .saturating_add(m.group.capacity())
        .saturating_add(m.name.capacity())
        .saturating_add(m.variants.capacity().saturating_mul(std::mem::size_of::<String>()))
        .saturating_add(m.variants.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
        .saturating_add(m.inputs.capacity().saturating_mul(std::mem::size_of::<String>()))
        .saturating_add(m.inputs.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
}

fn str_map_bytes(map: &HashMap<String, String>) -> usize {
    map.iter().fold(
        map.capacity().saturating_mul(std::mem::size_of::<(String, String)>()),
        |a, (k, v)| a.saturating_add(k.capacity()).saturating_add(v.capacity()),
    )
}

fn model_ref_bytes(r: &ModelRef) -> usize {
    r.id.capacity().saturating_add(r.provider.capacity()).saturating_add(r.variant.capacity())
}

fn providers_bytes(p: &ParsedProviders) -> usize {
    str_map_bytes(&p.providers)
        .saturating_add(p.provider_order.capacity().saturating_mul(std::mem::size_of::<String>()))
        .saturating_add(p.provider_order.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
        .saturating_add(str_map_bytes(&p.provider_integrations))
}

fn models_bytes(m: &ParsedModels) -> usize {
    m.models
        .iter()
        .fold(m.models.capacity().saturating_mul(std::mem::size_of::<Model>()), |a, x| {
            a.saturating_add(model_heap_bytes(x))
        })
        .saturating_add(m.limits.capacity().saturating_mul(std::mem::size_of::<(String, u64)>()))
        .saturating_add(m.limits.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())))
        .saturating_add(m.input_costs.capacity().saturating_mul(std::mem::size_of::<(String, f64)>()))
        .saturating_add(m.input_costs.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())))
        .saturating_add(m.paid.capacity().saturating_mul(std::mem::size_of::<String>()))
        .saturating_add(m.paid.iter().fold(0usize, |a, k| a.saturating_add(k.capacity())))
}

fn agents_bytes(ag: &ParsedAgents) -> usize {
    ag.agents
        .iter()
        .fold(ag.agents.capacity().saturating_mul(std::mem::size_of::<String>()), |a, s| a.saturating_add(s.capacity()))
        .saturating_add(ag.agent_models.capacity().saturating_mul(std::mem::size_of::<(String, ModelRef)>()))
        .saturating_add(ag.agent_models.iter().fold(0usize, |a, (k, r)| a.saturating_add(k.capacity()).saturating_add(model_ref_bytes(r))))
}

impl super::PickerCatalog {
    /// Approximate heap bytes owned by this server's active picker catalog and cached LRU slices,
    /// deduplicating shared `Arc` entries across servers via `seen_ptrs`.
    pub fn estimated_bytes(&self, seen_ptrs: &mut HashSet<usize>) -> usize {
        let mut total = self
            .models
            .iter()
            .fold(self.models.capacity().saturating_mul(std::mem::size_of::<Model>()), |a, m| {
                a.saturating_add(model_heap_bytes(m))
            })
            .saturating_add(str_map_bytes(&self.providers))
            .saturating_add(self.provider_order.capacity().saturating_mul(std::mem::size_of::<String>()))
            .saturating_add(self.provider_order.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
            .saturating_add(str_map_bytes(&self.provider_integrations))
            .saturating_add(self.configured.as_ref().map_or(0, model_ref_bytes))
            .saturating_add(self.limits.capacity().saturating_mul(std::mem::size_of::<(String, u64)>()))
            .saturating_add(self.limits.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())))
            .saturating_add(self.input_costs.capacity().saturating_mul(std::mem::size_of::<(String, f64)>()))
            .saturating_add(self.input_costs.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())))
            .saturating_add(self.paid.capacity().saturating_mul(std::mem::size_of::<String>()))
            .saturating_add(self.paid.iter().fold(0usize, |a, k| a.saturating_add(k.capacity())))
            .saturating_add(self.agents.capacity().saturating_mul(std::mem::size_of::<String>()))
            .saturating_add(self.agents.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
            .saturating_add(self.agent_models.capacity().saturating_mul(std::mem::size_of::<(String, ModelRef)>()))
            .saturating_add(self.agent_models.iter().fold(0usize, |a, (k, r)| a.saturating_add(k.capacity()).saturating_add(model_ref_bytes(r))));
        for e in &self.cache.providers.entries {
            if seen_ptrs.insert(Arc::as_ptr(&e.value) as usize) {
                total = total.saturating_add(providers_bytes(&e.value));
            }
        }
        for e in &self.cache.models.entries {
            if seen_ptrs.insert(Arc::as_ptr(&e.value) as usize) {
                total = total.saturating_add(models_bytes(&e.value));
            }
        }
        for e in &self.cache.agents.entries {
            if seen_ptrs.insert(Arc::as_ptr(&e.value) as usize) {
                total = total.saturating_add(agents_bytes(&e.value));
            }
        }
        total
    }
}
