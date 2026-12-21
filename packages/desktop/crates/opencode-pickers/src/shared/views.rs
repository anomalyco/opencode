//! Zero-copy `Arc`-backed view wrappers over the parsed picker catalog slices.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::Arc;

use opencode_kit::model::{Model, ModelPromotion, ModelRef, ModelSpeed};

use super::{
    META_HAS_INPUT_COST, META_HAS_LIMIT, META_PAID, ParsedAgents, ParsedModels, ParsedProviders,
    cmp_key_parts, empty_agents_arc, empty_models_arc, empty_providers_arc,
};

/// Shared read-only view of [`crate::PickerCatalog::models`] backed by `Arc`.
#[derive(Clone)]
pub struct SharedModels(pub(crate) Arc<ParsedModels>);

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
    /// Looks up a model by `provider:id` key in O(log N) time (lowest original index on duplicates).
    #[inline]
    pub fn find_key(&self, key: &str) -> Option<&Model> {
        self.find_first_key(key)
    }

    /// Looks up the first model (lowest original index) matching `provider:id` `key` in O(log N)
    /// time, preserving `models.iter().find(|m| m.key.as_ref() == key)` on duplicate keys.
    #[inline]
    pub fn find_first_key(&self, key: &str) -> Option<&Model> {
        let pos = self
            .0
            .by_key
            .partition_point(|&idx| self.0.models[idx as usize].key.as_ref().cmp(key).is_lt());
        self.0
            .by_key
            .get(pos)
            .map(|&idx| &self.0.models[idx as usize])
            .filter(|m| m.key.as_ref() == key)
    }

    /// Looks up a model by `(provider, id)` without allocating (lowest original index on duplicates
    /// and exact `(provider, id)` matching across colon collisions). Runs in `O(log M + K)` time
    /// where `K` is the equal-`key` collision run length, or `O(M)` when `provider` is empty so
    /// colonless keys such as `Model::default()` are also matched.
    #[inline]
    pub fn find_ref(&self, provider: &str, id: &str) -> Option<&Model> {
        self.find_first_ref(provider, id)
    }

    /// Looks up the first model (lowest original index) matching `(provider, id)` without
    /// allocating, preserving `models.iter().find(|m| m.provider() == provider && m.id() == id)`.
    /// Runs in `O(log M + K)` time where `K` is the equal-`key` run length (covering duplicate keys
    /// and colon-split collisions), or `O(M)` when `provider` is empty so colonless keys such as
    /// `Model::default()` are also matched.
    #[inline]
    pub fn find_first_ref(&self, provider: &str, id: &str) -> Option<&Model> {
        if provider.is_empty() {
            return self.0.models.iter().find(|m| m.provider().is_empty() && m.id() == id);
        }
        let pos = self
            .0
            .by_key
            .partition_point(|&idx| cmp_key_parts(&self.0.models[idx as usize].key, provider, id).is_lt());
        for &idx in self.0.by_key.get(pos..)? {
            let m = &self.0.models[idx as usize];
            if cmp_key_parts(&m.key, provider, id).is_ne() {
                break;
            }
            if m.provider() == provider && m.id() == id {
                return Some(m);
            }
        }
        None
    }

    /// Returns whether any model in the catalog has `m.provider() == provider`. Runs in
    /// `O(log M + K)` time where `K` is the number of leading `"{provider}:"` entries whose
    /// `provider()` differs (due to colons in provider names), or `O(M)` when `provider` is empty
    /// so colonless keys such as `Model::default()` are also checked.
    #[inline]
    pub fn has_provider(&self, provider: &str) -> bool {
        if provider.is_empty() {
            return self.0.models.iter().any(|m| m.provider().is_empty());
        }
        let pos = self
            .0
            .by_key
            .partition_point(|&idx| cmp_key_parts(&self.0.models[idx as usize].key, provider, "").is_lt());
        let Some(tail) = self.0.by_key.get(pos..) else {
            return false;
        };
        let pb = provider.as_bytes();
        for &idx in tail {
            let m = &self.0.models[idx as usize];
            let kb = m.key.as_bytes();
            if !kb.starts_with(pb) || kb.get(pb.len()) != Some(&b':') {
                return false;
            }
            if m.provider() == provider {
                return true;
            }
        }
        false
    }

    /// Speed metadata (`experimental.speed`) for `key`, if any.
    #[inline]
    pub fn speed(&self, key: &str) -> Option<&ModelSpeed> {
        self.0.speeds.get(key)
    }

    /// Indices into `models` for speed-variant models registered under `base_key`.
    #[inline]
    pub(crate) fn speed_indices_for_base(&self, base_key: &str) -> &[u32] {
        self.0.speeds_by_base.get(base_key).map_or(&[], |list| list)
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
pub struct SharedModelLimits(pub(crate) Arc<ParsedModels>);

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
pub struct SharedModelInputCosts(pub(crate) Arc<ParsedModels>);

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
pub struct SharedModelPaid(pub(crate) Arc<ParsedModels>);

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
pub struct SharedProviders(pub(crate) Arc<ParsedProviders>);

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
pub struct SharedProviderOrder(pub(crate) Arc<ParsedProviders>);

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
pub struct SharedProviderIntegrations(pub(crate) Arc<ParsedProviders>);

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
pub struct SharedAgents(pub(crate) Arc<ParsedAgents>);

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
pub struct SharedAgentModels(pub(crate) Arc<ParsedAgents>);

impl Default for SharedAgentModels {
    fn default() -> Self { Self(empty_agents_arc()) }
}

impl Deref for SharedAgentModels {
    type Target = HashMap<String, ModelRef>;
    #[inline]
    fn deref(&self) -> &HashMap<String, ModelRef> { &self.0.agent_models }
}
