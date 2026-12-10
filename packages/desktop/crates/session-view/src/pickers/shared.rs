//! Immutable `Arc`-backed picker catalog slices (`ParsedProviders`, `ParsedModels`, `ParsedAgents`)
//! and thin zero-copy view wrappers embedded directly on [`super::PickerCatalog`]. Keeping
//! context limits, input token costs, and paid flags in a parallel [`ModelMeta`] slice indexed by
//! `by_key` eliminates three duplicate `HashMap<String, _>`s and all 3× `Model::key` clones.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use opencode_kit::model::{Model, ModelPromotion, ModelRef, ModelSpeed};
use serde_json::Value;

const META_HAS_LIMIT: u8 = 1 << 0;
const META_HAS_INPUT_COST: u8 = 1 << 1;
const META_PAID: u8 = 1 << 2;

pub(super) trait Shrinkable {
    fn shrink(&mut self);
}

#[derive(Clone, Default)]
pub(super) struct ParsedProviders {
    pub(super) providers: HashMap<String, String>,
    pub(super) provider_order: Box<[String]>,
    pub(super) provider_integrations: HashMap<String, String>,
}

impl Shrinkable for ParsedProviders {
    fn shrink(&mut self) {
        self.providers.shrink_to_fit();
        self.provider_integrations.shrink_to_fit();
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct ModelMeta {
    pub(super) context_limit: u64,
    pub(super) input_cost: f64,
    pub(super) flags: u8,
}

#[derive(Clone, Default)]
pub(super) struct ParsedModels {
    pub(super) models: Box<[Model]>,
    /// Parallel per-model context window / input cost / paid flags (same len as `models`).
    meta: Box<[ModelMeta]>,
    /// Indices into `models` sorted by `models[idx].key` ascending for zero-clone `O(log N)` lookup.
    by_key: Box<[u32]>,
    /// Sorted metadata for disabled/deprecated or out-of-band models absent from `models`.
    extra_meta: Box<[(Box<str>, ModelMeta)]>,
    limits_len: usize,
    input_costs_len: usize,
    paid_len: usize,
    /// `content_id` of `Providers` whose names are currently baked into `models[*].group`.
    pub(super) providers_cid: u64,
    /// Speed metadata (`experimental.speed`) by `provider:id`.
    speeds: HashMap<Box<str>, ModelSpeed>,
    /// Indices into `models` of speed-variant models grouped by their base `provider:base_id`.
    speeds_by_base: HashMap<Box<str>, Box<[u32]>>,
    /// Promotion metadata (`experimental.promotion`) by `provider:id`.
    promotions: HashMap<Box<str>, ModelPromotion>,
    /// Model family strings (`family`) by `provider:id`, used for maker icons.
    families: HashMap<Box<str>, Arc<str>>,
}

fn cmp_key_parts(key: &str, provider: &str, id: &str) -> Ordering {
    let mut kb = key.as_bytes().iter();
    let mut rb = provider.as_bytes().iter().chain(b":").chain(id.as_bytes());
    loop {
        match (kb.next(), rb.next()) {
            (Some(a), Some(b)) if a == b => continue,
            (Some(a), Some(b)) => return a.cmp(b),
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

fn apply_meta_entry(entry: &mut ModelMeta, limit: Option<u64>, input_cost: Option<f64>, is_paid: bool) {
    if let Some(n) = limit {
        entry.context_limit = n;
        entry.flags |= META_HAS_LIMIT;
    }
    if let Some(c) = input_cost {
        entry.input_cost = c;
        entry.flags |= META_HAS_INPUT_COST;
    }
    if is_paid {
        entry.flags |= META_PAID;
    }
}

impl ParsedModels {
    pub(super) fn from_models(models: Vec<Model>, providers_cid: u64) -> Self {
        let models = models.into_boxed_slice();
        let mut meta = vec![ModelMeta::default(); models.len()].into_boxed_slice();
        for (i, m) in models.iter().enumerate() {
            if m.paid {
                meta[i].flags |= META_PAID;
            }
        }
        let mut out = Self {
            models,
            meta,
            by_key: Box::new([]),
            extra_meta: Box::new([]),
            limits_len: 0,
            input_costs_len: 0,
            paid_len: 0,
            providers_cid,
            speeds: HashMap::new(),
            speeds_by_base: HashMap::new(),
            promotions: HashMap::new(),
            families: HashMap::new(),
        };
        out.rebuild_index(None);
        out
    }

    pub(super) fn from_models_with_limits(models: Vec<Model>, raw_models: &Value, providers_cid: u64) -> Self {
        let mut out = Self::from_models(models, providers_cid);
        out.accumulate_limits(raw_models);
        out.accumulate_extras(raw_models);
        out
    }

    /// Reads `experimental.speed`, `experimental.promotion`, and `family` from raw `/api/model`
    /// or fixture JSON, then flags each speed-variant model whose base exists in `self.models`.
    fn accumulate_extras(&mut self, models: &Value) {
        let mut family_pool: HashMap<&str, Arc<str>> = HashMap::new();
        for m in models.as_array().into_iter().flatten() {
            let Some(id) = m["id"].as_str() else { continue };
            let provider = m["providerID"].as_str().or(m["provider"].as_str()).unwrap_or("");
            let sp = if m["experimental"]["speed"].is_object() { &m["experimental"]["speed"] } else { &m["speed"] };
            if let (Some(base), Some(sid)) = (
                sp["base"].as_str().filter(|s| !s.is_empty()),
                sp["id"].as_str().filter(|s| !s.is_empty()),
            ) {
                let key: Box<str> = format!("{provider}:{id}").into_boxed_str();
                self.speeds.insert(key, ModelSpeed {
                    base: base.to_owned(),
                    id: sid.to_owned(),
                    faster: sp["faster"].as_bool().unwrap_or(false),
                });
            }
            let pr = if m["experimental"]["promotion"].is_object() { &m["experimental"]["promotion"] } else { &m["promotion"] };
            if let (Some(factor), Some(until)) = (pr["factor"].as_f64(), pr["until"].as_str().filter(|s| !s.is_empty())) {
                let key: Box<str> = format!("{provider}:{id}").into_boxed_str();
                self.promotions.insert(key, ModelPromotion { factor, until: until.to_owned() });
            }
            if let Some(fam) = m["family"].as_str().filter(|s| !s.is_empty()) {
                let shared = family_pool.get(fam).cloned().unwrap_or_else(|| {
                    let s: Arc<str> = Arc::from(fam);
                    family_pool.insert(fam, Arc::clone(&s));
                    s
                });
                let key: Box<str> = format!("{provider}:{id}").into_boxed_str();
                self.families.insert(key, shared);
            }
        }
        self.speeds.shrink_to_fit();
        self.promotions.shrink_to_fit();
        self.families.shrink_to_fit();
        self.rebuild_speed_index();
    }

    fn rebuild_speed_index(&mut self) {
        self.speeds_by_base.clear();
        for m in self.models.iter_mut() {
            m.is_speed = false;
        }
        if self.speeds.is_empty() {
            return;
        }
        let mut hits: Vec<(usize, Box<str>)> = Vec::new();
        for (idx, m) in self.models.iter().enumerate() {
            let Some(sp) = self.speeds.get(m.key.as_ref()) else { continue };
            if self
                .by_key
                .binary_search_by(|&i| cmp_key_parts(&self.models[i as usize].key, &m.provider, &sp.base))
                .is_ok()
            {
                hits.push((idx, format!("{}:{}", m.provider, sp.base).into_boxed_str()));
            }
        }
        let mut grouped: HashMap<Box<str>, Vec<u32>> = HashMap::new();
        for (idx, base_key) in hits {
            self.models[idx].is_speed = true;
            if let Ok(u) = u32::try_from(idx) {
                grouped.entry(base_key).or_default().push(u);
            }
        }
        self.speeds_by_base = grouped.into_iter().map(|(k, v)| (k, v.into_boxed_slice())).collect();
        self.speeds_by_base.shrink_to_fit();
    }

    pub(super) fn mutate_models(&mut self, f: impl FnOnce(&mut Vec<Model>)) {
        let mut prev_meta: HashMap<Box<str>, ModelMeta> = HashMap::new();
        for (m, &meta) in self.models.iter().zip(self.meta.iter()) {
            if meta.flags != 0 {
                prev_meta.entry(m.key.clone()).or_insert(meta);
            }
        }
        let mut models = std::mem::take(&mut self.models).into_vec();
        f(&mut models);
        self.models = models.into_boxed_slice();
        self.providers_cid = 0;
        self.rebuild_index(Some(&prev_meta));
    }

    pub(super) fn rebuild_index(&mut self, prev_meta: Option<&HashMap<Box<str>, ModelMeta>>) {
        let mut by_key: Vec<u32> = (0..self.models.len()).filter_map(|i| u32::try_from(i).ok()).collect();
        by_key.sort_unstable_by(|&a, &b| {
            self.models[a as usize]
                .key
                .as_ref()
                .cmp(self.models[b as usize].key.as_ref())
                .then_with(|| a.cmp(&b))
        });
        self.by_key = by_key.into_boxed_slice();
        if let Some(prev) = prev_meta {
            let mut next_meta = vec![ModelMeta::default(); self.models.len()].into_boxed_slice();
            for (i, m) in self.models.iter_mut().enumerate() {
                if let Some(&saved) = prev.get(m.key.as_ref()).or_else(|| {
                    self.extra_meta
                        .binary_search_by(|(k, _)| k.as_ref().cmp(m.key.as_ref()))
                        .ok()
                        .map(|pos| &self.extra_meta[pos].1)
                }) {
                    next_meta[i] = saved;
                }
                if m.paid {
                    next_meta[i].flags |= META_PAID;
                } else if next_meta[i].flags & META_PAID != 0 {
                    m.paid = true;
                }
            }
            self.meta = next_meta;
            if !self.extra_meta.is_empty() {
                let extra = std::mem::take(&mut self.extra_meta);
                let kept: Vec<_> = extra
                    .into_vec()
                    .into_iter()
                    .filter(|(k, _)| {
                        self.by_key
                            .binary_search_by(|&idx| self.models[idx as usize].key.as_ref().cmp(k.as_ref()))
                            .is_err()
                    })
                    .collect();
                self.extra_meta = kept.into_boxed_slice();
            }
        } else if self.meta.len() != self.models.len() {
            let mut next_meta = vec![ModelMeta::default(); self.models.len()].into_boxed_slice();
            for (i, m) in self.models.iter().enumerate() {
                if m.paid {
                    next_meta[i].flags |= META_PAID;
                }
            }
            self.meta = next_meta;
        }
        self.recount_meta();
        self.rebuild_speed_index();
    }

    pub(super) fn accumulate_limits(&mut self, models: &Value) {
        let mut extra_updates: HashMap<Box<str>, ModelMeta> = HashMap::new();
        for m in models.as_array().into_iter().flatten() {
            let Some(id) = m["id"].as_str() else { continue };
            let provider = m["providerID"].as_str().or(m["provider"].as_str()).unwrap_or("");
            let limit = m["limit"]["context"].as_u64();
            // Desktop's `showCost`: any tier's input, output or cache costs something.
            let cost = &m["cost"];
            let costs = cost.as_array().map_or(std::slice::from_ref(cost), Vec::as_slice);
            let input = costs
                .iter()
                .find(|c| c.get("tier").is_none())
                .or(costs.first())
                .and_then(|c| c["input"].as_f64());
            let is_paid = costs.iter().any(|c| {
                [&c["input"], &c["output"], &c["cache"]["read"], &c["cache"]["write"]]
                    .iter()
                    .any(|v| v.as_f64().is_some_and(|x| x > 0.0))
            });
            if limit.is_none() && input.is_none() && !is_paid {
                continue;
            }
            if let Ok(pos) = self.by_key.binary_search_by(|&idx| cmp_key_parts(&self.models[idx as usize].key, provider, id)) {
                let mut start = pos;
                while start > 0 && cmp_key_parts(&self.models[self.by_key[start - 1] as usize].key, provider, id) == Ordering::Equal {
                    start -= 1;
                }
                let mut end = pos + 1;
                while end < self.by_key.len() && cmp_key_parts(&self.models[self.by_key[end] as usize].key, provider, id) == Ordering::Equal {
                    end += 1;
                }
                for &idx in &self.by_key[start..end] {
                    let i = idx as usize;
                    apply_meta_entry(&mut self.meta[i], limit, input, is_paid);
                    if is_paid {
                        self.models[i].paid = true;
                    }
                }
            } else if let Ok(ep) = self.extra_meta.binary_search_by(|(k, _)| cmp_key_parts(k, provider, id)) {
                apply_meta_entry(&mut self.extra_meta[ep].1, limit, input, is_paid);
            } else {
                let key = format!("{provider}:{id}").into_boxed_str();
                apply_meta_entry(extra_updates.entry(key).or_default(), limit, input, is_paid);
            }
        }
        if !extra_updates.is_empty() {
            let mut merged = Vec::with_capacity(self.extra_meta.len() + extra_updates.len());
            merged.extend(std::mem::take(&mut self.extra_meta).into_vec());
            merged.extend(extra_updates);
            merged.sort_unstable_by(|(a, _), (b, _)| a.as_ref().cmp(b.as_ref()));
            self.extra_meta = merged.into_boxed_slice();
        }
        self.recount_meta();
    }

    fn recount_meta(&mut self) {
        let (mut limits, mut costs, mut paid) = (0usize, 0usize, 0usize);
        let mut prev_key: Option<&str> = None;
        for &idx in &self.by_key {
            let i = idx as usize;
            let k = self.models[i].key.as_ref();
            if prev_key == Some(k) {
                continue;
            }
            prev_key = Some(k);
            let f = self.meta[i].flags;
            limits += usize::from(f & META_HAS_LIMIT != 0);
            costs += usize::from(f & META_HAS_INPUT_COST != 0);
            paid += usize::from(f & META_PAID != 0);
        }
        for (_, m) in &self.extra_meta {
            let f = m.flags;
            limits += usize::from(f & META_HAS_LIMIT != 0);
            costs += usize::from(f & META_HAS_INPUT_COST != 0);
            paid += usize::from(f & META_PAID != 0);
        }
        self.limits_len = limits;
        self.input_costs_len = costs;
        self.paid_len = paid;
    }

    #[inline]
    fn meta_for(&self, key: &str) -> Option<&ModelMeta> {
        if let Ok(pos) = self.by_key.binary_search_by(|&idx| self.models[idx as usize].key.as_ref().cmp(key)) {
            return Some(&self.meta[self.by_key[pos] as usize]);
        }
        self.extra_meta
            .binary_search_by(|(k, _)| k.as_ref().cmp(key))
            .ok()
            .map(|pos| &self.extra_meta[pos].1)
    }

    pub(super) fn heap_bytes(&self, seen_ptrs: &mut HashSet<usize>) -> usize {
        self.models
            .iter()
            .fold(self.models.len().saturating_mul(std::mem::size_of::<Model>()), |a, x| {
                a.saturating_add(model_heap_bytes(x, seen_ptrs))
            })
            .saturating_add(self.meta.len().saturating_mul(std::mem::size_of::<ModelMeta>()))
            .saturating_add(self.by_key.len().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(self.extra_meta.len().saturating_mul(std::mem::size_of::<(Box<str>, ModelMeta)>()))
            .saturating_add(self.extra_meta.iter().fold(0usize, |a, (k, _)| a.saturating_add(k.len())))
    }
}

impl Shrinkable for ParsedModels {
    fn shrink(&mut self) {}
}

#[derive(Clone, Default)]
pub(super) struct ParsedAgents {
    pub(super) agents: Box<[String]>,
    pub(super) agent_models: HashMap<String, ModelRef>,
}

impl Shrinkable for ParsedAgents {
    fn shrink(&mut self) {
        self.agent_models.shrink_to_fit();
    }
}

pub(super) fn empty_providers_arc() -> Arc<ParsedProviders> {
    static EMPTY: OnceLock<Arc<ParsedProviders>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(ParsedProviders::default())))
}

pub(super) fn empty_models_arc() -> Arc<ParsedModels> {
    static EMPTY: OnceLock<Arc<ParsedModels>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(ParsedModels::default())))
}

pub(super) fn empty_agents_arc() -> Arc<ParsedAgents> {
    static EMPTY: OnceLock<Arc<ParsedAgents>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(ParsedAgents::default())))
}

