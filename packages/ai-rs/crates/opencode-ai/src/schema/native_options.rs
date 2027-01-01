//! Closed, typed per-provider option structs and protocol-validated provider option enums.
//!
//! Replaces untyped `native` pass-through: every supported provider option is typed and validated
//! against the target model's wire protocol. Raw wire JSON overrides use the single
//! [`crate::HttpOptions::body`] escape hatch.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{AiError, Result};
use crate::schema::options::ReasoningEffort;

fn serialize_options<T: Serialize>(options: &T) -> Map<String, Value> {
    match serde_json::to_value(options) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

#[cfg(any(
    feature = "alibaba",
    feature = "google-vertex",
    feature = "minimax",
    feature = "mistral",
    feature = "moonshot",
    feature = "venice",
    feature = "zai",
))]
pub(crate) fn deserialize_options<T: serde::de::DeserializeOwned + Default>(
    native: &Map<String, Value>,
    label: &str,
) -> Result<T> {
    if native.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_value(Value::Object(native.clone()))
        .map_err(|err| AiError::invalid_request(format!("Invalid {label} options: {err}")))
}

fn mismatch_error(option_name: &str, protocol_id: &str) -> AiError {
    AiError::invalid_request(format!(
        "{option_name} cannot be used with protocol `{protocol_id}`"
    ))
}

// =============================================================================
// Additional typed language options structs (protocols that previously lacked one)
// =============================================================================

/// Typed options for OpenAI Chat Completions and OpenAI-compatible Chat protocols.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct OpenAiChatOptions {
    /// Wire option `reasoning_effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `text_verbosity`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_verbosity: Option<String>,
    /// Wire option `service_tier`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<crate::schema::options::ServiceTier>,
    /// Wire option `metadata`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    /// Wire option `safety_identifier`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety_identifier: Option<String>,
    /// Wire option `store`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Wire option `parallel_tool_calls`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
}

impl OpenAiChatOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `reasoning_effort`.
    pub fn reasoning_effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set `text_verbosity`.
    pub fn text_verbosity(mut self, verbosity: impl Into<String>) -> Self {
        self.text_verbosity = Some(verbosity.into());
        self
    }

    /// Set `service_tier`.
    pub fn service_tier(mut self, tier: impl Into<crate::schema::options::ServiceTier>) -> Self {
        self.service_tier = Some(tier.into());
        self
    }

    /// Set `metadata`.
    pub fn metadata(mut self, metadata: BTreeMap<String, String>) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// Set `safety_identifier`.
    pub fn safety_identifier(mut self, id: impl Into<String>) -> Self {
        self.safety_identifier = Some(id.into());
        self
    }

    /// Set `store`.
    pub fn store(mut self, store: bool) -> Self {
        self.store = Some(store);
        self
    }

    /// Set `parallel_tool_calls`.
    pub fn parallel_tool_calls(mut self, parallel: bool) -> Self {
        self.parallel_tool_calls = Some(parallel);
        self
    }
}

/// Typed thinking configuration for Cohere v2 Chat (`thinking`).
#[cfg(feature = "cohere")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum CohereThinking {
    /// Typed options for `Enabled`.
    Enabled {
        /// Field `token_budget`.
        #[serde(
            rename = "tokenBudget",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        token_budget: Option<u64>,
    },
    /// Typed options for `Disabled`.
    Disabled,
}

#[cfg(feature = "cohere")]
impl CohereThinking {
    /// Set `enabled`.
    pub fn enabled(token_budget: Option<u64>) -> Self {
        Self::Enabled { token_budget }
    }

    /// Set `disabled`.
    pub fn disabled() -> Self {
        Self::Disabled
    }
}

/// Typed options for Cohere v2 Chat.
#[cfg(feature = "cohere")]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct CohereOptions {
    /// Wire option `thinking`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<CohereThinking>,
}

#[cfg(feature = "cohere")]
impl CohereOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `thinking`.
    pub fn thinking(mut self, thinking: CohereThinking) -> Self {
        self.thinking = Some(thinking);
        self
    }
}

/// Typed options for Mistral Chat.
#[cfg(any(feature = "mistral", feature = "google-vertex"))]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct MistralOptions {
    /// Wire option `safe_prompt`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safe_prompt: Option<bool>,
    /// Wire option `document_image_limit`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_image_limit: Option<u64>,
    /// Wire option `document_page_limit`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_page_limit: Option<u64>,
    /// Wire option `parallel_tool_calls`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    /// Wire option `reasoning_effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `prompt_mode`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_mode: Option<String>,
    /// Wire option `prompt_cache_key`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
}

