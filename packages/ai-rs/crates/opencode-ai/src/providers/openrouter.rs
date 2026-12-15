//! OpenRouter inference provider ([`OpenRouter`]).
//!
//! Port of `packages/ai/src/providers/openrouter.ts`:
//! - Default `"chat-completions"` API with `gateway_cache`, `usage: { include: true }` default,
//!   `reasoning.max_tokens` budget fitting (min 1024), OpenRouter routing/plugin/debug/user options,
//!   and `reasoning_details` assistant replay.
//! - `"responses"` API (`openrouter-responses`, stateless with encrypted reasoning) forwarding
//!   OpenRouter's `models`, `provider`, `plugins`, `debug`, and `user` options.

use std::sync::Arc;
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::error::Result;
use crate::protocols::open_responses::{
    self, BaseAdapter, decode_stream_with_adapter, encode_request_with_adapter,
};
use crate::protocols::openai_chat::{self, LoweringHooks};
use crate::protocols::shared::fit_thinking_budget;
use crate::protocols::shared::gateway_cache;
use crate::provider::{AuthSource, Provider};
use crate::schema::events::EventStream;
use crate::schema::messages::{AssistantContentPart, AssistantMessage};
use crate::schema::options::Capabilities;
use crate::schema::request::Request;
use crate::transport::ExecutedResponse;

pub(crate) const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";

#[cfg(feature = "video")]
pub use crate::protocols::openrouter_video::OpenRouterVideoOptions;
pub use crate::schema::provider_options::OpenRouterOptions;

fn apply_shared_options(native: &Map<String, Value>, body: &mut Map<String, Value>) {
    if let Some(arr) = native.get("models").and_then(Value::as_array)
        && arr.iter().all(Value::is_string)
    {
        body.insert("models".into(), Value::Array(arr.clone()));
    }
    if let Some(obj) = native.get("provider").and_then(Value::as_object) {
        body.insert("provider".into(), Value::Object(obj.clone()));
    }
    if let Some(arr) = native.get("plugins").and_then(Value::as_array)
        && arr.iter().all(Value::is_object)
    {
        body.insert("plugins".into(), Value::Array(arr.clone()));
    }
    if let Some(obj) = native.get("debug").and_then(Value::as_object) {
        body.insert("debug".into(), Value::Object(obj.clone()));
    }
    if let Some(s) = native.get("user").and_then(Value::as_str) {
        body.insert("user".into(), Value::String(s.to_owned()));
    }
}

struct OpenRouterChatProtocol;

impl LanguageProtocol for OpenRouterChatProtocol {
    fn id(&self) -> &'static str {
        "openrouter-chat"
    }

    fn path(&self) -> &'static str {
        "/chat/completions"
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let assistant_transform = |source: &AssistantMessage, mut message: Map<String, Value>| {
            if message.get("role").and_then(Value::as_str) != Some("assistant") {
                return message;
            }
            let reasoning: String = source
                .content
                .iter()
                .filter_map(|p| match p {
                    AssistantContentPart::Reasoning(r) => Some(r.text.as_str()),
                    _ => None,
                })
                .collect();
            let has_details = message
                .get("reasoning_details")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            let scalar = message.remove("reasoning_content");
            message.remove("reasoning_text");
            if !reasoning.is_empty() && has_details {
                message.insert("reasoning".into(), Value::String(reasoning));
            } else if request.model.compatibility().reasoning_field.as_deref()
                == Some("reasoning_content")
                && let Some(Value::String(text)) = scalar
                && !text.is_empty()
            {
                message.insert("reasoning".into(), Value::String(text));
            } else {
                message.remove("reasoning");
            }
            message
        };

        let mut body = openai_chat::encode_request_with_hooks(
            request,
            &LoweringHooks {
                enable_cache_control: true,
                assistant_transform: Some(&assistant_transform),
                ..LoweringHooks::default()
            },
        )?;

        let usage = match request.native.get("usage") {
            None | Some(Value::Bool(true)) => Some(json!({ "include": true })),
            Some(Value::Bool(false)) => Some(json!({ "include": false })),
            Some(Value::Object(o)) => Some(Value::Object(o.clone())),
            _ => None,
        };
        if let Some(u) = usage {
            body.insert("usage".into(), u);
        }

        apply_shared_options(&request.native, &mut body);

        if let Some(ws) = request
            .native
            .get("web_search_options")
            .and_then(Value::as_object)
        {
            body.insert("web_search_options".into(), Value::Object(ws.clone()));
        }

        if let Some(r_obj) = request.native.get("reasoning").and_then(Value::as_object) {
            let mut r = r_obj.clone();
            if let Some(budget) = r.get("max_tokens").and_then(Value::as_u64) {
                let fitted = fit_thinking_budget(budget as i64, request.max_tokens, 1_024) as u64;
                r.insert("max_tokens".into(), Value::Number(fitted.into()));
            }
            body.insert("reasoning".into(), Value::Object(r));
        }

        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        openai_chat::decode_chat_stream(request, response)
    }
}

struct OpenRouterResponsesProtocol;

impl LanguageProtocol for OpenRouterResponsesProtocol {
    fn id(&self) -> &'static str {
        "openrouter-responses"
    }

    fn path(&self) -> &'static str {
        open_responses::PATH
    }

    fn supports_effort_updates(&self, request: &Request) -> bool {
        open_responses::OpenResponsesProtocol.supports_effort_updates(request)
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let mut body = encode_request_with_adapter(request, &BaseAdapter)?;
        apply_shared_options(&request.native, &mut body);
        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        decode_stream_with_adapter(request, response, Arc::new(BaseAdapter))
    }
}