/// Shared read-only view of [`super::PickerCatalog::models`] backed by `Arc`.
#[derive(Clone)]
pub struct SharedModels(pub(super) Arc<ParsedModels>);

impl Default for SharedModels {
    fn default() -> Self { Self(empty_models_arc()) }
}

impl Deref for SharedModels {
    type Target = [Model];
    #[inline]
    fn deref(&self) -> &[Model] { &self.0.models }
}

impl<'a> IntoIterator for &'a SharedModels {
    type Item = &'a Model;
    type IntoIter = std::slice::Iter<'a, Model>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter { self.0.models.iter() }
}

impl SharedModels {
    /// Looks up a model by `provider:id` key in O(log N) time.
    #[inline]
    pub fn find_key(&self, key: &str) -> Option<&Model> {
        self.0
            .by_key
            .binary_search_by(|&idx| self.0.models[idx as usize].key.as_ref().cmp(key))
            .ok()
            .map(|pos| &self.0.models[self.0.by_key[pos] as usize])
    }

    /// Looks up a model by `(provider, id)` in O(log N) time without allocating.
    #[inline]
    pub fn find_ref(&self, provider: &str, id: &str) -> Option<&Model> {
        self.0
            .by_key
            .binary_search_by(|&idx| cmp_key_parts(&self.0.models[idx as usize].key, provider, id))
            .ok()
            .map(|pos| &self.0.models[self.0.by_key[pos] as usize])
    }

