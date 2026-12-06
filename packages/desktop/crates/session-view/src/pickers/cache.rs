//! Bounded per-server LRU cache of pre-parsed picker catalog slices keyed by globally unique
//! `content_id`. Switching between directories with genuinely different catalogs swaps the active
//! [`PickerCatalog`] fields in O(1) via `std::mem::replace` with zero JSON re-parsing or cloning,
//! and defers `Model::group` relabeling until [`Pickers::sync_model_groups`].

use std::collections::{HashMap, HashSet};

use opencode_kit::model::{Model, ModelRef};
use rune::Tracked;
use serde_json::Value;

use super::{
    Pickers, accumulate_limits, parse_agents_parts, parse_config_value, parse_model_list,
    parse_providers_parts, wall_ms,
};

const KEPT: usize = 16;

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

struct ParsedProviders {
    providers: HashMap<String, String>,
    provider_order: Vec<String>,
    provider_integrations: HashMap<String, String>,
}

struct ParsedModels {
    models: Vec<Model>,
    limits: HashMap<String, u64>,
    input_costs: HashMap<String, f64>,
    paid: HashSet<String>,
    /// `content_id` of `Providers` whose names are currently baked into `models[*].group`.
    providers_cid: u64,
}

struct ParsedAgents {
    agents: Vec<String>,
    agent_models: HashMap<String, ModelRef>,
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
    providers: ParsedLru<ParsedProviders>,
    config: ParsedLru<Option<ModelRef>>,
    models: ParsedLru<ParsedModels>,
    agents: ParsedLru<ParsedAgents>,
}

impl Pickers {
    /// Installs `/api/provider` identified by `content_id`, swapping from the 16-slot LRU on hit.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn apply_cached_providers(&mut self, content_id: u64, providers: &Value) {
        if content_id == 0 {
            self.load_providers(providers);
            return;
        }
        if Tracked::untracked(&self.catalog).cache.active_providers == content_id {
            return;
        }
        let cat = &mut *self.catalog;
        let prev_cid = cat.cache.active_providers;
        let next = cat.cache.providers.take(content_id).unwrap_or_else(|| {
            let (providers, provider_order, provider_integrations) = parse_providers_parts(providers);
            ParsedProviders { providers, provider_order, provider_integrations }
        });
        let prev = ParsedProviders {
            providers: std::mem::replace(&mut cat.providers, next.providers),
            provider_order: std::mem::replace(&mut cat.provider_order, next.provider_order),
            provider_integrations: std::mem::replace(&mut cat.provider_integrations, next.provider_integrations),
        };
        if prev_cid != 0 {
            cat.cache.providers.insert(prev_cid, prev);
        }
        cat.cache.active_providers = content_id;
    }

    /// Installs `/api/config` identified by `content_id`, swapping from the 16-slot LRU on hit.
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

    /// Installs `/api/model` identified by `content_id`, swapping from the 16-slot LRU on hit.
    /// Caller must invoke [`Self::sync_model_groups`] after applying a batch of catalog lists.
    pub fn apply_cached_models(&mut self, content_id: u64, models: &Value) {
        if content_id == 0 {
            self.load_models(models);
            return;
        }
        if Tracked::untracked(&self.catalog).cache.active_models == content_id {
            return;
        }
        let cat = &mut *self.catalog;
        let prev_cid = cat.cache.active_models;
        let prev_p_cid = cat.cache.active_models_providers;
        let next = if let Some(hit) = cat.cache.models.take(content_id) {
            hit
        } else {
            let parsed = parse_model_list(models, &cat.providers, wall_ms());
            let mut limits = HashMap::new();
            let mut input_costs = HashMap::new();
            let mut paid = HashSet::new();
            accumulate_limits(models, &mut limits, &mut input_costs, &mut paid);
            ParsedModels {
                models: parsed,
                limits,
                input_costs,
                paid,
                providers_cid: cat.cache.active_providers,
            }
        };
        let next_p_cid = next.providers_cid;
        let prev = ParsedModels {
            models: std::mem::replace(&mut cat.models, next.models),
            limits: std::mem::replace(&mut cat.limits, next.limits),
            input_costs: std::mem::replace(&mut cat.input_costs, next.input_costs),
            paid: std::mem::replace(&mut cat.paid, next.paid),
            providers_cid: prev_p_cid,
        };
        if prev_cid != 0 {
            cat.cache.models.insert(prev_cid, prev);
        }
        cat.cache.active_models = content_id;
        cat.cache.active_models_providers = next_p_cid;
    }

    /// Installs `/api/agent` identified by `content_id`, swapping from the 16-slot LRU on hit.
    pub fn apply_cached_agents(&mut self, content_id: u64, agents: &Value) {
        if content_id == 0 {
            self.load_agents(agents);
            return;
        }
        if Tracked::untracked(&self.catalog).cache.active_agents == content_id {
            return;
        }
        let cat = &mut *self.catalog;
        let prev_cid = cat.cache.active_agents;
        let next = cat.cache.agents.take(content_id).unwrap_or_else(|| {
            let (agents, agent_models) = parse_agents_parts(agents);
            ParsedAgents { agents, agent_models }
        });
        let prev = ParsedAgents {
            agents: std::mem::replace(&mut cat.agents, next.agents),
            agent_models: std::mem::replace(&mut cat.agent_models, next.agent_models),
        };
        if prev_cid != 0 {
            cat.cache.agents.insert(prev_cid, prev);
        }
        cat.cache.active_agents = content_id;
    }

    /// Relabels `catalog.models[*].group` from `catalog.providers` once when the active models
    /// slice was parsed against a different provider list. Does not touch `Tracked<PickerCatalog>`
    /// when already synchronized.
    pub fn sync_model_groups(&mut self) {
        let needs_sync = {
            let cat = Tracked::untracked(&self.catalog);
            cat.cache.active_models_providers != cat.cache.active_providers
                && !cat.models.is_empty()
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