#[cfg(any(feature = "mistral", feature = "google-vertex"))]
impl MistralOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `safe_prompt`.
    pub fn safe_prompt(mut self, enabled: bool) -> Self {
        self.safe_prompt = Some(enabled);
        self
    }

    /// Set `document_image_limit`.
    pub fn document_image_limit(mut self, limit: u64) -> Self {
        self.document_image_limit = Some(limit);
        self
    }

    /// Set `document_page_limit`.
    pub fn document_page_limit(mut self, limit: u64) -> Self {
        self.document_page_limit = Some(limit);
        self
    }

    /// Set `parallel_tool_calls`.
    pub fn parallel_tool_calls(mut self, enabled: bool) -> Self {
        self.parallel_tool_calls = Some(enabled);
        self
    }

    /// Set `reasoning_effort`.
    pub fn reasoning_effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set `prompt_mode`.
    pub fn prompt_mode(mut self, mode: impl Into<String>) -> Self {
        self.prompt_mode = Some(mode.into());
        self
    }

    /// Set `prompt_cache_key`.
    pub fn prompt_cache_key(mut self, key: impl Into<String>) -> Self {
        self.prompt_cache_key = Some(key.into());
        self
    }
}

/// Typed options for Venice Chat Completions.
#[cfg(feature = "venice")]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct VeniceOptions {
    /// Wire option `reasoning_effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `reasoning`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Value>,
    /// Wire option `venice_parameters`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub venice_parameters: Option<Value>,
    /// Wire option `prompt_cache_key`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    /// Wire option `prompt_cache_retention`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_retention: Option<String>,
    /// Wire option `parallel_tool_calls`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    /// Wire option `max_completion_tokens`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<u64>,
    /// Wire option `max_tokens`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Wire option `min_p`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_p: Option<f64>,
    /// Wire option `repetition_penalty`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repetition_penalty: Option<f64>,
    /// Wire option `stop_token_ids`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_token_ids: Option<Vec<i64>>,
    /// Wire option `logprobs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logprobs: Option<bool>,
    /// Wire option `top_logprobs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_logprobs: Option<u64>,
    /// Wire option `max_temp`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_temp: Option<f64>,
    /// Wire option `min_temp`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_temp: Option<f64>,
    /// Wire option `response_format`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<Value>,
    /// Wire option `user`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

#[cfg(feature = "venice")]
impl VeniceOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `reasoning_effort`.
    pub fn reasoning_effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set `reasoning`.
    pub fn reasoning(mut self, reasoning: Value) -> Self {
        self.reasoning = Some(reasoning);
        self
    }

    /// Set `venice_parameters`.
    pub fn venice_parameters(mut self, params: Value) -> Self {
        self.venice_parameters = Some(params);
        self
    }

    /// Set `prompt_cache_key`.
    pub fn prompt_cache_key(mut self, key: impl Into<String>) -> Self {
        self.prompt_cache_key = Some(key.into());
        self
    }

    /// Set `prompt_cache_retention`.
    pub fn prompt_cache_retention(mut self, retention: impl Into<String>) -> Self {
        self.prompt_cache_retention = Some(retention.into());
        self
    }

    /// Set `parallel_tool_calls`.
    pub fn parallel_tool_calls(mut self, enabled: bool) -> Self {
        self.parallel_tool_calls = Some(enabled);
        self
    }

    /// Set `max_completion_tokens`.
    pub fn max_completion_tokens(mut self, tokens: u64) -> Self {
        self.max_completion_tokens = Some(tokens);
        self
    }

    /// Set `max_tokens`.
    pub fn max_tokens(mut self, tokens: u64) -> Self {
        self.max_tokens = Some(tokens);
        self
    }

    /// Set `min_p`.
    pub fn min_p(mut self, min_p: f64) -> Self {
        self.min_p = Some(min_p);
        self
    }

    /// Set `repetition_penalty`.
    pub fn repetition_penalty(mut self, penalty: f64) -> Self {
        self.repetition_penalty = Some(penalty);
        self
    }

    /// Set `stop_token_ids`.
    pub fn stop_token_ids(mut self, ids: Vec<i64>) -> Self {
        self.stop_token_ids = Some(ids);
        self
    }

    /// Set `logprobs`.
    pub fn logprobs(mut self, enabled: bool) -> Self {
        self.logprobs = Some(enabled);
        self
    }

    /// Set `top_logprobs`.
    pub fn top_logprobs(mut self, top: u64) -> Self {
        self.top_logprobs = Some(top);
        self
    }

    /// Set `max_temp`.
    pub fn max_temp(mut self, temp: f64) -> Self {
        self.max_temp = Some(temp);
        self
    }

    /// Set `min_temp`.
    pub fn min_temp(mut self, temp: f64) -> Self {
        self.min_temp = Some(temp);
        self
    }

    /// Set `response_format`.
    pub fn response_format(mut self, format: Value) -> Self {
        self.response_format = Some(format);
        self
    }

    /// Set `user`.
    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }
}

