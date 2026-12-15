//! Zero-copy `Arc`-backed view wrappers over the parsed picker catalog slices.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::Arc;

use opencode_kit::model::{Model, ModelPromotion, ModelRef, ModelSpeed};

use super::{
    META_HAS_INPUT_COST, META_HAS_LIMIT, META_PAID, ParsedAgents, ParsedModels, ParsedProviders,
    cmp_key_parts, empty_agents_arc, empty_models_arc, empty_providers_arc,
};

/// Shared read-only view of [`crate::pickers::PickerCatalog::models`] backed by `Arc`.
#[derive(Clone)]
pub struct SharedModels(pub(in crate::pickers) Arc<ParsedModels>);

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

    /// Resolves a legacy ACP model alias (`variants[].settings.acpModelID`) to its canonical
    /// catalog `(model_id, variant_id)`.
    pub fn resolve_acp_alias(&self, provider: &str, id: &str) -> Option<(&str, &str)> {
        if self.0.acp_aliases.is_empty() {
            return None;
        }
        let key = format!("{provider}:{id}");
        self.0.acp_aliases.get(key.as_str()).map(|(m, v)| (m.as_ref(), v.as_ref()))
    }

    /// Returns the legacy `acpModelID` registered for `(provider, model_id, variant)`, if any.
    pub fn acp_alias_for_variant(&self, provider: &str, model_id: &str, variant: &str) -> Option<&str> {
        if self.0.acp_aliases.is_empty() {
            return None;
        }
        self.0.acp_aliases.iter().find_map(|(k, (m, v))| {
            let (p, alias_id) = k.split_once(':')?;
            (p == provider && m.as_ref() == model_id && v.as_ref() == variant).then_some(alias_id)
        })
    }
}

/// Zero-map view of per-model context limits backed by the shared [`SharedModels`] `Arc`.
#[derive(Clone)]
pub struct SharedModelLimits(pub(in crate::pickers) Arc<ParsedModels>);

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
pub struct SharedModelInputCosts(pub(in crate::pickers) Arc<ParsedModels>);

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
pub struct SharedModelPaid(pub(in crate::pickers) Arc<ParsedModels>);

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
pub struct SharedProviders(pub(in crate::pickers) Arc<ParsedProviders>);

impl Default for SharedProviders {
    fn default() -> Self { Self(empty_providers_arc()) }
}

impl SharedProviders {
    /// Whether `id` declared a non-empty `package` in `/api/provider` (native API route).
    #[inline]
    pub fn has_package(&self, id: &str) -> bool {
        self.0.native_providers.contains(id)
    }

    /// Whether `id` explicitly declared `package: ""` in `/api/provider` (confirmed ACP route).
    #[inline]
    pub fn has_empty_package(&self, id: &str) -> bool {
        self.0.empty_package_providers.contains(id)
    }
}

impl Deref for SharedProviders {
    type Target = HashMap<String, String>;
    #[inline]
    fn deref(&self) -> &HashMap<String, String> { &self.0.providers }
}

/// Shared read-only view of connected provider ids in server order.
#[derive(Clone)]
pub struct SharedProviderOrder(pub(in crate::pickers) Arc<ParsedProviders>);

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
pub struct SharedProviderIntegrations(pub(in crate::pickers) Arc<ParsedProviders>);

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
pub struct SharedAgents(pub(in crate::pickers) Arc<ParsedAgents>);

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
pub struct SharedAgentModels(pub(in crate::pickers) Arc<ParsedAgents>);

impl Default for SharedAgentModels {
    fn default() -> Self { Self(empty_agents_arc()) }
}

impl Deref for SharedAgentModels {
    type Target = HashMap<String, ModelRef>;
    #[inline]
    fn deref(&self) -> &HashMap<String, ModelRef> { &self.0.agent_models }
}
