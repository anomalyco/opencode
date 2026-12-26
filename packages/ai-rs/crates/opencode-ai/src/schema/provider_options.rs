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
#[non_exhaustive]
pub struct OpenAiChatOptions {
    /// Wire option `reasoning_effort`.
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `text_verbosity`.
    #[serde(
        rename = "textVerbosity",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub text_verbosity: Option<String>,
    /// Wire option `service_tier`.
    #[serde(
        rename = "serviceTier",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub service_tier: Option<crate::schema::options::ServiceTier>,
    /// Wire option `metadata`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    /// Wire option `safety_identifier`.
    #[serde(
        rename = "safetyIdentifier",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub safety_identifier: Option<String>,
    /// Wire option `store`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Wire option `parallel_tool_calls`.
    #[serde(
        rename = "parallelToolCalls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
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
#[non_exhaustive]
pub struct CohereOptions {
    /// Wire option `thinking`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
#[non_exhaustive]
pub struct MistralOptions {
    /// Wire option `safe_prompt`.
    #[serde(
        rename = "safePrompt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub safe_prompt: Option<bool>,
    /// Wire option `document_image_limit`.
    #[serde(
        rename = "documentImageLimit",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub document_image_limit: Option<u64>,
    /// Wire option `document_page_limit`.
    #[serde(
        rename = "documentPageLimit",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub document_page_limit: Option<u64>,
    /// Wire option `parallel_tool_calls`.
    #[serde(
        rename = "parallelToolCalls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub parallel_tool_calls: Option<bool>,
    /// Wire option `reasoning_effort`.
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `prompt_mode`.
    #[serde(
        rename = "promptMode",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub prompt_mode: Option<String>,
    /// Wire option `prompt_cache_key`.
    #[serde(
        rename = "promptCacheKey",
        default,
        skip_serializing_if = "Option::is_none"
    )]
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
#[non_exhaustive]
pub struct VeniceOptions {
    /// Wire option `reasoning_effort`.
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `reasoning`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Value>,
    /// Wire option `venice_parameters`.
    #[serde(
        rename = "veniceParameters",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub venice_parameters: Option<Value>,
    /// Wire option `prompt_cache_key`.
    #[serde(
        rename = "promptCacheKey",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub prompt_cache_key: Option<String>,
    /// Wire option `prompt_cache_retention`.
    #[serde(
        rename = "promptCacheRetention",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub prompt_cache_retention: Option<String>,
    /// Wire option `parallel_tool_calls`.
    #[serde(
        rename = "parallelToolCalls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub parallel_tool_calls: Option<bool>,
    /// Wire option `max_completion_tokens`.
    #[serde(
        rename = "maxCompletionTokens",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub max_completion_tokens: Option<u64>,
    /// Wire option `max_tokens`.
    #[serde(rename = "maxTokens", default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Wire option `min_p`.
    #[serde(rename = "minP", default, skip_serializing_if = "Option::is_none")]
    pub min_p: Option<f64>,
    /// Wire option `repetition_penalty`.
    #[serde(
        rename = "repetitionPenalty",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub repetition_penalty: Option<f64>,
    /// Wire option `stop_token_ids`.
    #[serde(
        rename = "stopTokenIds",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub stop_token_ids: Option<Vec<i64>>,
    /// Wire option `logprobs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logprobs: Option<bool>,
    /// Wire option `top_logprobs`.
    #[serde(
        rename = "topLogprobs",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub top_logprobs: Option<u64>,
    /// Wire option `max_temp`.
    #[serde(rename = "maxTemp", default, skip_serializing_if = "Option::is_none")]
    pub max_temp: Option<f64>,
    /// Wire option `min_temp`.
    #[serde(rename = "minTemp", default, skip_serializing_if = "Option::is_none")]
    pub min_temp: Option<f64>,
    /// Wire option `response_format`.
    #[serde(
        rename = "responseFormat",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub response_format: Option<Value>,
    /// Wire option `user`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
#[non_exhaustive]
pub struct AlibabaChatOptions {
    /// Wire option `reasoning_effort`.
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `thinking`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    /// Wire option `enable_thinking`.
    #[serde(
        rename = "enableThinking",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub enable_thinking: Option<bool>,
    /// Wire option `thinking_budget`.
    #[serde(
        rename = "thinkingBudget",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub thinking_budget: Option<i64>,
    /// Wire option `preserve_thinking`.
    #[serde(
        rename = "preserveThinking",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub preserve_thinking: Option<bool>,
    /// Wire option `clear_thinking`.
    #[serde(
        rename = "clearThinking",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub clear_thinking: Option<bool>,
    /// Wire option `tool_stream`.
    #[serde(
        rename = "toolStream",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_stream: Option<bool>,
    /// Wire option `parallel_tool_calls`.
    #[serde(
        rename = "parallelToolCalls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub parallel_tool_calls: Option<bool>,
    /// Wire option `repetition_penalty`.
    #[serde(
        rename = "repetitionPenalty",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub repetition_penalty: Option<f64>,
    /// Wire option `enable_search`.
    #[serde(
        rename = "enableSearch",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub enable_search: Option<bool>,
    /// Wire option `search_options`.
    #[serde(
        rename = "searchOptions",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub search_options: Option<Value>,
    /// Wire option `response_format`.
    #[serde(
        rename = "responseFormat",
        default,
        skip_serializing_if = "Option::is_none"
    )]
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
#[non_exhaustive]
pub struct AlibabaResponsesOptions {
    /// Wire option `reasoning_effort`.
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `store`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Wire option `enable_thinking`.
    #[serde(
        rename = "enableThinking",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub enable_thinking: Option<bool>,
    /// Wire option `previous_response_id`.
    #[serde(
        rename = "previousResponseId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub previous_response_id: Option<String>,
    /// Wire option `conversation`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
#[non_exhaustive]
pub struct ZaiChatOptions {
    /// Wire option `reasoning_effort`.
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `thinking`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    /// Wire option `tool_stream`.
    #[serde(
        rename = "toolStream",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_stream: Option<bool>,
    /// Wire option `do_sample`.
    #[serde(rename = "doSample", default, skip_serializing_if = "Option::is_none")]
    pub do_sample: Option<bool>,
    /// Wire option `response_format`.
    #[serde(
        rename = "responseFormat",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub response_format: Option<Value>,
    /// Wire option `request_id`.
    #[serde(rename = "requestID", default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Wire option `user_id`.
    #[serde(rename = "userID", default, skip_serializing_if = "Option::is_none")]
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
#[non_exhaustive]
pub struct XaiResponsesOptions {
    /// Wire option `reasoning_effort`.
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `store`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Wire option `include`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    /// Wire option `min_p`.
    #[serde(rename = "minP", default, skip_serializing_if = "Option::is_none")]
    pub min_p: Option<f64>,
    /// Wire option `parallel_tool_calls`.
    #[serde(
        rename = "parallelToolCalls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub parallel_tool_calls: Option<bool>,
    /// Wire option `max_tool_calls`.
    #[serde(
        rename = "maxToolCalls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub max_tool_calls: Option<u64>,
    /// Wire option `metadata`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    /// Wire option `service_tier`.
    #[serde(
        rename = "serviceTier",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub service_tier: Option<crate::schema::options::ServiceTier>,
    /// Wire option `text_verbosity`.
    #[serde(
        rename = "textVerbosity",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub text_verbosity: Option<String>,
    /// Wire option `reasoning_summary`.
    #[serde(
        rename = "reasoningSummary",
        default,
        skip_serializing_if = "Option::is_none"
    )]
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
#[non_exhaustive]
pub struct OpenRouterOptions {
    /// Wire option `models`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
    /// Wire option `provider`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Value>,
    /// Wire option `plugins`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<Value>>,
    /// Wire option `debug`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug: Option<Value>,
    /// Wire option `user`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Wire option `usage`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    /// Wire option `web_search_options`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search_options: Option<Value>,
    /// Wire option `reasoning`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Value>,
    /// Wire option `reasoning_effort`.
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `service_tier`.
    #[serde(
        rename = "serviceTier",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub service_tier: Option<crate::schema::options::ServiceTier>,
    /// Wire option `text_verbosity`.
    #[serde(
        rename = "textVerbosity",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub text_verbosity: Option<String>,
    /// Wire option `metadata`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    /// Wire option `safety_identifier`.
    #[serde(
        rename = "safetyIdentifier",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub safety_identifier: Option<String>,
    /// Wire option `parallel_tool_calls`.
    #[serde(
        rename = "parallelToolCalls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub parallel_tool_calls: Option<bool>,
    /// Wire option `max_tool_calls`.
    #[serde(
        rename = "maxToolCalls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub max_tool_calls: Option<u64>,
    /// Wire option `store`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// Wire option `include`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
#[non_exhaustive]
pub struct VercelAiGatewayOptions {
    /// Wire option `gateway`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<Value>,
    /// Wire option `upstream`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<Value>,
    /// Wire option `reasoning_effort`.
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `thinking`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    /// Wire option `cache_ttl`.
    #[serde(rename = "cacheTTL", default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl: Option<String>,
    /// Wire option `cache_anchor_items`.
    #[serde(
        rename = "cacheAnchorItems",
        default,
        skip_serializing_if = "Option::is_none"
    )]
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
#[non_exhaustive]
pub struct MoonshotChatOptions {
    /// Wire option `reasoning_effort`.
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Wire option `thinking`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
#[non_exhaustive]
pub struct MiniMaxChatOptions {
    /// Wire option `thinking`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    /// Wire option `reasoning_split`.
    #[serde(
        rename = "reasoningSplit",
        default,
        skip_serializing_if = "Option::is_none"
    )]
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
// Language ProviderOptions enum (protocol-validated!)
// =============================================================================

/// Closed, protocol-validated per-provider options attached to a language [`crate::Request`].
///
/// Construct directly from any provider options struct via `.provider_options(...)`, for example:
/// `Request::prompt(model, "Hi").provider_options(AnthropicOptions::new().thinking(...))`.
/// Passing options for the wrong provider/protocol fails with [`crate::AiErrorReason::InvalidRequest`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ProviderOptions {
    /// Typed options for `OpenAiChat`.
    OpenAiChat(OpenAiChatOptions),
    /// Typed options for `OpenAiResponses`.
    #[cfg(any(
        feature = "openai-responses",
        feature = "openai",
        feature = "azure",
        feature = "opencode"
    ))]
    OpenAiResponses(Box<crate::protocols::openai_responses::OpenAiResponsesOptions>),
    /// Typed options for `Anthropic`.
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
    Anthropic(Box<crate::protocols::anthropic_messages::AnthropicOptions>),
    /// Typed options for `Gemini`.
    #[cfg(feature = "google")]
    Gemini(Box<crate::protocols::gemini::GeminiOptions>),
    /// Typed options for `GoogleInteractions`.
    #[cfg(feature = "google")]
    GoogleInteractions(Box<crate::protocols::google_interactions::GoogleInteractionsOptions>),
    /// Typed options for `BedrockConverse`.
    #[cfg(feature = "amazon-bedrock")]
    BedrockConverse(Box<crate::protocols::bedrock_converse::BedrockConverseOptions>),
    /// Typed options for `Groq`.
    #[cfg(feature = "groq")]
    Groq(crate::providers::groq::GroqOptions),
    /// Typed options for `Cohere`.
    #[cfg(feature = "cohere")]
    Cohere(CohereOptions),
    /// Typed options for `Mistral`.
    #[cfg(any(feature = "mistral", feature = "google-vertex"))]
    Mistral(MistralOptions),
    /// Typed options for `Venice`.
    #[cfg(feature = "venice")]
    Venice(Box<VeniceOptions>),
    /// Typed options for `OpenRouter`.
    #[cfg(feature = "openrouter")]
    OpenRouter(Box<OpenRouterOptions>),
    /// Typed options for `AlibabaChat`.
    #[cfg(feature = "alibaba")]
    AlibabaChat(Box<AlibabaChatOptions>),
    /// Typed options for `AlibabaResponses`.
    #[cfg(feature = "alibaba")]
    AlibabaResponses(AlibabaResponsesOptions),
    /// Typed options for `ZaiChat`.
    #[cfg(feature = "zai")]
    ZaiChat(ZaiChatOptions),
    /// Typed options for `XaiResponses`.
    #[cfg(feature = "xai")]
    XaiResponses(Box<XaiResponsesOptions>),
    /// Typed options for `VercelAiGateway`.
    #[cfg(feature = "vercel-ai-gateway")]
    VercelAiGateway(VercelAiGatewayOptions),
    /// Typed options for `MoonshotChat`.
    #[cfg(feature = "moonshot")]
    MoonshotChat(MoonshotChatOptions),
    /// Typed options for `MiniMaxChat`.
    #[cfg(feature = "minimax")]
    MiniMaxChat(MiniMaxChatOptions),
}

