//! Immutable `Arc`-backed picker catalog slices (`ParsedProviders`, `ParsedModels`, `ParsedAgents`)
//! and thin zero-copy view wrappers embedded directly on [`super::PickerCatalog`]. Keeping
//! context limits, input token costs, and paid flags in a parallel [`ModelMeta`] slice indexed by
//! `by_key` eliminates three duplicate `HashMap<String, _>`s and all 3× `Model::key` clones.

mod accumulate;
mod views;

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use opencode_kit::model::{Model, ModelPromotion, ModelRef, ModelSpeed};

pub use views::{
    SharedAgentModels, SharedAgents, SharedModelInputCosts, SharedModelLimits, SharedModelPaid,
    SharedModels, SharedProviderIntegrations, SharedProviders, SharedProviderOrder,
};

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
    /// Provider IDs that reported a non-empty `package` in `/api/provider` (native API route).
    pub(super) native_providers: HashSet<String>,
    /// Provider IDs that explicitly reported `package: ""` in `/api/provider` (confirmed ACP route),
    /// distinct from omitted `package` in legacy boot caches.
    pub(super) empty_package_providers: HashSet<String>,
}

impl Shrinkable for ParsedProviders {
    fn shrink(&mut self) {
        self.providers.shrink_to_fit();
        self.provider_integrations.shrink_to_fit();
        self.native_providers.shrink_to_fit();
        self.empty_package_providers.shrink_to_fit();
    }
}

pub(super) enum StreamedMetaTarget {
    Listed(usize),
    Extra(Box<str>),
}