/// Typed options for Alibaba Model Studio Chat Completions.
#[cfg(feature = "alibaba")]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct AlibabaChatOptions {
    /// Wire option `reasoning_effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `thinking`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    /// Wire option `enable_thinking`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_thinking: Option<bool>,
    /// Wire option `thinking_budget`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_budget: Option<i64>,
    /// Wire option `preserve_thinking`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preserve_thinking: Option<bool>,
    /// Wire option `clear_thinking`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clear_thinking: Option<bool>,
    /// Wire option `tool_stream`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_stream: Option<bool>,
    /// Wire option `parallel_tool_calls`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    /// Wire option `repetition_penalty`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repetition_penalty: Option<f64>,
    /// Wire option `enable_search`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_search: Option<bool>,
    /// Wire option `search_options`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_options: Option<Value>,
    /// Wire option `response_format`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<Value>,
}

#[cfg(feature = "alibaba")]
impl AlibabaChatOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `reasoning_effort`.
    pub fn reasoning_effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set `thinking`.
    pub fn thinking(mut self, thinking: Value) -> Self {
        self.thinking = Some(thinking);
        self
    }

    /// Set `enable_thinking`.
    pub fn enable_thinking(mut self, enabled: bool) -> Self {
        self.enable_thinking = Some(enabled);
        self
    }

    /// Set `thinking_budget`.
    pub fn thinking_budget(mut self, budget: i64) -> Self {
        self.thinking_budget = Some(budget);
        self
    }

    /// Set `preserve_thinking`.
    pub fn preserve_thinking(mut self, preserve: bool) -> Self {
        self.preserve_thinking = Some(preserve);
        self
    }

    /// Set `clear_thinking`.
    pub fn clear_thinking(mut self, clear: bool) -> Self {
        self.clear_thinking = Some(clear);
        self
    }

    /// Set `tool_stream`.
    pub fn tool_stream(mut self, enabled: bool) -> Self {
        self.tool_stream = Some(enabled);
        self
    }

    /// Set `parallel_tool_calls`.
    pub fn parallel_tool_calls(mut self, enabled: bool) -> Self {
        self.parallel_tool_calls = Some(enabled);
        self
    }

    /// Set `repetition_penalty`.
    pub fn repetition_penalty(mut self, penalty: f64) -> Self {
        self.repetition_penalty = Some(penalty);
        self
    }

    /// Set `enable_search`.
    pub fn enable_search(mut self, enabled: bool) -> Self {
        self.enable_search = Some(enabled);
        self
    }

    /// Set `search_options`.
    pub fn search_options(mut self, options: Value) -> Self {
        self.search_options = Some(options);
        self
    }

    /// Set `response_format`.
    pub fn response_format(mut self, format: Value) -> Self {
        self.response_format = Some(format);
        self
    }
}

/// Typed options for Alibaba Model Studio Responses.
#[cfg(feature = "alibaba")]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct AlibabaResponsesOptions {
    /// Wire option `reasoning_effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `store`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Wire option `enable_thinking`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_thinking: Option<bool>,
    /// Wire option `previous_response_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_response_id: Option<String>,
    /// Wire option `conversation`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation: Option<String>,
}

#[cfg(feature = "alibaba")]
impl AlibabaResponsesOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `reasoning_effort`.
    pub fn reasoning_effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set `store`.
    pub fn store(mut self, store: bool) -> Self {
        self.store = Some(store);
        self
    }

    /// Set `enable_thinking`.
    pub fn enable_thinking(mut self, enabled: bool) -> Self {
        self.enable_thinking = Some(enabled);
        self
    }

    /// Set `previous_response_id`.
    pub fn previous_response_id(mut self, id: impl Into<String>) -> Self {
        self.previous_response_id = Some(id.into());
        self
    }

    /// Set `conversation`.
    pub fn conversation(mut self, conversation: impl Into<String>) -> Self {
        self.conversation = Some(conversation.into());
        self
    }
}