impl ProviderOptions {
    /// Validate that these typed provider options match the target wire protocol.
    pub(crate) fn validate_for(&self, protocol_id: &str, _provider_id: &str) -> Result<()> {
        let valid = match self {
            Self::OpenAiChat(_) => matches!(
                protocol_id,
                "openai-chat"
                    | "digitalocean-chat"
                    | "openrouter-chat"
                    | "groq-chat"
                    | "venice-chat"
                    | "alibaba-chat"
                    | "zai-chat"
                    | "moonshot-chat"
                    | "minimax-chat"
                    | "vercel-ai-gateway-chat"
            ),
            #[cfg(any(
                feature = "openai-responses",
                feature = "openai",
                feature = "azure",
                feature = "opencode"
            ))]
            Self::OpenAiResponses(_) => matches!(
                protocol_id,
                "openai-responses"
                    | "open-responses"
                    | "openrouter-responses"
                    | "xai-responses"
                    | "alibaba-responses"
                    | "meta-responses"
                    | "vercel-ai-gateway-responses"
            ),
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
            Self::Anthropic(_) => matches!(
                protocol_id,
                "anthropic-messages"
                    | "alibaba-messages"
                    | "meta-messages"
                    | "zai-messages"
                    | "vercel-ai-gateway-messages"
            ),
            #[cfg(feature = "google")]
            Self::Gemini(_) => protocol_id == "gemini",
            #[cfg(feature = "google")]
            Self::GoogleInteractions(_) => protocol_id == "google-interactions",
            #[cfg(feature = "amazon-bedrock")]
            Self::BedrockConverse(_) => protocol_id == "bedrock-converse",
            #[cfg(feature = "groq")]
            Self::Groq(_) => protocol_id == "groq-chat",
            #[cfg(feature = "cohere")]
            Self::Cohere(_) => protocol_id == "cohere-chat",
            #[cfg(any(feature = "mistral", feature = "google-vertex"))]
            Self::Mistral(_) => protocol_id == "mistral-chat",
            #[cfg(feature = "venice")]
            Self::Venice(_) => protocol_id == "venice-chat",
            #[cfg(feature = "openrouter")]
            Self::OpenRouter(_) => {
                matches!(protocol_id, "openrouter-chat" | "openrouter-responses")
            }
            #[cfg(feature = "alibaba")]
            Self::AlibabaChat(_) => protocol_id == "alibaba-chat",
            #[cfg(feature = "alibaba")]
            Self::AlibabaResponses(_) => protocol_id == "alibaba-responses",
            #[cfg(feature = "zai")]
            Self::ZaiChat(_) => protocol_id == "zai-chat",
            #[cfg(feature = "xai")]
            Self::XaiResponses(_) => protocol_id == "xai-responses",
            #[cfg(feature = "vercel-ai-gateway")]
            Self::VercelAiGateway(_) => _provider_id == "vercel-ai-gateway",
            #[cfg(feature = "moonshot")]
            Self::MoonshotChat(_) => protocol_id == "moonshot-chat",
            #[cfg(feature = "minimax")]
            Self::MiniMaxChat(_) => protocol_id == "minimax-chat",
        };
        if valid {
            return Ok(());
        }
        Err(mismatch_error(self.variant_name(), protocol_id))
    }

    fn variant_name(&self) -> &'static str {
        match self {
            Self::OpenAiChat(_) => "ProviderOptions::OpenAiChat",
            #[cfg(any(
                feature = "openai-responses",
                feature = "openai",
                feature = "azure",
                feature = "opencode"
            ))]
            Self::OpenAiResponses(_) => "ProviderOptions::OpenAiResponses",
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
            Self::Anthropic(_) => "ProviderOptions::Anthropic",
            #[cfg(feature = "google")]
            Self::Gemini(_) => "ProviderOptions::Gemini",
            #[cfg(feature = "google")]
            Self::GoogleInteractions(_) => "ProviderOptions::GoogleInteractions",
            #[cfg(feature = "amazon-bedrock")]
            Self::BedrockConverse(_) => "ProviderOptions::BedrockConverse",
            #[cfg(feature = "groq")]
            Self::Groq(_) => "ProviderOptions::Groq",
            #[cfg(feature = "cohere")]
            Self::Cohere(_) => "ProviderOptions::Cohere",
            #[cfg(any(feature = "mistral", feature = "google-vertex"))]
            Self::Mistral(_) => "ProviderOptions::Mistral",
            #[cfg(feature = "venice")]
            Self::Venice(_) => "ProviderOptions::Venice",
            #[cfg(feature = "openrouter")]
            Self::OpenRouter(_) => "ProviderOptions::OpenRouter",
            #[cfg(feature = "alibaba")]
            Self::AlibabaChat(_) => "ProviderOptions::AlibabaChat",
            #[cfg(feature = "alibaba")]
            Self::AlibabaResponses(_) => "ProviderOptions::AlibabaResponses",
            #[cfg(feature = "zai")]
            Self::ZaiChat(_) => "ProviderOptions::ZaiChat",
            #[cfg(feature = "xai")]
            Self::XaiResponses(_) => "ProviderOptions::XaiResponses",
            #[cfg(feature = "vercel-ai-gateway")]
            Self::VercelAiGateway(_) => "ProviderOptions::VercelAiGateway",
            #[cfg(feature = "moonshot")]
            Self::MoonshotChat(_) => "ProviderOptions::MoonshotChat",
            #[cfg(feature = "minimax")]
            Self::MiniMaxChat(_) => "ProviderOptions::MiniMaxChat",
        }
    }

    pub(crate) fn to_wire_map(&self) -> Map<String, Value> {
        match self {
            Self::OpenAiChat(o) => serialize_options(o),
            #[cfg(any(
                feature = "openai-responses",
                feature = "openai",
                feature = "azure",
                feature = "opencode"
            ))]
            Self::OpenAiResponses(o) => serialize_options(o.as_ref()),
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
            Self::Anthropic(o) => serialize_options(o.as_ref()),
            #[cfg(feature = "google")]
            Self::Gemini(o) => serialize_options(o.as_ref()),
            #[cfg(feature = "google")]
            Self::GoogleInteractions(o) => serialize_options(o.as_ref()),
            #[cfg(feature = "amazon-bedrock")]
            Self::BedrockConverse(o) => serialize_options(o.as_ref()),
            #[cfg(feature = "groq")]
            Self::Groq(o) => serialize_options(o),
            #[cfg(feature = "cohere")]
            Self::Cohere(o) => serialize_options(o),
            #[cfg(any(feature = "mistral", feature = "google-vertex"))]
            Self::Mistral(o) => serialize_options(o),
            #[cfg(feature = "venice")]
            Self::Venice(o) => serialize_options(o.as_ref()),
            #[cfg(feature = "openrouter")]
            Self::OpenRouter(o) => serialize_options(o.as_ref()),
            #[cfg(feature = "alibaba")]
            Self::AlibabaChat(o) => serialize_options(o.as_ref()),
            #[cfg(feature = "alibaba")]
            Self::AlibabaResponses(o) => serialize_options(o),
            #[cfg(feature = "zai")]
            Self::ZaiChat(o) => serialize_options(o),
            #[cfg(feature = "xai")]
            Self::XaiResponses(o) => serialize_options(o.as_ref()),
            #[cfg(feature = "vercel-ai-gateway")]
            Self::VercelAiGateway(o) => serialize_options(o),
            #[cfg(feature = "moonshot")]
            Self::MoonshotChat(o) => serialize_options(o),
            #[cfg(feature = "minimax")]
            Self::MiniMaxChat(o) => serialize_options(o),
        }
    }
}