pub(super) struct StreamedModelMeta {
    pub(super) target: StreamedMetaTarget,
    pub(super) limit: Option<u64>,
    pub(super) input_cost: Option<f64>,
    pub(super) is_paid: bool,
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
    /// Legacy ACP model aliases (`provider:acpModelID` -> `(catalog_model_id, variant_id)`)
    /// from `variants[].settings.acpModelID`.
    acp_aliases: HashMap<Box<str>, (Box<str>, Box<str>)>,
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

impl ParsedModels {
    pub(super) fn from_models(models: Vec<Model>, providers_cid: u64) -> Self {
        let models = models.into_boxed_slice();
        let mut meta = vec![ModelMeta::default(); models.len()].into_boxed_slice();
        for (i, m) in models.iter().enumerate() {
            if m.paid() {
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
            acp_aliases: HashMap::new(),
        };
        out.rebuild_index(None);
        out
    }

    pub(super) fn from_streamed(
        models: Vec<Model>,
        meta_updates: Vec<StreamedModelMeta>,
        mut speeds: HashMap<Box<str>, ModelSpeed>,
        mut promotions: HashMap<Box<str>, ModelPromotion>,
        mut families: HashMap<Box<str>, Arc<str>>,
        mut acp_aliases: HashMap<Box<str>, (Box<str>, Box<str>)>,
        providers_cid: u64,
    ) -> Self {
        let mut out = Self::from_models(models, providers_cid);
        out.apply_streamed_meta(meta_updates);
        speeds.shrink_to_fit();
        promotions.shrink_to_fit();
        families.shrink_to_fit();
        acp_aliases.shrink_to_fit();
        out.speeds = speeds;
        out.promotions = promotions;
        out.families = families;
        out.acp_aliases = acp_aliases;
        out.rebuild_speed_index();
        out
    }

    fn apply_streamed_meta(&mut self, updates: Vec<StreamedModelMeta>) {
        let mut extra_updates: HashMap<Box<str>, ModelMeta> = HashMap::new();
        for StreamedModelMeta { target, limit, input_cost, is_paid } in updates {
            let apply = |entry: &mut ModelMeta| {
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
            };
            let range = {
                let target_key: &str = match &target {
                    StreamedMetaTarget::Listed(idx) => self.models[*idx].key.as_ref(),
                    StreamedMetaTarget::Extra(key) => key.as_ref(),
                };
                self.by_key
                    .binary_search_by(|&idx| self.models[idx as usize].key.as_ref().cmp(target_key))
                    .ok()
                    .map(|pos| {
                        let mut start = pos;
                        while start > 0
                            && self.models[self.by_key[start - 1] as usize].key.as_ref() == target_key
                        {
                            start -= 1;
                        }
                        let mut end = pos + 1;
                        while end < self.by_key.len()
                            && self.models[self.by_key[end] as usize].key.as_ref() == target_key
                        {
                            end += 1;
                        }
                        start..end
                    })
            };
            if let Some(range) = range {
                for &idx in &self.by_key[range] {
                    let i = idx as usize;
                    apply(&mut self.meta[i]);
                    if is_paid {
                        self.models[i].set_paid(true);
                    }
                }
            } else if let StreamedMetaTarget::Extra(key) = target {
                if let Ok(ep) = self.extra_meta.binary_search_by(|(k, _)| k.as_ref().cmp(key.as_ref())) {
                    apply(&mut self.extra_meta[ep].1);
                } else {
                    apply(extra_updates.entry(key).or_default());
                }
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
                if m.paid() {
                    next_meta[i].flags |= META_PAID;
                } else if next_meta[i].flags & META_PAID != 0 {
                    m.set_paid(true);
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
                if m.paid() {
                    next_meta[i].flags |= META_PAID;
                }
            }
            self.meta = next_meta;
        }
        self.recount_meta();
        self.rebuild_speed_index();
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
        let speeds_bytes = map_table_bytes::<Box<str>, ModelSpeed>(self.speeds.capacity())
            .saturating_add(self.speeds.iter().fold(0usize, |a, (k, sp)| {
                a.saturating_add(k.len())
                    .saturating_add(sp.base.capacity())
                    .saturating_add(sp.id.capacity())
            }));
        let speeds_by_base_bytes = map_table_bytes::<Box<str>, Box<[u32]>>(self.speeds_by_base.capacity())
            .saturating_add(self.speeds_by_base.iter().fold(0usize, |a, (k, list)| {
                a.saturating_add(k.len())
                    .saturating_add(list.len().saturating_mul(std::mem::size_of::<u32>()))
            }));
        let promotions_bytes = map_table_bytes::<Box<str>, ModelPromotion>(self.promotions.capacity())
            .saturating_add(self.promotions.iter().fold(0usize, |a, (k, pr)| {
                a.saturating_add(k.len()).saturating_add(pr.until.capacity())
            }));
        let families_bytes = map_table_bytes::<Box<str>, Arc<str>>(self.families.capacity())
            .saturating_add(self.families.iter().fold(0usize, |a, (k, fam)| {
                let ptr = Arc::as_ptr(fam).cast::<()>().addr();
                let shared = if seen_ptrs.insert(ptr) { fam.len() } else { 0 };
                a.saturating_add(k.len()).saturating_add(shared)
            }));
        let aliases_bytes = map_table_bytes::<Box<str>, (Box<str>, Box<str>)>(self.acp_aliases.capacity())
            .saturating_add(self.acp_aliases.iter().fold(0usize, |a, (k, (m, v))| {
                a.saturating_add(k.len()).saturating_add(m.len()).saturating_add(v.len())
            }));
        self.models
            .iter()
            .fold(self.models.len().saturating_mul(std::mem::size_of::<Model>()), |a, x| {
                a.saturating_add(model_heap_bytes(x, seen_ptrs))
            })
            .saturating_add(self.meta.len().saturating_mul(std::mem::size_of::<ModelMeta>()))
            .saturating_add(self.by_key.len().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(self.extra_meta.len().saturating_mul(std::mem::size_of::<(Box<str>, ModelMeta)>()))
            .saturating_add(self.extra_meta.iter().fold(0usize, |a, (k, _)| a.saturating_add(k.len())))
            .saturating_add(speeds_bytes)
            .saturating_add(speeds_by_base_bytes)
            .saturating_add(promotions_bytes)
            .saturating_add(families_bytes)
            .saturating_add(aliases_bytes)
    }
}

impl Shrinkable for ParsedModels {
    fn shrink(&mut self) {
        self.speeds.shrink_to_fit();
        self.speeds_by_base.shrink_to_fit();
        self.promotions.shrink_to_fit();
        self.families.shrink_to_fit();
        self.acp_aliases.shrink_to_fit();
    }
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

fn model_heap_bytes(m: &Model, seen_ptrs: &mut HashSet<usize>) -> usize {
    let group_bytes = m
        .group
        .arc_ptr()
        .filter(|&ptr| seen_ptrs.insert(ptr))
        .map_or(0, |_| m.group.heap_bytes());
    let variants_bytes = m
        .variants
        .arc_ptr()
        .filter(|&ptr| seen_ptrs.insert(ptr))
        .map_or(0, |_| m.variants.heap_bytes());
    m.key
        .len()
        .saturating_add(group_bytes)
        .saturating_add(m.name.len())
        .saturating_add(variants_bytes)
}

/// Conservative HashBrown bucket table byte estimate: `ceil(cap * 8 / 7)` rounded up to a power
/// of two (minimum 4 buckets), data slots aligned up to `max(align_of::<(K, V)>(), GROUP_WIDTH)`
/// for the control region, plus `buckets + GROUP_WIDTH` control bytes (including the trailing
/// SIMD control group), without arithmetic overflow.
fn map_table_bytes<K, V>(cap: usize) -> usize {
    const GROUP_WIDTH: usize = 16;
    if cap == 0 {
        return 0;
    }
    let Some(buckets) = cap.saturating_add(cap.div_ceil(7)).max(4).checked_next_power_of_two() else {
        return usize::MAX;
    };
    let ctrl_align = std::mem::align_of::<(K, V)>().max(GROUP_WIDTH);
    let data_bytes = buckets.saturating_mul(std::mem::size_of::<(K, V)>());
    let mask = ctrl_align - 1;
    let ctrl_offset = data_bytes.saturating_add(mask) & !mask;
    ctrl_offset.saturating_add(buckets).saturating_add(GROUP_WIDTH)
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
        .saturating_add(p.native_providers.capacity().saturating_mul(std::mem::size_of::<String>()))
        .saturating_add(p.native_providers.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
        .saturating_add(p.empty_package_providers.capacity().saturating_mul(std::mem::size_of::<String>()))
        .saturating_add(p.empty_package_providers.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
}

pub(super) fn agents_bytes(ag: &ParsedAgents) -> usize {
    ag.agents
        .iter()
        .fold(ag.agents.len().saturating_mul(std::mem::size_of::<String>()), |a, s| a.saturating_add(s.capacity()))
        .saturating_add(ag.agent_models.capacity().saturating_mul(std::mem::size_of::<(String, ModelRef)>()))
        .saturating_add(ag.agent_models.iter().fold(0usize, |a, (k, r)| a.saturating_add(k.capacity()).saturating_add(model_ref_bytes(r))))
}
