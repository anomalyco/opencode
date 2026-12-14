//! Bundled models.dev provider catalogs (`catalog/openai.json`, `catalog/opencode.json`,
//! `catalog/anthropic.json`) synchronized via `packages/ai-rs/script/sync-catalog.ts`.

use std::collections::BTreeMap;

use crate::provider::ModelDefinition;
use crate::schema::options::{
    Capabilities, Compatibility, ModelCost, ModelLimits, ModelModalities,
};
use serde::{Deserialize, Serialize};

/// One model's bundled metadata from models.dev.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct CatalogEntry {
    #[serde(default)]
    pub capabilities: Capabilities,
    #[serde(default)]
    pub compatibility: Compatibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<ModelLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<ModelCost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modalities: Option<ModelModalities>,
}

/// Bundled provider catalog grouped by wire API name (`"responses"`, `"chat-completions"`, ...).
///
/// Mirrors `packages/ai/src/providers/catalog/<provider>.json` exactly.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Catalog {
    /// API name -> (model ID -> definition).
    #[serde(flatten)]
    pub apis: BTreeMap<String, BTreeMap<String, CatalogEntry>>,
}

impl Catalog {
    /// Parse a models.dev provider catalog JSON document.
    #[cfg(any(test, feature = "catalog"))]
    pub fn from_json_str(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(raw)
    }

    /// Look up `model_id` across API groups, returning `(api_name, entry)` when bundled.
    pub fn lookup(&self, model_id: &str) -> Option<(&str, &CatalogEntry)> {
        for (api_name, models) in &self.apis {
            if let Some(entry) = models.get(model_id) {
                return Some((api_name.as_str(), entry));
            }
        }
        None
    }

    /// Convert a bundled catalog entry into a [`ModelDefinition`] (including its default API name).
    pub fn model_definition(&self, model_id: &str) -> Option<ModelDefinition> {
        let (api_name, entry) = self.lookup(model_id)?;
        Some(ModelDefinition {
            api: Some(api_name.to_owned()),
            capabilities: entry.capabilities.clone(),
            compatibility: entry.compatibility.clone(),
            limits: entry.limits.clone(),
            cost: entry.cost.clone(),
            modalities: entry.modalities.clone(),
            ..ModelDefinition::default()
        })
    }

    /// All bundled model IDs in this catalog.
    pub fn model_ids(&self) -> Vec<&str> {
        self.apis
            .values()
            .flat_map(|models| models.keys().map(String::as_str))
            .collect()
    }
}

#[cfg(feature = "catalog")]
mod bundled {
    use std::sync::LazyLock;

    use super::Catalog;

    #[cfg(feature = "openai")]
    static OPENAI: LazyLock<Catalog> = LazyLock::new(|| {
        Catalog::from_json_str(include_str!("../catalog/openai.json"))
            .expect("bundled openai.json catalog is valid")
    });

    #[cfg(feature = "opencode")]
    static OPENCODE: LazyLock<Catalog> = LazyLock::new(|| {
        Catalog::from_json_str(include_str!("../catalog/opencode.json"))
            .expect("bundled opencode.json catalog is valid")
    });

    #[cfg(any(test, feature = "anthropic"))]
    static ANTHROPIC: LazyLock<Catalog> = LazyLock::new(|| {
        Catalog::from_json_str(include_str!("../catalog/anthropic.json"))
            .expect("bundled anthropic.json catalog is valid")
    });

    /// Bundled OpenAI models.dev catalog.
    #[cfg(feature = "openai")]
    pub fn openai() -> &'static Catalog {
        &OPENAI
    }

    /// Bundled OpenCode models.dev catalog.
    #[cfg(feature = "opencode")]
    pub fn opencode() -> &'static Catalog {
        &OPENCODE
    }

    /// Bundled Anthropic models.dev catalog.
    #[cfg(any(test, feature = "anthropic"))]
    pub fn anthropic() -> &'static Catalog {
        &ANTHROPIC
    }
}

#[cfg(all(feature = "catalog", feature = "anthropic"))]
pub(crate) use bundled::anthropic;
#[cfg(all(feature = "catalog", feature = "openai"))]
pub(crate) use bundled::openai;
#[cfg(all(feature = "catalog", feature = "opencode"))]
pub(crate) use bundled::opencode;

#[cfg(all(test, feature = "catalog"))]
mod tests {
    use super::bundled;

    #[test]
    fn bundled_anthropic_catalog_deserializes() {
        let cat = bundled::anthropic();
        assert!(cat.apis.contains_key("messages"));
        assert!(!cat.model_ids().is_empty());
    }
}