impl From<OpenAiChatOptions> for ProviderOptions {
    fn from(o: OpenAiChatOptions) -> Self {
        Self::OpenAiChat(o)
    }
}
#[cfg(any(
    feature = "openai-responses",
    feature = "openai",
    feature = "azure",
    feature = "opencode"
))]
impl From<crate::protocols::openai_responses::OpenAiResponsesOptions> for ProviderOptions {
    fn from(o: crate::protocols::openai_responses::OpenAiResponsesOptions) -> Self {
        Self::OpenAiResponses(Box::new(o))
    }
}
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
impl From<crate::protocols::anthropic_messages::AnthropicOptions> for ProviderOptions {
    fn from(o: crate::protocols::anthropic_messages::AnthropicOptions) -> Self {
        Self::Anthropic(Box::new(o))
    }
}
#[cfg(feature = "google")]
impl From<crate::protocols::gemini::GeminiOptions> for ProviderOptions {
    fn from(o: crate::protocols::gemini::GeminiOptions) -> Self {
        Self::Gemini(Box::new(o))
    }
}
#[cfg(feature = "google")]
impl From<crate::protocols::google_interactions::GoogleInteractionsOptions> for ProviderOptions {
    fn from(o: crate::protocols::google_interactions::GoogleInteractionsOptions) -> Self {
        Self::GoogleInteractions(Box::new(o))
    }
}
#[cfg(feature = "amazon-bedrock")]
impl From<crate::protocols::bedrock_converse::BedrockConverseOptions> for ProviderOptions {
    fn from(o: crate::protocols::bedrock_converse::BedrockConverseOptions) -> Self {
        Self::BedrockConverse(Box::new(o))
    }
}
#[cfg(feature = "groq")]
impl From<crate::providers::groq::GroqOptions> for ProviderOptions {
    fn from(o: crate::providers::groq::GroqOptions) -> Self {
        Self::Groq(o)
    }
}
#[cfg(feature = "cohere")]
impl From<CohereOptions> for ProviderOptions {
    fn from(o: CohereOptions) -> Self {
        Self::Cohere(o)
    }
}
#[cfg(any(feature = "mistral", feature = "google-vertex"))]
impl From<MistralOptions> for ProviderOptions {
    fn from(o: MistralOptions) -> Self {
        Self::Mistral(o)
    }
}
#[cfg(feature = "venice")]
impl From<VeniceOptions> for ProviderOptions {
    fn from(o: VeniceOptions) -> Self {
        Self::Venice(Box::new(o))
    }
}
#[cfg(feature = "openrouter")]
impl From<OpenRouterOptions> for ProviderOptions {
    fn from(o: OpenRouterOptions) -> Self {
        Self::OpenRouter(Box::new(o))
    }
}
#[cfg(feature = "alibaba")]
impl From<AlibabaChatOptions> for ProviderOptions {
    fn from(o: AlibabaChatOptions) -> Self {
        Self::AlibabaChat(Box::new(o))
    }
}
#[cfg(feature = "alibaba")]
impl From<AlibabaResponsesOptions> for ProviderOptions {
    fn from(o: AlibabaResponsesOptions) -> Self {
        Self::AlibabaResponses(o)
    }
}
#[cfg(feature = "zai")]
impl From<ZaiChatOptions> for ProviderOptions {
    fn from(o: ZaiChatOptions) -> Self {
        Self::ZaiChat(o)
    }
}
#[cfg(feature = "xai")]
impl From<XaiResponsesOptions> for ProviderOptions {
    fn from(o: XaiResponsesOptions) -> Self {
        Self::XaiResponses(Box::new(o))
    }
}
#[cfg(feature = "vercel-ai-gateway")]
impl From<VercelAiGatewayOptions> for ProviderOptions {
    fn from(o: VercelAiGatewayOptions) -> Self {
        Self::VercelAiGateway(o)
    }
}
#[cfg(feature = "moonshot")]
impl From<MoonshotChatOptions> for ProviderOptions {
    fn from(o: MoonshotChatOptions) -> Self {
        Self::MoonshotChat(o)
    }
}
#[cfg(feature = "minimax")]
impl From<MiniMaxChatOptions> for ProviderOptions {
    fn from(o: MiniMaxChatOptions) -> Self {
        Self::MiniMaxChat(o)
    }
}

