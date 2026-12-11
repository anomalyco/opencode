use serde_json::{Map, Value};

use crate::provider::Model;
use crate::schema::messages::{Message, SystemPart, UserContentPart};
use crate::schema::options::{CachePolicy, HttpOptions, NativeOptions};
use crate::schema::tools::{ToolChoice, ToolEntry};
use crate::secret::Secret;
use crate::tool::{IntoRequestTool, Tool};

/// A language-model request built via [`Request::prompt`] or [`Request::messages`].
///
/// Invalid states (neither `prompt` nor `messages`, or both) are unrepresentable at compile time.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Request {
    pub model: Model,
    pub system: Vec<SystemPart>,
    pub messages: Vec<Message>,
    /// Wire tool declarations sent to the model. Prefer [`Request::tools`] / [`Request::tool`]
    /// when passing executable [`Tool`]s so their handlers stay attached for [`crate::Client::loop_stream`].
    pub tools: Vec<ToolEntry>,
    pub tool_choice: Option<ToolChoice>,
    pub max_tokens: Option<u64>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u64>,
    pub frequency_penalty: Option<f64>,
    pub presence_penalty: Option<f64>,
    pub seed: Option<i64>,
    pub stop: Option<Vec<String>>,
    pub cache: Option<CachePolicy>,
    pub affinity: Option<String>,
    pub native: NativeOptions,
    pub http: HttpOptions,
    pub api_key: Option<Secret>,
    pub include_raw: bool,
    pub(crate) tool_handlers: Vec<Tool>,
}

impl Request {
    /// Start a request with a single user prompt.
    pub fn prompt(model: Model, prompt: impl Into<String>) -> Self {
        Self::messages(model, vec![Message::user(prompt)])
    }

    /// Start a request with a single multi-part user prompt.
    pub fn prompt_parts(model: Model, parts: impl IntoIterator<Item = UserContentPart>) -> Self {
        Self::messages(model, vec![Message::user_parts(parts)])
    }

    /// Start a request with an explicit message history.
    pub fn messages(model: Model, messages: impl IntoIterator<Item = Message>) -> Self {
        Self {
            model,
            system: Vec::new(),
            messages: messages.into_iter().collect(),
            tools: Vec::new(),
            tool_choice: None,
            max_tokens: None,
            temperature: None,
            top_p: None,
            top_k: None,
            frequency_penalty: None,
            presence_penalty: None,
            seed: None,
            stop: None,
            cache: None,
            affinity: None,
            native: Map::new(),
            http: HttpOptions::default(),
            api_key: None,
            include_raw: false,
            tool_handlers: Vec::new(),
        }
    }

    pub fn system(mut self, text: impl Into<String>) -> Self {
        self.system = vec![SystemPart::new(text)];
        self
    }

    pub fn system_parts(mut self, parts: impl IntoIterator<Item = SystemPart>) -> Self {
        self.system = parts.into_iter().collect();
        self
    }

    /// Replace this request's tools with `tools` (accepts [`Tool`], [`crate::ToolDefinition`],
    /// [`crate::ToolNamespace`], or [`ToolEntry`]).
    pub fn tools<I, T>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: IntoRequestTool,
    {
        self.tools.clear();
        self.tool_handlers.clear();
        for item in tools {
            let (entry, handler) = item.into_request_tool();
            self.tools.push(entry);
            if let Some(tool) = handler {
                self.tool_handlers.push(tool);
            }
        }
        self
    }

    /// Append a single tool (wire entry or executable [`Tool`]) to this request, preserving order.
    pub fn tool(mut self, tool: impl IntoRequestTool) -> Self {
        let (entry, handler) = tool.into_request_tool();
        self.tools.push(entry);
        if let Some(tool) = handler {
            self.tool_handlers.push(tool);
        }
        self
    }

    /// Borrow executable [`Tool`] handlers attached to this request.
    pub(crate) fn tool_handlers(&self) -> &[Tool] {
        &self.tool_handlers
    }

    pub fn tool_choice(mut self, choice: ToolChoice) -> Self {
        self.tool_choice = Some(choice);
        self
    }

    pub fn max_tokens(mut self, max_tokens: u64) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    pub fn temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }

    pub fn top_p(mut self, top_p: f64) -> Self {
        self.top_p = Some(top_p);
        self
    }

    pub fn top_k(mut self, top_k: u64) -> Self {
        self.top_k = Some(top_k);
        self
    }

    pub fn frequency_penalty(mut self, penalty: f64) -> Self {
        self.frequency_penalty = Some(penalty);
        self
    }

    pub fn presence_penalty(mut self, penalty: f64) -> Self {
        self.presence_penalty = Some(penalty);
        self
    }

    pub fn seed(mut self, seed: i64) -> Self {
        self.seed = Some(seed);
        self
    }

    pub fn stop(mut self, sequences: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.stop = Some(sequences.into_iter().map(Into::into).collect());
        self
    }

    pub fn cache(mut self, policy: CachePolicy) -> Self {
        self.cache = Some(policy);
        self
    }

    pub fn affinity(mut self, affinity: impl Into<String>) -> Self {
        self.affinity = Some(affinity.into());
        self
    }

    /// Merge typed or untyped provider-native options into `self.native`.
    pub fn native(mut self, options: impl Into<NativeOptions>) -> Self {
        crate::schema::options::deep_merge_json(&mut self.native, options.into());
        self
    }

    /// Insert a single provider-native option key (passes through even if unknown to this SDK).
    pub fn native_entry(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.native.insert(key.into(), value.into());
        self
    }

    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    pub fn include_raw(mut self, include_raw: bool) -> Self {
        self.include_raw = include_raw;
        self
    }

    /// Validate this request eagerly (e.g. rejecting duplicate sibling tool names with
    /// [`crate::AiErrorReason::InvalidRequest`], matching TS `ai.request`).
    pub fn validate(&self) -> crate::error::Result<()> {
        if let Some(dup) = crate::schema::tools::duplicate_tool_name(&self.tools) {
            return Err(crate::error::AiError::invalid_request(format!(
                "Duplicate tool name: {dup}"
            )));
        }
        Ok(())
    }
}
