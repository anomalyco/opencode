//! Meta direct Model API provider (`meta::provider()`).
//!
//! Port of `packages/ai/src/providers/meta.ts`.

use serde_json::{Map, Value, json};

use crate::protocols::{meta_messages, meta_responses, openai_chat};
use crate::provider::{AuthSource, Model, ModelDefinition, Provider};
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField};
use crate::schema::tools::ToolDefinition;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.meta.ai/v1";

#[cfg(feature = "image")]
pub use crate::protocols::meta_images::MetaImageOptions;

/// Approximate user location for Meta's hosted `web_search` tool.
#[derive(Debug, Clone, Default)]
pub struct UserLocation {
    pub city: Option<String>,
    pub region: Option<String>,
    pub country: Option<String>,
    pub timezone: Option<String>,
}

/// Options for Meta's hosted `web_search` tool.
#[derive(Debug, Clone, Default)]
pub struct WebSearchOptions {
    pub search_context_size: Option<String>,
    pub user_location: Option<UserLocation>,
}

/// Meta's hosted `web_search` tool for Responses and Messages.
pub fn web_search(options: WebSearchOptions) -> ToolDefinition {
    let mut meta = Map::new();
    meta.insert("type".into(), Value::String("web_search".into()));
    if let Some(size) = options.search_context_size {
        meta.insert("search_context_size".into(), Value::String(size));
    }
    if let Some(loc) = options.user_location {
        let mut loc_map = Map::new();
        loc_map.insert("type".into(), Value::String("approximate".into()));
        if let Some(c) = loc.city {
            loc_map.insert("city".into(), Value::String(c));
        }
        if let Some(r) = loc.region {
            loc_map.insert("region".into(), Value::String(r));
        }
        if let Some(c) = loc.country {
            loc_map.insert("country".into(), Value::String(c));
        }
        if let Some(tz) = loc.timezone {
            loc_map.insert("timezone".into(), Value::String(tz));
        }
        meta.insert("user_location".into(), Value::Object(loc_map));
    }
    let mut schema = Map::new();
    schema.insert("type".into(), Value::String("object".into()));
    schema.insert("properties".into(), Value::Object(Map::new()));
    schema.insert("additionalProperties".into(), Value::Bool(false));
    let mut native = Map::new();
    native.insert("meta".into(), Value::Object(meta));
    let mut def = ToolDefinition::new(
        "web_search",
        "Search the web with Meta's hosted search tool.",
        schema,
    );
    def.native = Some(native);
    def
}

/// Options for Meta's hosted `image_generation` tool (Muse Image over Responses).
#[derive(Debug, Clone, Default)]
pub struct ImageGenerationOptions {
    pub size: Option<String>,
    pub output_format: Option<String>,
    pub reasoning_strength: Option<String>,
    pub enable_image_search: Option<bool>,
    pub enable_web_search: Option<bool>,
    pub enable_shell: Option<bool>,
}

/// Meta's hosted `image_generation` tool for Responses.
pub fn image_generation(options: ImageGenerationOptions) -> ToolDefinition {
    let mut meta = Map::new();
    meta.insert("type".into(), Value::String("image_generation".into()));
    if let Some(v) = options.size {
        meta.insert("size".into(), Value::String(v));
    }
    if let Some(v) = options.output_format {
        meta.insert("output_format".into(), Value::String(v));
    }
    if let Some(v) = options.reasoning_strength {
        meta.insert("reasoning_strength".into(), Value::String(v));
    }
    if let Some(v) = options.enable_image_search {
        meta.insert("enable_image_search".into(), Value::Bool(v));
    }
    if let Some(v) = options.enable_web_search {
        meta.insert("enable_web_search".into(), Value::Bool(v));
    }
    if let Some(v) = options.enable_shell {
        meta.insert("enable_shell".into(), Value::Bool(v));
    }
    let mut schema = Map::new();
    schema.insert("type".into(), Value::String("object".into()));
    schema.insert("properties".into(), Value::Object(Map::new()));
    schema.insert("additionalProperties".into(), Value::Bool(false));
    let mut native = Map::new();
    native.insert("meta".into(), Value::Object(meta));
    let mut def = ToolDefinition::new(
        "image_generation",
        "Generate or edit an image with Muse Image.",
        schema,
    );
    def.native = Some(native);
    def
}

/// Build the Meta Model API provider reading `META_API_KEY` lazily on each request.
///
/// Serves `responses` (default, stateless HTTP/SSE), `chat-completions`, and `messages`.
pub fn provider() -> Provider {
    let mut responses_defaults = Map::new();
    responses_defaults.insert("store".into(), Value::Bool(false));
    responses_defaults.insert("include".into(), json!(["reasoning.encrypted_content"]));

    let mut messages_defaults = Map::new();
    messages_defaults.insert(
        "thinking".into(),
        json!({ "type": "adaptive", "display": "omitted" }),
    );

    let mut pb = Provider::builder("meta")
        .auth(AuthSource::bearer_env(["META_API_KEY"]))
        .api(meta_responses::api().with(|o| {
            o.base_url = Some(DEFAULT_BASE_URL.to_owned());
            o.native_defaults = responses_defaults;
        }))
        .api(openai_chat::api().with(|o| {
            o.base_url = Some(DEFAULT_BASE_URL.to_owned());
            o.compatibility = Compatibility {
                max_tokens_field: Some(MaxTokensField::MaxCompletionTokens),
                ..Compatibility::default()
            };
            o.capabilities = Capabilities {
                affinity: Some(true),
                ..Capabilities::default()
            };
        }))
        .api(meta_messages::api().with(|o| {
            o.base_url = Some(DEFAULT_BASE_URL.to_owned());
            o.native_defaults = messages_defaults;
        }));
    #[cfg(feature = "image")]
    {
        pb = pb.api(crate::protocols::meta_images::api().with(|o| {
            o.base_url = Some(DEFAULT_BASE_URL.to_owned());
        }));
    }
    pb.build_builtin()
}

/// Build a Responses model on a Meta [`Provider`].
pub fn responses_model(
    provider: &Provider,
    model_id: impl Into<crate::schema::ids::ModelId>,
) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("responses"),
        "meta serves responses",
    )
}

/// Build a Chat Completions model on a Meta [`Provider`].
pub fn chat_model(provider: &Provider, model_id: impl Into<crate::schema::ids::ModelId>) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("chat-completions"),
        "meta serves chat-completions",
    )
}

/// Build a Messages model on a Meta [`Provider`].
pub fn messages_model(
    provider: &Provider,
    model_id: impl Into<crate::schema::ids::ModelId>,
) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("messages"),
        "meta serves messages",
    )
}