// =============================================================================
// Per-modality typed ProviderOptions enums
// =============================================================================

/// Closed, protocol-validated per-provider options for [`crate::ImageRequest`].
#[cfg(feature = "image")]
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ImageProviderOptions {
    /// Typed options for `OpenAi`.
    OpenAi(Box<crate::protocols::openai_images::OpenAiImageOptions>),
    /// Typed options for `Google`.
    Google(Box<crate::protocols::google_images::GoogleImageOptions>),
    /// Typed options for `GoogleInteractions`.
    GoogleInteractions(
        Box<crate::protocols::google_interactions_images::GoogleInteractionsImageOptions>,
    ),
    /// Typed options for `Xai`.
    Xai(crate::protocols::xai_images::XaiImageOptions),
    /// Typed options for `Alibaba`.
    Alibaba(crate::protocols::alibaba_images::AlibabaImageOptions),
    /// Typed options for `Meta`.
    Meta(crate::protocols::meta_images::MetaImageOptions),
    /// Typed options for `MiniMax`.
    MiniMax(Box<crate::protocols::minimax_images::MiniMaxImageOptions>),
    /// Typed options for `Zai`.
    Zai(crate::protocols::zai_images::ZaiImageOptions),
    /// Typed options for `CloudflareWorkersAi`.
    CloudflareWorkersAi(
        crate::protocols::cloudflare_workers_ai_images::CloudflareWorkersAiImageOptions,
    ),
}