/// Build the OpenRouter provider reading `OPENROUTER_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let chat_api = Api::language("chat-completions", Arc::new(OpenRouterChatProtocol)).with(|o| {
        o.model_capabilities = Some(Arc::new(|model_id: &str| Capabilities {
            affinity: Some(true),
            explicit_cache: gateway_cache(model_id),
            ..Capabilities::default()
        }));
    });
    let responses_api =
        Api::language("responses", Arc::new(OpenRouterResponsesProtocol)).with(|o| {
            o.native_defaults = open_responses::stateless_responses();
        });
    let mut pb = Provider::builder("openrouter")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["OPENROUTER_API_KEY"]))
        .api(chat_api)
        .api(responses_api);
    #[cfg(feature = "image")]
    {
        const OPENROUTER_IMAGE_RESOLUTIONS: &[&str] = &["512", "768", "1K", "1.5K", "2K", "4K"];
        let sizing = Arc::new(
            |request: &crate::media::image::ImageRequest| -> Option<Map<String, Value>> {
                let mut map = Map::new();
                if let Some(aspect) = &request.aspect {
                    map.insert(
                        "aspect_ratio".into(),
                        Value::String(aspect.as_str().to_owned()),
                    );
                }
                if let Some(res) = &request.resolution {
                    let upper = res.as_str().to_ascii_uppercase();
                    let mapped = match upper.as_str() {
                        "0.5K" => "512",
                        "0.75K" => "768",
                        other => other,
                    };
                    if OPENROUTER_IMAGE_RESOLUTIONS.contains(&mapped) {
                        map.insert("resolution".into(), Value::String(mapped.to_owned()));
                    }
                }
                (!map.is_empty()).then_some(map)
            },
        );
        pb = pb.api(crate::protocols::openai_images::variant(
            Some(sizing),
            crate::protocols::openai_images::OpenAiImageInput::References,
            crate::protocols::openai_images::OpenAiImageField::ImageArray,
        ));
    }
    #[cfg(feature = "video")]
    {
        pb = pb.api(crate::protocols::openrouter_video::api());
    }
    #[cfg(feature = "embedding")]
    {
        pb = pb.api(crate::protocols::openai_embeddings::api());
    }
    #[cfg(feature = "decision")]
    {
        pb = pb.api(crate::protocols::system_one::api().with(|o| {
            o.compatibility.media_input = Some(crate::schema::options::MediaInput::State);
        }));
    }
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed OpenRouter inference provider handle serving Chat Completions, Responses, images,
    /// video, embeddings, and decisions.
    pub struct OpenRouter;
}
impl_provider_default_from_env!(OpenRouter);
impl_provider_language!(OpenRouter);
impl_provider_named_api!(
    OpenRouter,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build an OpenRouter Chat Completions model."
);
impl_provider_named_api!(
    OpenRouter,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build an OpenRouter Open Responses model."
);
impl_provider_image!(OpenRouter);
impl_provider_video!(OpenRouter);
impl_provider_embedding!(OpenRouter);
impl_provider_decision!(OpenRouter);

impl OpenRouter {
    /// Build the OpenRouter provider reading `OPENROUTER_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ModelDefinition;
    use crate::schema::messages::{Message, ReasoningPart, ToolCallPart};
    use crate::schema::options::{Compatibility, NativeMetadata};

    #[test]
    fn openrouter_chat_replays_reasoning_for_configured_scalar_field() {
        let details = json!([{"type": "reasoning.text", "text": "Fixture reasoning"}]);
        for (field, expected_text, structured) in [
            (Some("reasoning_content"), true, false),
            (Some("reasoning_details"), true, true),
            (None, false, false),
        ] {
            let model = PROVIDER
                .try_model_with(
                    "fixture",
                    ModelDefinition::api("chat-completions").compatibility(Compatibility {
                        reasoning_field: field.map(str::to_owned),
                        ..Compatibility::default()
                    }),
                )
                .unwrap();
            let mut reasoning = ReasoningPart::new("Fixture reasoning");
            if field.is_some() {
                let mut native = NativeMetadata::new();
                native.insert(
                    "openrouter".into(),
                    Map::from_iter([("reasoningDetails".into(), details.clone())]),
                );
                reasoning = reasoning.native(native);
            }
            let request = Request::messages(
                model,
                [Message::assistant_parts([
                    AssistantContentPart::Reasoning(reasoning),
                    AssistantContentPart::ToolCall(ToolCallPart::new(
                        "call_fixture",
                        "read",
                        json!({"path": "fixture.txt"}),
                    )),
                ])],
            );
            let encoded = OpenRouterChatProtocol.encode_request(&request).unwrap();
            let assistant = &encoded["messages"][0];
            assert_eq!(assistant["tool_calls"][0]["id"], "call_fixture");
            assert_eq!(
                assistant.get("reasoning").and_then(Value::as_str),
                expected_text.then_some("Fixture reasoning"),
            );
            assert_eq!(
                assistant.get("reasoning_details"),
                structured.then_some(&details)
            );
            assert!(assistant.get("reasoning_content").is_none());
        }
    }
}