/// Typed options for Z.AI and Z.AI Coding Plan Chat Completions.
#[cfg(feature = "zai")]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct ZaiChatOptions {
    /// Wire option `reasoning_effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `thinking`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    /// Wire option `tool_stream`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_stream: Option<bool>,
    /// Wire option `do_sample`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub do_sample: Option<bool>,
    /// Wire option `response_format`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<Value>,
    /// Wire option `request_id`.
    #[serde(rename = "requestID", skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Wire option `user_id`.
    #[serde(rename = "userID", skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
}

#[cfg(feature = "zai")]
impl ZaiChatOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `reasoning_effort`.
    pub fn reasoning_effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set `thinking`.
    pub fn thinking(mut self, thinking: Value) -> Self {
        self.thinking = Some(thinking);
        self
    }

    /// Set `tool_stream`.
    pub fn tool_stream(mut self, enabled: bool) -> Self {
        self.tool_stream = Some(enabled);
        self
    }

    /// Set `do_sample`.
    pub fn do_sample(mut self, enabled: bool) -> Self {
        self.do_sample = Some(enabled);
        self
    }

    /// Set `response_format`.
    pub fn response_format(mut self, format: Value) -> Self {
        self.response_format = Some(format);
        self
    }

    /// Set `request_id`.
    pub fn request_id(mut self, id: impl Into<String>) -> Self {
        self.request_id = Some(id.into());
        self
    }

    /// Set `user_id`.
    pub fn user_id(mut self, id: impl Into<String>) -> Self {
        self.user_id = Some(id.into());
        self
    }
}

/// Typed options for xAI Responses.
#[cfg(feature = "xai")]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct XaiResponsesOptions {
    /// Wire option `reasoning_effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `store`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Wire option `include`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    /// Wire option `min_p`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_p: Option<f64>,
    /// Wire option `parallel_tool_calls`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    /// Wire option `max_tool_calls`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tool_calls: Option<u64>,
    /// Wire option `metadata`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    /// Wire option `service_tier`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<crate::schema::options::ServiceTier>,
    /// Wire option `text_verbosity`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_verbosity: Option<String>,
    /// Wire option `reasoning_summary`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_summary: Option<String>,
}

#[cfg(feature = "xai")]
impl XaiResponsesOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `reasoning_effort`.
    pub fn reasoning_effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set `store`.
    pub fn store(mut self, store: bool) -> Self {
        self.store = Some(store);
        self
    }

    /// Set `include`.
    pub fn include(mut self, items: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.include = Some(items.into_iter().map(Into::into).collect());
        self
    }

    /// Set `min_p`.
    pub fn min_p(mut self, min_p: f64) -> Self {
        self.min_p = Some(min_p);
        self
    }

    /// Set `parallel_tool_calls`.
    pub fn parallel_tool_calls(mut self, enabled: bool) -> Self {
        self.parallel_tool_calls = Some(enabled);
        self
    }

    /// Set `max_tool_calls`.
    pub fn max_tool_calls(mut self, max: u64) -> Self {
        self.max_tool_calls = Some(max);
        self
    }
}

/// Typed options for OpenRouter Chat Completions and Open Responses.
#[cfg(feature = "openrouter")]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct OpenRouterOptions {
    /// Wire option `models`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
    /// Wire option `provider`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<Value>,
    /// Wire option `plugins`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<Value>>,
    /// Wire option `debug`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug: Option<Value>,
    /// Wire option `user`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Wire option `usage`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    /// Wire option `web_search_options`.
    #[serde(rename = "web_search_options", skip_serializing_if = "Option::is_none")]
    pub web_search_options: Option<Value>,
    /// Wire option `reasoning`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Value>,
    /// Wire option `reasoning_effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `service_tier`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<crate::schema::options::ServiceTier>,
    /// Wire option `text_verbosity`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_verbosity: Option<String>,
    /// Wire option `metadata`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    /// Wire option `safety_identifier`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety_identifier: Option<String>,
    /// Wire option `parallel_tool_calls`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    /// Wire option `max_tool_calls`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tool_calls: Option<u64>,
    /// Wire option `store`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Wire option `include`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
}