#[cfg(feature = "image")]
impl ImageProviderOptions {
    pub(crate) fn validate_for(&self, protocol_id: &str) -> Result<()> {
        let valid = match self {
            Self::OpenAi(_) => protocol_id == "openai-images",
            Self::Google(_) => protocol_id == "google-images",
            Self::GoogleInteractions(_) => protocol_id == "google-interactions-images",
            Self::Xai(_) => protocol_id == "xai-images",
            Self::Alibaba(_) => protocol_id == "alibaba-images",
            Self::Meta(_) => protocol_id == "meta-images",
            Self::MiniMax(_) => protocol_id == "minimax-images",
            Self::Zai(_) => protocol_id == "zai-images",
            Self::CloudflareWorkersAi(_) => protocol_id == "cloudflare-workers-ai-images",
        };
        if valid {
            return Ok(());
        }
        Err(mismatch_error("ImageProviderOptions", protocol_id))
    }

    pub(crate) fn to_wire_map(&self) -> Map<String, Value> {
        match self {
            Self::OpenAi(o) => serialize_options(o.as_ref()),
            Self::Google(o) => serialize_options(o.as_ref()),
            Self::GoogleInteractions(o) => serialize_options(o.as_ref()),
            Self::Xai(o) => serialize_options(o),
            Self::Alibaba(o) => serialize_options(o),
            Self::Meta(o) => serialize_options(o),
            Self::MiniMax(o) => serialize_options(o.as_ref()),
            Self::Zai(o) => serialize_options(o),
            Self::CloudflareWorkersAi(o) => serialize_options(o),
        }
    }
}

#[cfg(feature = "image")]
impl From<crate::protocols::openai_images::OpenAiImageOptions> for ImageProviderOptions {
    fn from(o: crate::protocols::openai_images::OpenAiImageOptions) -> Self {
        Self::OpenAi(Box::new(o))
    }
}
#[cfg(feature = "image")]
impl From<crate::protocols::google_images::GoogleImageOptions> for ImageProviderOptions {
    fn from(o: crate::protocols::google_images::GoogleImageOptions) -> Self {
        Self::Google(Box::new(o))
    }
}
#[cfg(feature = "image")]
impl From<crate::protocols::google_interactions_images::GoogleInteractionsImageOptions>
    for ImageProviderOptions
{
    fn from(
        o: crate::protocols::google_interactions_images::GoogleInteractionsImageOptions,
    ) -> Self {
        Self::GoogleInteractions(Box::new(o))
    }
}
#[cfg(feature = "image")]
impl From<crate::protocols::xai_images::XaiImageOptions> for ImageProviderOptions {
    fn from(o: crate::protocols::xai_images::XaiImageOptions) -> Self {
        Self::Xai(o)
    }
}
#[cfg(feature = "image")]
impl From<crate::protocols::alibaba_images::AlibabaImageOptions> for ImageProviderOptions {
    fn from(o: crate::protocols::alibaba_images::AlibabaImageOptions) -> Self {
        Self::Alibaba(o)
    }
}
#[cfg(feature = "image")]
impl From<crate::protocols::meta_images::MetaImageOptions> for ImageProviderOptions {
    fn from(o: crate::protocols::meta_images::MetaImageOptions) -> Self {
        Self::Meta(o)
    }
}
#[cfg(feature = "image")]
impl From<crate::protocols::minimax_images::MiniMaxImageOptions> for ImageProviderOptions {
    fn from(o: crate::protocols::minimax_images::MiniMaxImageOptions) -> Self {
        Self::MiniMax(Box::new(o))
    }
}
#[cfg(feature = "image")]
impl From<crate::protocols::zai_images::ZaiImageOptions> for ImageProviderOptions {
    fn from(o: crate::protocols::zai_images::ZaiImageOptions) -> Self {
        Self::Zai(o)
    }
}
#[cfg(feature = "image")]
impl From<crate::protocols::cloudflare_workers_ai_images::CloudflareWorkersAiImageOptions>
    for ImageProviderOptions
{
    fn from(
        o: crate::protocols::cloudflare_workers_ai_images::CloudflareWorkersAiImageOptions,
    ) -> Self {
        Self::CloudflareWorkersAi(o)
    }
}