    /// Speed metadata (`experimental.speed`) for `key`, if any.
    #[inline]
    pub fn speed(&self, key: &str) -> Option<&ModelSpeed> {
        self.0.speeds.get(key)
    }

    /// Speed-variant models registered under standard model `base_key` (`provider:base_id`).
    pub fn speeds_for_base(&self, base_key: &str) -> Vec<&Model> {
        self.0
            .speeds_by_base
            .get(base_key)
            .map(|list| list.iter().filter_map(|&i| self.0.models.get(i as usize)).collect())
            .unwrap_or_default()
    }

    /// Temporary promotion (`experimental.promotion`) for `key`, if any.
    #[inline]
    pub fn promotion(&self, key: &str) -> Option<&ModelPromotion> {
        self.0.promotions.get(key)
    }

    /// Model family string for `key`, if known.
    #[inline]
    pub fn family(&self, key: &str) -> Option<&str> {
        self.0.families.get(key).map(AsRef::as_ref)
    }
}

/// Zero-map view of per-model context limits backed by the shared [`SharedModels`] `Arc`.
#[derive(Clone)]
pub struct SharedModelLimits(pub(super) Arc<ParsedModels>);

impl Default for SharedModelLimits {
    fn default() -> Self { Self(empty_models_arc()) }
}

