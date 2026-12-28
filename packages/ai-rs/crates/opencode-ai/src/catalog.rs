//! Bundled models.dev provider catalogs (`catalog/openai.json`, `catalog/opencode.json`,
//! `catalog/anthropic.json`) synchronized via `bun run --cwd packages/ai catalog`.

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

    /// Look up `model_id` in the given `api_names` (in order), returning `(api_name, entry)` for
    /// the first matching group.
    pub fn lookup_for_apis<'a>(
        &self,
        api_names: impl IntoIterator<Item = &'a str>,
        model_id: &str,
    ) -> Option<(&'a str, &CatalogEntry)> {
        api_names.into_iter().find_map(|api_name| {
            self.apis
                .get(api_name)
                .and_then(|models| models.get(model_id))
                .map(|entry| (api_name, entry))
        })
    }

    /// Convert the first bundled catalog entry matching `api_names` into a [`ModelDefinition`]
    /// (including its default API name).
    pub fn model_definition_for_apis<'a>(
        &self,
        api_names: impl IntoIterator<Item = &'a str>,
        model_id: &str,
    ) -> Option<ModelDefinition> {
        let (api_name, entry) = self.lookup_for_apis(api_names, model_id)?;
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

    /// All distinct bundled model IDs in this catalog.
    pub fn model_ids(&self) -> Vec<&str> {
        let mut seen = std::collections::BTreeSet::new();
        self.apis
            .values()
            .flat_map(|models| models.keys().map(String::as_str))
            .filter(|id| seen.insert(*id))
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

    #[test]
    fn lookup_for_apis_restricts_to_kind_and_deduplicates_ids() {
        let cat = super::Catalog::from_json_str(
            r#"{
                "openai-decisions": { "shared": {} },
                "responses": { "shared": { "limits": { "context": 128000 } } },
                "openai-images": { "pic": {} }
            }"#,
        )
        .unwrap();

        let (api, entry) = cat
            .lookup_for_apis(["responses", "chat-completions"], "shared")
            .unwrap();
        assert_eq!(api, "responses");
        assert_eq!(entry.limits.as_ref().and_then(|l| l.context), Some(128_000));

        assert_eq!(
            cat.lookup_for_apis(["system-one", "openai-decisions"], "shared")
                .map(|(api, _)| api),
            Some("openai-decisions")
        );
        assert!(cat.lookup_for_apis(["responses"], "pic").is_none());
        assert_eq!(cat.model_ids().len(), 2);
    }
}