/// Closed, protocol-validated per-provider options for [`crate::VideoRequest`].
#[cfg(feature = "video")]
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum VideoProviderOptions {
    /// Typed options for `Google`.
    Google(Box<crate::protocols::google_interactions_video::GoogleVideoOptions>),
    /// Typed options for `Xai`.
    Xai(crate::protocols::xai_video::XaiVideoOptions),
    /// Typed options for `MiniMax`.
    MiniMax(crate::protocols::minimax_video::MiniMaxVideoOptions),
    /// Typed options for `Seedance`.
    Seedance(Box<crate::protocols::seedance_video::SeedanceVideoOptions>),
    /// Typed options for `OpenRouter`.
    OpenRouter(crate::protocols::openrouter_video::OpenRouterVideoOptions),
    /// Typed options for `Meta`.
    Meta(crate::protocols::meta_video::MetaVideoOptions),
}

#[cfg(feature = "video")]
impl VideoProviderOptions {
    pub(crate) fn validate_for(&self, protocol_id: &str) -> Result<()> {
        let valid = match self {
            Self::Google(_) => protocol_id == "google-interactions-video",
            Self::Xai(_) => protocol_id == "xai-video",
            Self::MiniMax(_) => protocol_id == "minimax-video",
            Self::Seedance(_) => protocol_id == "seedance-video",
            Self::OpenRouter(_) => protocol_id == "openrouter-video",
            Self::Meta(_) => protocol_id == "meta-video",
        };
        if valid {
            return Ok(());
        }
        Err(mismatch_error("VideoProviderOptions", protocol_id))
    }

    pub(crate) fn to_wire_map(&self) -> Map<String, Value> {
        match self {
            Self::Google(o) => serialize_options(o.as_ref()),
            Self::Xai(o) => serialize_options(o),
            Self::MiniMax(o) => serialize_options(o),
            Self::Seedance(o) => serialize_options(o.as_ref()),
            Self::OpenRouter(o) => serialize_options(o),
            Self::Meta(o) => serialize_options(o),
        }
    }
}

#[cfg(feature = "video")]
impl From<crate::protocols::google_interactions_video::GoogleVideoOptions>
    for VideoProviderOptions
{
    fn from(o: crate::protocols::google_interactions_video::GoogleVideoOptions) -> Self {
        Self::Google(Box::new(o))
    }
}
#[cfg(feature = "video")]
impl From<crate::protocols::xai_video::XaiVideoOptions> for VideoProviderOptions {
    fn from(o: crate::protocols::xai_video::XaiVideoOptions) -> Self {
        Self::Xai(o)
    }
}
#[cfg(feature = "video")]
impl From<crate::protocols::minimax_video::MiniMaxVideoOptions> for VideoProviderOptions {
    fn from(o: crate::protocols::minimax_video::MiniMaxVideoOptions) -> Self {
        Self::MiniMax(o)
    }
}
#[cfg(feature = "video")]
impl From<crate::protocols::seedance_video::SeedanceVideoOptions> for VideoProviderOptions {
    fn from(o: crate::protocols::seedance_video::SeedanceVideoOptions) -> Self {
        Self::Seedance(Box::new(o))
    }
}
#[cfg(feature = "video")]
impl From<crate::protocols::openrouter_video::OpenRouterVideoOptions> for VideoProviderOptions {
    fn from(o: crate::protocols::openrouter_video::OpenRouterVideoOptions) -> Self {
        Self::OpenRouter(o)
    }
}
#[cfg(feature = "video")]
impl From<crate::protocols::meta_video::MetaVideoOptions> for VideoProviderOptions {
    fn from(o: crate::protocols::meta_video::MetaVideoOptions) -> Self {
        Self::Meta(o)
    }
}

/// Closed, protocol-validated per-provider options for [`crate::SpeechRequest`].
#[cfg(feature = "speech")]
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum SpeechProviderOptions {
    /// Typed options for `OpenAi`.
    OpenAi(crate::protocols::openai_speech::OpenAiSpeechOptions),
    /// Typed options for `Google`.
    Google(crate::protocols::google_speech::GoogleSpeechOptions),
    /// Typed options for `ElevenLabs`.
    ElevenLabs(crate::protocols::elevenlabs_speech::ElevenLabsSpeechOptions),
    /// Typed options for `Cartesia`.
    Cartesia(crate::protocols::cartesia_speech::CartesiaSpeechOptions),
    /// Typed options for `Deepgram`.
    Deepgram(crate::protocols::deepgram_speech::DeepgramSpeechOptions),
    /// Typed options for `Xai`.
    Xai(crate::protocols::xai_speech::XaiSpeechOptions),
}

#[cfg(feature = "speech")]
impl SpeechProviderOptions {
    pub(crate) fn validate_for(&self, protocol_id: &str) -> Result<()> {
        let valid = match self {
            Self::OpenAi(_) => protocol_id == "openai-speech",
            Self::Google(_) => protocol_id == "google-speech",
            Self::ElevenLabs(_) => protocol_id == "elevenlabs-speech",
            Self::Cartesia(_) => protocol_id == "cartesia-speech",
            Self::Deepgram(_) => protocol_id == "deepgram-speech",
            Self::Xai(_) => protocol_id == "xai-speech",
        };
        if valid {
            return Ok(());
        }
        Err(mismatch_error("SpeechProviderOptions", protocol_id))
    }