impl SharedModelLimits {
    #[inline]
    pub fn len(&self) -> usize { self.0.limits_len }

    #[inline]
    pub fn is_empty(&self) -> bool { self.0.limits_len == 0 }

    #[inline]
    pub fn get<Q: ?Sized + AsRef<str>>(&self, key: &Q) -> Option<&u64> {
        self.0.meta_for(key.as_ref()).and_then(|m| (m.flags & META_HAS_LIMIT != 0).then_some(&m.context_limit))
    }
}

/// Zero-map view of per-model input token prices backed by the shared [`SharedModels`] `Arc`.
#[derive(Clone)]
pub struct SharedModelInputCosts(pub(super) Arc<ParsedModels>);

impl Default for SharedModelInputCosts {
    fn default() -> Self { Self(empty_models_arc()) }
}

impl SharedModelInputCosts {
    #[inline]
    pub fn len(&self) -> usize { self.0.input_costs_len }

    #[inline]
    pub fn is_empty(&self) -> bool { self.0.input_costs_len == 0 }

    #[inline]
    pub fn get<Q: ?Sized + AsRef<str>>(&self, key: &Q) -> Option<&f64> {
        self.0.meta_for(key.as_ref()).and_then(|m| (m.flags & META_HAS_INPUT_COST != 0).then_some(&m.input_cost))
    }
}