#[cfg(feature = "openrouter")]
impl OpenRouterOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `models`.
    pub fn models(mut self, models: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.models = Some(models.into_iter().map(Into::into).collect());
        self
    }

    /// Set `provider`.
    pub fn provider(mut self, provider: Value) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Set `plugins`.
    pub fn plugins(mut self, plugins: Vec<Value>) -> Self {
        self.plugins = Some(plugins);
        self
    }

    /// Set `debug`.
    pub fn debug(mut self, debug: Value) -> Self {
        self.debug = Some(debug);
        self
    }

    /// Set `user`.
    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }

    /// Set `usage`.
    pub fn usage(mut self, usage: Value) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Set `web_search_options`.
    pub fn web_search_options(mut self, opts: Value) -> Self {
        self.web_search_options = Some(opts);
        self
    }

    /// Set `reasoning`.
    pub fn reasoning(mut self, reasoning: Value) -> Self {
        self.reasoning = Some(reasoning);
        self
    }

    /// Set `reasoning_effort`.
    pub fn reasoning_effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set `store`.
    pub fn store(mut self, store: bool) -> Self {
        self.store = Some(store);
        self
    }
}

/// Typed options for Vercel AI Gateway (Messages, Responses, and Chat Completions).
#[cfg(feature = "vercel-ai-gateway")]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct VercelAiGatewayOptions {
    /// Wire option `gateway`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway: Option<Value>,
    /// Wire option `upstream`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<Value>,
    /// Wire option `reasoning_effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `thinking`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    /// Wire option `cache_ttl`.
    #[serde(rename = "cacheTTL", skip_serializing_if = "Option::is_none")]
    pub cache_ttl: Option<String>,
    /// Wire option `cache_anchor_items`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_anchor_items: Option<u64>,
}

#[cfg(feature = "vercel-ai-gateway")]
impl VercelAiGatewayOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `gateway`.
    pub fn gateway(mut self, gateway: Value) -> Self {
        self.gateway = Some(gateway);
        self
    }

    /// Set `upstream`.
    pub fn upstream(mut self, upstream: Value) -> Self {
        self.upstream = Some(upstream);
        self
    }

    /// Set `reasoning_effort`.
    pub fn reasoning_effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set `thinking`.
    pub fn thinking(mut self, thinking: Value) -> Self {
        self.thinking = Some(thinking);
        self
    }

    /// Set `cache_ttl`.
    pub fn cache_ttl(mut self, ttl: impl Into<String>) -> Self {
        self.cache_ttl = Some(ttl.into());
        self
    }

    /// Set `cache_anchor_items`.
    pub fn cache_anchor_items(mut self, count: u64) -> Self {
        self.cache_anchor_items = Some(count);
        self
    }
}

/// Typed options for Moonshot Chat Completions.
#[cfg(feature = "moonshot")]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct MoonshotChatOptions {
    /// Wire option `reasoning_effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `thinking`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
}

#[cfg(feature = "moonshot")]
impl MoonshotChatOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `reasoning_effort`.
    pub fn reasoning_effort(mut self, effort: impl Into<ReasoningEffort>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set `thinking`.
    pub fn thinking(mut self, thinking: Value) -> Self {
        self.thinking = Some(thinking);
        self
    }
}

/// Typed options for MiniMax Chat Completions.
#[cfg(feature = "minimax")]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct MiniMaxChatOptions {
    /// Wire option `thinking`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    /// Wire option `reasoning_split`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_split: Option<bool>,
}

#[cfg(feature = "minimax")]
impl MiniMaxChatOptions {
    /// Create a new empty options builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set `thinking`.
    pub fn thinking(mut self, thinking: Value) -> Self {
        self.thinking = Some(thinking);
        self
    }

    /// Set `reasoning_split`.
    pub fn reasoning_split(mut self, split: bool) -> Self {
        self.reasoning_split = Some(split);
        self
    }
}

// =============================================================================
// Protocol-validated NativeOptions enums
// =============================================================================