    pub(crate) fn to_wire_map(&self) -> Map<String, Value> {
        match self {
            Self::OpenAi(o) => serialize_options(o),
            Self::Google(o) => serialize_options(o),
            Self::ElevenLabs(o) => serialize_options(o),
            Self::Cartesia(o) => serialize_options(o),
            Self::Deepgram(o) => serialize_options(o),
            Self::Xai(o) => serialize_options(o),
        }
    }
}

#[cfg(feature = "speech")]
impl From<crate::protocols::openai_speech::OpenAiSpeechOptions> for SpeechProviderOptions {
    fn from(o: crate::protocols::openai_speech::OpenAiSpeechOptions) -> Self {
        Self::OpenAi(o)
    }
}
#[cfg(feature = "speech")]
impl From<crate::protocols::google_speech::GoogleSpeechOptions> for SpeechProviderOptions {
    fn from(o: crate::protocols::google_speech::GoogleSpeechOptions) -> Self {
        Self::Google(o)
    }
}
#[cfg(feature = "speech")]
impl From<crate::protocols::elevenlabs_speech::ElevenLabsSpeechOptions> for SpeechProviderOptions {
    fn from(o: crate::protocols::elevenlabs_speech::ElevenLabsSpeechOptions) -> Self {
        Self::ElevenLabs(o)
    }
}
#[cfg(feature = "speech")]
impl From<crate::protocols::cartesia_speech::CartesiaSpeechOptions> for SpeechProviderOptions {
    fn from(o: crate::protocols::cartesia_speech::CartesiaSpeechOptions) -> Self {
        Self::Cartesia(o)
    }
}
#[cfg(feature = "speech")]
impl From<crate::protocols::deepgram_speech::DeepgramSpeechOptions> for SpeechProviderOptions {
    fn from(o: crate::protocols::deepgram_speech::DeepgramSpeechOptions) -> Self {
        Self::Deepgram(o)
    }
}
#[cfg(feature = "speech")]
impl From<crate::protocols::xai_speech::XaiSpeechOptions> for SpeechProviderOptions {
    fn from(o: crate::protocols::xai_speech::XaiSpeechOptions) -> Self {
        Self::Xai(o)
    }
}

/// Closed, protocol-validated per-provider options for [`crate::TranscriptionRequest`].
#[cfg(feature = "transcription")]
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum TranscriptionProviderOptions {
    /// Typed options for `OpenAi`.
    OpenAi(crate::protocols::openai_transcription::OpenAiTranscriptionOptions),
    /// Typed options for `Google`.
    Google(crate::protocols::google_transcription::GoogleTranscriptionOptions),
    /// Typed options for `ElevenLabs`.
    ElevenLabs(Box<crate::protocols::elevenlabs_transcription::ElevenLabsTranscriptionOptions>),
    /// Typed options for `Deepgram`.
    Deepgram(crate::protocols::deepgram_transcription::DeepgramTranscriptionOptions),
    /// Typed options for `AssemblyAi`.
    AssemblyAi(crate::protocols::assemblyai_transcription::AssemblyAiTranscriptionOptions),
}

#[cfg(feature = "transcription")]
impl TranscriptionProviderOptions {
    pub(crate) fn validate_for(&self, protocol_id: &str) -> Result<()> {
        let valid = match self {
            Self::OpenAi(_) => protocol_id == "openai-transcription",
            Self::Google(_) => protocol_id == "google-transcription",
            Self::ElevenLabs(_) => protocol_id == "elevenlabs-transcription",
            Self::Deepgram(_) => protocol_id == "deepgram-transcription",
            Self::AssemblyAi(_) => protocol_id == "assemblyai-transcription",
        };
        if valid {
            return Ok(());
        }
        Err(mismatch_error("TranscriptionProviderOptions", protocol_id))
    }

    pub(crate) fn to_wire_map(&self) -> Map<String, Value> {
        match self {
            Self::OpenAi(o) => serialize_options(o),
            Self::Google(o) => serialize_options(o),
            Self::ElevenLabs(o) => serialize_options(o.as_ref()),
            Self::Deepgram(o) => serialize_options(o),
            Self::AssemblyAi(o) => serialize_options(o),
        }
    }
}

#[cfg(feature = "transcription")]
impl From<crate::protocols::openai_transcription::OpenAiTranscriptionOptions>
    for TranscriptionProviderOptions
{
    fn from(o: crate::protocols::openai_transcription::OpenAiTranscriptionOptions) -> Self {
        Self::OpenAi(o)
    }
}
#[cfg(feature = "transcription")]
impl From<crate::protocols::google_transcription::GoogleTranscriptionOptions>
    for TranscriptionProviderOptions
{
    fn from(o: crate::protocols::google_transcription::GoogleTranscriptionOptions) -> Self {
        Self::Google(o)
    }
}
#[cfg(feature = "transcription")]
impl From<crate::protocols::elevenlabs_transcription::ElevenLabsTranscriptionOptions>
    for TranscriptionProviderOptions
{
    fn from(o: crate::protocols::elevenlabs_transcription::ElevenLabsTranscriptionOptions) -> Self {
        Self::ElevenLabs(Box::new(o))
    }
}
#[cfg(feature = "transcription")]
impl From<crate::protocols::deepgram_transcription::DeepgramTranscriptionOptions>
    for TranscriptionProviderOptions
{
    fn from(o: crate::protocols::deepgram_transcription::DeepgramTranscriptionOptions) -> Self {
        Self::Deepgram(o)
    }
}
#[cfg(feature = "transcription")]
impl From<crate::protocols::assemblyai_transcription::AssemblyAiTranscriptionOptions>
    for TranscriptionProviderOptions
{
    fn from(o: crate::protocols::assemblyai_transcription::AssemblyAiTranscriptionOptions) -> Self {
        Self::AssemblyAi(o)
    }
}