/// Zero-map view of paid model keys backed by the shared [`SharedModels`] `Arc`.
#[derive(Clone)]
pub struct SharedModelPaid(pub(super) Arc<ParsedModels>);

impl Default for SharedModelPaid {
    fn default() -> Self { Self(empty_models_arc()) }
}

impl SharedModelPaid {
    #[inline]
    pub fn len(&self) -> usize { self.0.paid_len }

    #[inline]
    pub fn is_empty(&self) -> bool { self.0.paid_len == 0 }

    #[inline]
    pub fn contains<Q: ?Sized + AsRef<str>>(&self, key: &Q) -> bool {
        self.0.meta_for(key.as_ref()).is_some_and(|m| m.flags & META_PAID != 0)
    }
}

/// Shared read-only view of provider display names by id.
#[derive(Clone)]
pub struct SharedProviders(pub(super) Arc<ParsedProviders>);

impl Default for SharedProviders {
    fn default() -> Self { Self(empty_providers_arc()) }
}

impl Deref for SharedProviders {
    type Target = HashMap<String, String>;
    #[inline]
    fn deref(&self) -> &HashMap<String, String> { &self.0.providers }
}

/// Shared read-only view of connected provider ids in server order.
#[derive(Clone)]
pub struct SharedProviderOrder(pub(super) Arc<ParsedProviders>);