macro_rules! define_native_options {
    (@from [$($attr:meta)*] $name:ident, $variant:ident, Box<$ty:ty>) => {
        $(#[$attr])*
        impl From<$ty> for $name {
            fn from(o: $ty) -> Self {
                Self::$variant(Box::new(o))
            }
        }
    };
    (@from [$($attr:meta)*] $name:ident, $variant:ident, $ty:ty) => {
        $(#[$attr])*
        impl From<$ty> for $name {
            fn from(o: $ty) -> Self {
                Self::$variant(o)
            }
        }
    };
    (@matches $protocol_id:ident, $provider_id:ident, provider, $($expected:literal)|+) => {
        matches!($provider_id, $($expected)|+)
    };
    (@matches $protocol_id:ident, $provider_id:ident, , $($expected:literal)|+) => {
        matches!($protocol_id, $($expected)|+)
    };
    (@enum
        $(#[$meta:meta])*
        pub enum $name:ident {
            $(
                $(#[cfg($cfg:meta)])?
                $variant:ident($($payload:tt)+),
            )*
        }
    ) => {
        $(#[$meta])*
        #[non_exhaustive]
        pub enum $name {
            $(
                #[doc = concat!("Typed options for `", stringify!($variant), "`.")]
                $(#[cfg($cfg)])?
                $variant($($payload)+),
            )*
        }
    };
    // Language options: validated with `(protocol_id, provider_id)`, mismatch names `Enum::Variant`.
    (
        $(#[$meta:meta])*
        pub enum $name:ident with provider {
            $(
                $(#[cfg($cfg:meta)])?
                $variant:ident($($payload:tt)+) => $($kind:ident)? $($expected:literal)|+
            ),* $(,)?
        }
    ) => {
        define_native_options!(@enum
            $(#[$meta])*
            pub enum $name {
                $( $(#[cfg($cfg)])? $variant($($payload)+), )*
            }
        );

        impl $name {
            /// Validate that these typed provider options match the target wire protocol.
            pub(crate) fn validate_for(&self, protocol_id: &str, _provider_id: &str) -> Result<()> {
                let (valid, label) = match self {
                    $(
                        $(#[cfg($cfg)])?
                        Self::$variant(_) => (
                            define_native_options!(
                                @matches protocol_id, _provider_id, $($kind)?, $($expected)|+
                            ),
                            concat!(stringify!($name), "::", stringify!($variant)),
                        ),
                    )*
                };
                valid
                    .then_some(())
                    .ok_or_else(|| mismatch_error(label, protocol_id))
            }

            pub(crate) fn to_wire_map(&self) -> Map<String, Value> {
                match self {
                    $(
                        $(#[cfg($cfg)])?
                        Self::$variant(o) => serialize_options(o),
                    )*
                }
            }
        }

        $(
            define_native_options!(@from [$(cfg($cfg))?] $name, $variant, $($payload)+);
        )*
    };
    // Per-modality options: feature-gated, validated with `protocol_id`, mismatch names `Enum`.
    (
        $(#[doc = $doc:expr])*
        #[cfg($enum_cfg:meta)]
        #[derive($($derive:path),* $(,)?)]
        pub enum $name:ident {
            $(
                $(#[cfg($cfg:meta)])?
                $variant:ident($($payload:tt)+) => $($expected:literal)|+
            ),* $(,)?
        }
    ) => {
        define_native_options!(@enum
            $(#[doc = $doc])*
            #[cfg($enum_cfg)]
            #[derive($($derive),*)]
            pub enum $name {
                $( $(#[cfg($cfg)])? $variant($($payload)+), )*
            }
        );

        #[cfg($enum_cfg)]
        impl $name {
            pub(crate) fn validate_for(&self, protocol_id: &str) -> Result<()> {
                let valid = match self {
                    $(
                        $(#[cfg($cfg)])?
                        Self::$variant(_) => matches!(protocol_id, $($expected)|+),
                    )*
                };
                valid
                    .then_some(())
                    .ok_or_else(|| mismatch_error(stringify!($name), protocol_id))
            }

            pub(crate) fn to_wire_map(&self) -> Map<String, Value> {
                match self {
                    $(
                        $(#[cfg($cfg)])?
                        Self::$variant(o) => serialize_options(o),
                    )*
                }
            }
        }

        $(
            define_native_options!(@from [cfg($enum_cfg) $(cfg($cfg))?] $name, $variant, $($payload)+);
        )*
    };
}

define_native_options! {
    /// Closed, protocol-validated per-provider options attached to a language [`crate::TextRequest`].
    ///
    /// Construct directly from any provider options struct via `.native(...)`, for example:
    /// `TextRequest::prompt(model, "Hi").native(AnthropicOptions::new().thinking(...))`.
    /// Passing options for the wrong provider/protocol fails with [`crate::AiErrorReason::InvalidRequest`].
    #[derive(Debug, Clone, PartialEq)]
    pub enum NativeOptions with provider {
        OpenAiChat(OpenAiChatOptions) =>
            "openai-chat"
            | "digitalocean-chat"
            | "openrouter-chat"
            | "groq-chat"
            | "venice-chat"
            | "alibaba-chat"
            | "zai-chat"
            | "moonshot-chat"
            | "minimax-chat"
            | "vercel-ai-gateway-chat",
        #[cfg(any(
            feature = "openai-responses",
            feature = "openai",
            feature = "azure",
            feature = "opencode"
        ))]
        OpenAiResponses(Box<crate::protocols::openai_responses::OpenAiResponsesOptions>) =>
            "openai-responses"
            | "open-responses"
            | "openrouter-responses"
            | "xai-responses"
            | "alibaba-responses"
            | "meta-responses"
            | "vercel-ai-gateway-responses",
        #[cfg(any(
            feature = "alibaba",
            feature = "amazon-bedrock",
            feature = "anthropic",
            feature = "anthropic-compatible",
            feature = "azure",
            feature = "cloudflare-ai-gateway",
            feature = "google-vertex",
            feature = "meta",
            feature = "minimax",
            feature = "moonshot",
            feature = "opencode",
            feature = "vercel-ai-gateway",
            feature = "zai-coding-plan"
        ))]
        Anthropic(Box<crate::protocols::anthropic_messages::AnthropicOptions>) =>
            "anthropic-messages"
            | "alibaba-messages"
            | "meta-messages"
            | "zai-messages"
            | "vercel-ai-gateway-messages",
        #[cfg(feature = "google")]
        Gemini(Box<crate::protocols::gemini::GeminiOptions>) => "gemini",
        #[cfg(feature = "google")]
        GoogleInteractions(Box<crate::protocols::google_interactions::GoogleInteractionsOptions>) =>
            "google-interactions",
        #[cfg(feature = "amazon-bedrock")]
        BedrockConverse(Box<crate::protocols::bedrock_converse::BedrockConverseOptions>) =>
            "bedrock-converse",
        #[cfg(feature = "groq")]
        Groq(crate::providers::groq::GroqOptions) => "groq-chat",
        #[cfg(feature = "cohere")]
        Cohere(CohereOptions) => "cohere-chat",
        #[cfg(any(feature = "mistral", feature = "google-vertex"))]
        Mistral(MistralOptions) => "mistral-chat",
        #[cfg(feature = "venice")]
        Venice(Box<VeniceOptions>) => "venice-chat",
        #[cfg(feature = "openrouter")]
        OpenRouter(Box<OpenRouterOptions>) => "openrouter-chat" | "openrouter-responses",
        #[cfg(feature = "alibaba")]
        AlibabaChat(Box<AlibabaChatOptions>) => "alibaba-chat",
        #[cfg(feature = "alibaba")]
        AlibabaResponses(AlibabaResponsesOptions) => "alibaba-responses",
        #[cfg(feature = "zai")]
        ZaiChat(ZaiChatOptions) => "zai-chat",
        #[cfg(feature = "xai")]
        XaiResponses(Box<XaiResponsesOptions>) => "xai-responses",
        #[cfg(feature = "vercel-ai-gateway")]
        VercelAiGateway(VercelAiGatewayOptions) => provider "vercel-ai-gateway",
        #[cfg(feature = "moonshot")]
        MoonshotChat(MoonshotChatOptions) => "moonshot-chat",
        #[cfg(feature = "minimax")]
        MiniMaxChat(MiniMaxChatOptions) => "minimax-chat",
    }
}

define_native_options! {
    /// Closed, protocol-validated per-provider options for [`crate::ImageRequest`].
    #[cfg(feature = "image")]
    #[derive(Debug, Clone)]
    pub enum ImageNativeOptions {
        OpenAi(Box<crate::protocols::openai_images::OpenAiImageOptions>) => "openai-images",
        Google(Box<crate::protocols::google_images::GoogleImageOptions>) => "google-images",
        GoogleInteractions(
            Box<crate::protocols::google_interactions_images::GoogleInteractionsImageOptions>
        ) => "google-interactions-images",
        Xai(crate::protocols::xai_images::XaiImageOptions) => "xai-images",
        Alibaba(crate::protocols::alibaba_images::AlibabaImageOptions) => "alibaba-images",
        Meta(crate::protocols::meta_images::MetaImageOptions) => "meta-images",
        MiniMax(Box<crate::protocols::minimax_images::MiniMaxImageOptions>) => "minimax-images",
        Zai(crate::protocols::zai_images::ZaiImageOptions) => "zai-images",
        CloudflareWorkersAi(
            crate::protocols::cloudflare_workers_ai_images::CloudflareWorkersAiImageOptions
        ) => "cloudflare-workers-ai-images",
    }
}

define_native_options! {
    /// Closed, protocol-validated per-provider options for [`crate::VideoRequest`].
    #[cfg(feature = "video")]
    #[derive(Debug, Clone)]
    pub enum VideoNativeOptions {
        Google(Box<crate::protocols::google_interactions_video::GoogleVideoOptions>) =>
            "google-interactions-video",
        Xai(crate::protocols::xai_video::XaiVideoOptions) => "xai-video",
        MiniMax(crate::protocols::minimax_video::MiniMaxVideoOptions) => "minimax-video",
        Seedance(Box<crate::protocols::seedance_video::SeedanceVideoOptions>) => "seedance-video",
        OpenRouter(crate::protocols::openrouter_video::OpenRouterVideoOptions) =>
            "openrouter-video",
        Meta(crate::protocols::meta_video::MetaVideoOptions) => "meta-video",
        Alibaba(crate::protocols::alibaba_video::AlibabaVideoOptions) => "alibaba-video",
    }
}

define_native_options! {
    /// Closed, protocol-validated per-provider options for [`crate::SpeechRequest`].
    #[cfg(feature = "speech")]
    #[derive(Debug, Clone)]
    pub enum SpeechNativeOptions {
        OpenAi(crate::protocols::openai_speech::OpenAiSpeechOptions) => "openai-speech",
        Google(crate::protocols::google_speech::GoogleSpeechOptions) => "google-speech",
        ElevenLabs(crate::protocols::elevenlabs_speech::ElevenLabsSpeechOptions) =>
            "elevenlabs-speech",
        Cartesia(crate::protocols::cartesia_speech::CartesiaSpeechOptions) => "cartesia-speech",
        Deepgram(crate::protocols::deepgram_speech::DeepgramSpeechOptions) => "deepgram-speech",
        Xai(crate::protocols::xai_speech::XaiSpeechOptions) => "xai-speech",
    }
}

define_native_options! {
    /// Closed, protocol-validated per-provider options for [`crate::TranscriptionRequest`].
    #[cfg(feature = "transcription")]
    #[derive(Debug, Clone)]
    pub enum TranscriptionNativeOptions {
        OpenAi(crate::protocols::openai_transcription::OpenAiTranscriptionOptions) =>
            "openai-transcription",
        Google(crate::protocols::google_transcription::GoogleTranscriptionOptions) =>
            "google-transcription",
        ElevenLabs(Box<crate::protocols::elevenlabs_transcription::ElevenLabsTranscriptionOptions>) =>
            "elevenlabs-transcription",
        Deepgram(crate::protocols::deepgram_transcription::DeepgramTranscriptionOptions) =>
            "deepgram-transcription",
        AssemblyAi(crate::protocols::assemblyai_transcription::AssemblyAiTranscriptionOptions) =>
            "assemblyai-transcription",
    }
}

define_native_options! {
    /// Closed, protocol-validated per-provider options for [`crate::EmbeddingRequest`].
    #[cfg(feature = "embedding")]
    #[derive(Debug, Clone)]
    pub enum EmbeddingNativeOptions {
        OpenAi(crate::protocols::openai_embeddings::OpenAiEmbeddingOptions) => "openai-embeddings",
        Google(crate::protocols::google_embed_content::GoogleEmbeddingOptions) =>
            "google-embed-content",
        GoogleVertex(crate::protocols::google_vertex_embed_content::GoogleVertexEmbeddingOptions) =>
            "google-vertex-embed-content",
        GoogleVertexPredict(
            crate::protocols::google_vertex_predict_embeddings::GoogleVertexPredictEmbeddingOptions
        ) => "google-vertex-predict-embeddings",
    }
}

define_native_options! {
    /// Closed, protocol-validated per-provider options for [`crate::DecisionRequest`].
    #[cfg(feature = "decision")]
    #[derive(Debug, Clone)]
    pub enum DecisionNativeOptions {
        OpenAi(crate::protocols::openai_decisions::OpenAiDecisionOptions) => "openai-decisions",
        Google(crate::protocols::google_decisions::GoogleDecisionOptions) => "google-decisions",
        #[cfg(feature = "baseten")]
        Baseten(crate::providers::baseten::BasetenDecisionOptions) => "baseten-system-one",
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    #[test]
    fn openai_chat_options_accept_vercel_ai_gateway_chat() {
        let opts = NativeOptions::OpenAiChat(OpenAiChatOptions::default());
        assert!(
            opts.validate_for("vercel-ai-gateway-chat", "vercel-ai-gateway")
                .is_ok()
        );
    }
}
