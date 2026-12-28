//! Meta direct Model API provider ([`Meta`]).
//!
//! Port of `packages/ai/src/providers/meta.ts`.

use serde_json::{Map, Value, json};

use crate::protocols::{meta_messages, meta_responses, openai_chat};
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField};
use crate::schema::tools::ToolDefinition;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.meta.ai/v1";

#[cfg(feature = "image")]
pub use crate::protocols::meta_images::MetaImageOptions;
#[cfg(feature = "video")]
pub use crate::protocols::meta_video::MetaVideoOptions;

/// Approximate user location for Meta's hosted `web_search` tool.
#[derive(Debug, Clone, Default)]
pub struct UserLocation {
    /// City.
    pub city: Option<String>,
    /// Region.
    pub region: Option<String>,
    /// Country.
    pub country: Option<String>,
    /// Timezone.
    pub timezone: Option<String>,
}

/// Options for Meta's hosted `web_search` tool.
#[derive(Debug, Clone, Default)]
pub struct WebSearchOptions {
    /// Search context size.
    pub search_context_size: Option<String>,
    /// User location.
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
    /// Size.
    pub size: Option<String>,
    /// Output format.
    pub output_format: Option<String>,
    /// Reasoning strength.
    pub reasoning_strength: Option<String>,
    /// Enable image search.
    pub enable_image_search: Option<bool>,
    /// Enable web search.
    pub enable_web_search: Option<bool>,
    /// Enable shell.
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

/// Container configuration for Meta's hosted `code_interpreter` tool.
#[derive(Debug, Clone)]
pub enum CodeInterpreterContainer {
    /// Reuse an existing container by ID.
    Id(String),
    /// Automatically create or continue a container, optionally attaching Files API IDs.
    Auto {
        /// Files API file IDs (`purpose = "user_data"`) to mount in `/workspace/inputs/`.
        file_ids: Option<Vec<String>>,
    },
}

/// Options for Meta's hosted `code_interpreter` tool.
#[derive(Debug, Clone, Default)]
pub struct CodeInterpreterOptions {
    /// Container to run code in (defaults to `{ "type": "auto" }`).
    pub container: Option<CodeInterpreterContainer>,
}

/// Meta's hosted `code_interpreter` tool for Responses and Messages.
pub fn code_interpreter(options: CodeInterpreterOptions) -> ToolDefinition {
    let container = match options.container {
        Some(CodeInterpreterContainer::Id(id)) => Value::String(id),
        Some(CodeInterpreterContainer::Auto { file_ids }) => {
            let mut map = Map::new();
            map.insert("type".into(), Value::String("auto".into()));
            if let Some(ids) = file_ids {
                map.insert(
                    "file_ids".into(),
                    Value::Array(ids.into_iter().map(Value::String).collect()),
                );
            }
            Value::Object(map)
        }
        None => json!({ "type": "auto" }),
    };
    ToolDefinition::hosted(
        "code_interpreter",
        "Execute Python code with Meta's hosted code interpreter.",
        "meta",
        json!({ "type": "code_interpreter", "container": container }),
    )
}

define_provider_handle! {
    /// Typed Meta Model API provider handle serving Responses (default), Chat Completions,
    /// Messages, images, and video.
    pub struct Meta;
}
impl_provider_default_from_env!(Meta);
impl_provider_language!(Meta);
impl_provider_named_api!(
    Meta,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build a Meta Responses model."
);
impl_provider_named_api!(
    Meta,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build a Meta Chat Completions model."
);
impl_provider_named_api!(
    Meta,
    messages,
    crate::api::ApiKind::Language,
    "messages",
    "Build a Meta Messages model."
);
impl_provider_image!(Meta);
impl_provider_video!(Meta);

impl Meta {
    /// Build the Meta Model API provider reading `META_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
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
        #[cfg(feature = "video")]
        {
            pb = pb.api(crate::protocols::meta_video::api().with(|o| {
                o.base_url = Some(DEFAULT_BASE_URL.to_owned());
            }));
        }
        #[cfg(feature = "catalog")]
        {
            pb = pb.catalog(crate::catalog::meta());
        }
        Self::from_provider(pb.build_builtin())
    }
}