impl Default for SharedProviderOrder {
    fn default() -> Self { Self(empty_providers_arc()) }
}

impl Deref for SharedProviderOrder {
    type Target = [String];
    #[inline]
    fn deref(&self) -> &[String] { &self.0.provider_order }
}

/// Shared read-only view of provider `integrationID` values by provider id.
#[derive(Clone)]
pub struct SharedProviderIntegrations(pub(super) Arc<ParsedProviders>);

impl Default for SharedProviderIntegrations {
    fn default() -> Self { Self(empty_providers_arc()) }
}

impl Deref for SharedProviderIntegrations {
    type Target = HashMap<String, String>;
    #[inline]
    fn deref(&self) -> &HashMap<String, String> { &self.0.provider_integrations }
}

/// Shared read-only view of selectable primary agent ids.
#[derive(Clone)]
pub struct SharedAgents(pub(super) Arc<ParsedAgents>);

impl Default for SharedAgents {
    fn default() -> Self { Self(empty_agents_arc()) }
}

impl Deref for SharedAgents {
    type Target = [String];
    #[inline]
    fn deref(&self) -> &[String] { &self.0.agents }
}

/// Shared read-only view of agent-configured default models.
#[derive(Clone)]
pub struct SharedAgentModels(pub(super) Arc<ParsedAgents>);

impl Default for SharedAgentModels {
    fn default() -> Self { Self(empty_agents_arc()) }
}

impl Deref for SharedAgentModels {
    type Target = HashMap<String, ModelRef>;
    #[inline]
    fn deref(&self) -> &HashMap<String, ModelRef> { &self.0.agent_models }
}

fn model_heap_bytes(m: &Model, seen_ptrs: &mut HashSet<usize>) -> usize {
    let group_bytes = if seen_ptrs.insert(Arc::as_ptr(&m.group) as *const u8 as usize) {
        m.group.len()
    } else {
        0
    };
    let variants_bytes = m
        .variants
        .arc_ptr()
        .filter(|&ptr| seen_ptrs.insert(ptr))
        .map_or(0, |_| m.variants.heap_bytes());
    m.key
        .len()
        .saturating_add(m.id.capacity())
        .saturating_add(m.provider.capacity())
        .saturating_add(group_bytes)
        .saturating_add(m.name.capacity())
        .saturating_add(variants_bytes)
}

fn str_map_bytes(map: &HashMap<String, String>) -> usize {
    map.iter().fold(
        map.capacity().saturating_mul(std::mem::size_of::<(String, String)>()),
        |a, (k, v)| a.saturating_add(k.capacity()).saturating_add(v.capacity()),
    )
}

pub(super) fn model_ref_bytes(r: &ModelRef) -> usize {
    r.id.capacity().saturating_add(r.provider.capacity()).saturating_add(r.variant.capacity())
}

pub(super) fn providers_bytes(p: &ParsedProviders) -> usize {
    str_map_bytes(&p.providers)
        .saturating_add(p.provider_order.len().saturating_mul(std::mem::size_of::<String>()))
        .saturating_add(p.provider_order.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
        .saturating_add(str_map_bytes(&p.provider_integrations))
}

pub(super) fn agents_bytes(ag: &ParsedAgents) -> usize {
    ag.agents
        .iter()
        .fold(ag.agents.len().saturating_mul(std::mem::size_of::<String>()), |a, s| a.saturating_add(s.capacity()))
        .saturating_add(ag.agent_models.capacity().saturating_mul(std::mem::size_of::<(String, ModelRef)>()))
        .saturating_add(ag.agent_models.iter().fold(0usize, |a, (k, r)| a.saturating_add(k.capacity()).saturating_add(model_ref_bytes(r))))
}
