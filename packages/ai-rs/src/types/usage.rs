use serde::{Deserialize, Serialize};

use super::ProviderMetadata;

/// Token usage a provider reported.
///
/// `input_tokens`, `output_tokens` and `total_tokens` are inclusive totals: input includes cached reads and writes,
/// output includes reasoning. The breakdown fields don't overlap, so consumers never subtract:
/// `non_cached_input_tokens + cache_read_input_tokens + cache_write_input_tokens = input_tokens` and
/// `reasoning_tokens <= output_tokens`. `provider_metadata` keeps the provider's raw usage payload.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    /// Effective input size of the latest model call, when reported; not a billed total.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub non_cached_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    /// USD the endpoint says it charged. `0` is authoritative (free, or covered by a subscription).
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "crate::json::optional_js_number")]
    pub cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

impl Usage {
    /// Output tokens that aren't reasoning, clamped at zero when a provider reports more reasoning than output.
    pub fn visible_output_tokens(&self) -> u64 {
        self.output_tokens.unwrap_or(0).saturating_sub(self.reasoning_tokens.unwrap_or(0))
    }
}