/// Closed, protocol-validated per-provider options for [`crate::EmbeddingRequest`].
#[cfg(feature = "embedding")]
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum EmbeddingProviderOptions {
    /// Typed options for `OpenAi`.
    OpenAi(crate::protocols::openai_embeddings::OpenAiEmbeddingOptions),
    /// Typed options for `Google`.
    Google(crate::protocols::google_embed_content::GoogleEmbeddingOptions),
    /// Typed options for `GoogleVertex`.
    GoogleVertex(crate::protocols::google_vertex_embed_content::GoogleVertexEmbeddingOptions),
    /// Typed options for `GoogleVertexPredict`.
    GoogleVertexPredict(
        crate::protocols::google_vertex_predict_embeddings::GoogleVertexPredictEmbeddingOptions,
    ),
}

#[cfg(feature = "embedding")]
impl EmbeddingProviderOptions {
    pub(crate) fn validate_for(&self, protocol_id: &str) -> Result<()> {
        let valid = match self {
            Self::OpenAi(_) => protocol_id == "openai-embeddings",
            Self::Google(_) => protocol_id == "google-embed-content",
            Self::GoogleVertex(_) => protocol_id == "google-vertex-embed-content",
            Self::GoogleVertexPredict(_) => protocol_id == "google-vertex-predict-embeddings",
        };
        if valid {
            return Ok(());
        }
        Err(mismatch_error("EmbeddingProviderOptions", protocol_id))
    }

    pub(crate) fn to_wire_map(&self) -> Map<String, Value> {
        match self {
            Self::OpenAi(o) => serialize_options(o),
            Self::Google(o) => serialize_options(o),
            Self::GoogleVertex(o) => serialize_options(o),
            Self::GoogleVertexPredict(o) => serialize_options(o),
        }
    }
}

#[cfg(feature = "embedding")]
impl From<crate::protocols::openai_embeddings::OpenAiEmbeddingOptions>
    for EmbeddingProviderOptions
{
    fn from(o: crate::protocols::openai_embeddings::OpenAiEmbeddingOptions) -> Self {
        Self::OpenAi(o)
    }
}
#[cfg(feature = "embedding")]
impl From<crate::protocols::google_embed_content::GoogleEmbeddingOptions>
    for EmbeddingProviderOptions
{
    fn from(o: crate::protocols::google_embed_content::GoogleEmbeddingOptions) -> Self {
        Self::Google(o)
    }
}
#[cfg(feature = "embedding")]
impl From<crate::protocols::google_vertex_embed_content::GoogleVertexEmbeddingOptions>
    for EmbeddingProviderOptions
{
    fn from(
        o: crate::protocols::google_vertex_embed_content::GoogleVertexEmbeddingOptions,
    ) -> Self {
        Self::GoogleVertex(o)
    }
}
#[cfg(feature = "embedding")]
impl From<crate::protocols::google_vertex_predict_embeddings::GoogleVertexPredictEmbeddingOptions>
    for EmbeddingProviderOptions
{
    fn from(
        o: crate::protocols::google_vertex_predict_embeddings::GoogleVertexPredictEmbeddingOptions,
    ) -> Self {
        Self::GoogleVertexPredict(o)
    }
}

/// Closed, protocol-validated per-provider options for [`crate::DecisionRequest`].
#[cfg(feature = "decision")]
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum DecisionProviderOptions {
    /// Typed options for `OpenAi`.
    OpenAi(crate::protocols::openai_decisions::OpenAiDecisionOptions),
    /// Typed options for `Google`.
    Google(crate::protocols::google_decisions::GoogleDecisionOptions),
    /// Typed options for `Baseten`.
    #[cfg(feature = "baseten")]
    Baseten(crate::providers::baseten::BasetenDecisionOptions),
}

#[cfg(feature = "decision")]
impl DecisionProviderOptions {
    pub(crate) fn validate_for(&self, protocol_id: &str) -> Result<()> {
        let valid = match self {
            Self::OpenAi(_) => protocol_id == "openai-decisions",
            Self::Google(_) => protocol_id == "google-decisions",
            #[cfg(feature = "baseten")]
            Self::Baseten(_) => protocol_id == "baseten-system-one",
        };
        if valid {
            return Ok(());
        }
        Err(mismatch_error("DecisionProviderOptions", protocol_id))
    }

    pub(crate) fn to_wire_map(&self) -> Map<String, Value> {
        match self {
            Self::OpenAi(o) => serialize_options(o),
            Self::Google(o) => serialize_options(o),
            #[cfg(feature = "baseten")]
            Self::Baseten(o) => serialize_options(o),
        }
    }
}

#[cfg(feature = "decision")]
impl From<crate::protocols::openai_decisions::OpenAiDecisionOptions> for DecisionProviderOptions {
    fn from(o: crate::protocols::openai_decisions::OpenAiDecisionOptions) -> Self {
        Self::OpenAi(o)
    }
}
#[cfg(feature = "decision")]
impl From<crate::protocols::google_decisions::GoogleDecisionOptions> for DecisionProviderOptions {
    fn from(o: crate::protocols::google_decisions::GoogleDecisionOptions) -> Self {
        Self::Google(o)
    }
}
#[cfg(all(feature = "decision", feature = "baseten"))]
impl From<crate::providers::baseten::BasetenDecisionOptions> for DecisionProviderOptions {
    fn from(o: crate::providers::baseten::BasetenDecisionOptions) -> Self {
        Self::Baseten(o)
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    #[test]
    fn openai_chat_options_accept_vercel_ai_gateway_chat() {
        let opts = ProviderOptions::OpenAiChat(OpenAiChatOptions::default());
        assert!(
            opts.validate_for("vercel-ai-gateway-chat", "vercel-ai-gateway")
                .is_ok()
        );
    }
}
