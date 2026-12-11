//! Vercel AI Gateway provider (`vercel_ai_gateway::provider()`).
//!
//! Port of `packages/ai/src/providers/vercel-ai-gateway.ts`:
//! - Serves `"messages"` (default), `"responses"` (stateless), and `"chat-completions"`
//!   (with `reasoningField: "reasoning"`).
//! - Sends `x-session-affinity` when `request.affinity` is set.
//! - Routes `gateway` and `upstream` into `providerOptions`, `cacheTTL` -> `cache_ttl`,
//!   `cacheAnchorItems` -> `cache_anchor_items`, and adapts `reasoningEffort` / `thinking`
//!   for each API.
//! - Reads `AI_GATEWAY_API_KEY` with fallback to `VERCEL_OIDC_TOKEN`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::LazyLock;

use serde_json::{Map, Value};

use crate::api::{Api, RequestHeadersFn};
use crate::error::{AiError, Result};
use crate::protocols::gateway::{GatewayProtocol, PreparedGatewayRequest};
use crate::protocols::shared::gateway_cache;
use crate::protocols::{anthropic_messages, open_responses, openai_chat};
use crate::provider::{AuthSource, Model, ModelDefinition, Provider};
use crate::schema::options::{Capabilities, Compatibility};
pub use crate::schema::provider_options::VercelAiGatewayOptions;
use crate::schema::request::Request;

pub(crate) const DEFAULT_BASE_URL: &str = "https://ai-gateway.vercel.sh/v1";

const MESSAGES_NATIVE_KEYS: &[&str] = &[
    "contextManagement",
    "thinking",
    "effort",
    "service_tier",
    "serviceTier",
    "speed",
    "metadata",
    "container",
    "inference_geo",
    "inferenceGeo",
    "cache_control",
    "cacheControl",
    "output_config",
    "outputConfig",
    "gateway",
    "upstream",
    "reasoningEffort",
    "cacheTTL",
    "cacheAnchorItems",
];

const RESPONSES_NATIVE_KEYS: &[&str] = &[
    "store",
    "metadata",
    "safetyIdentifier",
    "streamOptions",
    "topLogprobs",
    "reasoningEffort",
    "reasoningSummary",
    "include",
    "textVerbosity",
    "serviceTier",
    "truncation",
    "allowedTools",
    "maxToolCalls",
    "parallelToolCalls",
    "gateway",
    "upstream",
    "thinking",
    "cacheTTL",
    "cacheAnchorItems",
];

const CHAT_NATIVE_KEYS: &[&str] = &[
    "store",
    "metadata",
    "safetyIdentifier",
    "streamOptions",
    "topLogprobs",
    "reasoningEffort",
    "reasoningSummary",
    "include",
    "textVerbosity",
    "serviceTier",
    "truncation",
    "allowedTools",
    "maxToolCalls",
    "parallelToolCalls",
    "contextManagement",
    "reasoningMode",
    "reasoningContext",
    "gateway",
    "upstream",
    "thinking",
    "cacheTTL",
    "cacheAnchorItems",
];

#[derive(Clone, Copy)]
enum GatewayApiKind {
    Messages,
    Responses,
    Chat,
}

fn prepare_gateway(kind: GatewayApiKind, request: &Request) -> Result<PreparedGatewayRequest> {
    let native = &request.native;

    let gateway = match native.get("gateway") {
        None => None,
        Some(Value::Object(o)) => Some(o.clone()),
        Some(_) => {
            return Err(AiError::invalid_request(
                "Vercel AI Gateway option `gateway` must be an object",
            ));
        }
    };
    let upstream = match native.get("upstream") {
        None => None,
        Some(Value::Object(o)) => {
            if !o.values().all(Value::is_object) {
                return Err(AiError::invalid_request(
                    "Vercel AI Gateway option `upstream` values must be JSON objects",
                ));
            }
            Some(o.clone())
        }
        Some(_) => {
            return Err(AiError::invalid_request(
                "Vercel AI Gateway option `upstream` must be an object",
            ));
        }
    };
    let reasoning_effort = match native.get("reasoningEffort") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(AiError::invalid_request(
                "Vercel AI Gateway option `reasoningEffort` must be a string",
            ));
        }
    };
    let thinking_in = match native.get("thinking") {
        None => None,
        Some(Value::Object(o)) => {
            if o.get("type").and_then(Value::as_str).is_none() {
                return Err(AiError::invalid_request(
                    "Vercel AI Gateway option `thinking.type` must be a string",
                ));
            }
            Some(o.clone())
        }
        Some(_) => {
            return Err(AiError::invalid_request(
                "Vercel AI Gateway option `thinking` must be an object",
            ));
        }
    };
    let cache_ttl = match native.get("cacheTTL") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(AiError::invalid_request(
                "Vercel AI Gateway option `cacheTTL` must be a string",
            ));
        }
    };
    let cache_anchor_items = match native.get("cacheAnchorItems") {
        None => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            AiError::invalid_request(
                "Vercel AI Gateway option `cacheAnchorItems` must be an integer",
            )
        })?),
    };

    let provider_options = match (upstream, gateway) {
        (None, None) => None,
        (Some(u), None) => Some(Value::Object(u)),
        (None, Some(g)) => {
            let mut m = Map::new();
            m.insert("gateway".into(), Value::Object(g));
            Some(Value::Object(m))
        }
        (Some(mut u), Some(g)) => {
            u.insert("gateway".into(), Value::Object(g));
            Some(Value::Object(u))
        }
    };

    let mut body_overlay = Map::new();
    if let Some(po) = provider_options {
        body_overlay.insert("providerOptions".into(), po);
    }

    match kind {
        GatewayApiKind::Messages => {
            let mut next = request.clone();
            if let Some(effort) = reasoning_effort {
                let enabled = effort != "none";
                if enabled {
                    next.native.insert("effort".into(), Value::String(effort));
                } else {
                    next.native.remove("effort");
                }
                if !next.native.contains_key("thinking") {
                    let mut th = Map::new();
                    th.insert(
                        "type".into(),
                        Value::String(if enabled { "adaptive" } else { "disabled" }.into()),
                    );
                    next.native.insert("thinking".into(), Value::Object(th));
                }
            }
            Ok(PreparedGatewayRequest {
                request: next,
                body_overlay,
            })
        }
        GatewayApiKind::Responses => {
            if let Some(ttl) = cache_ttl {
                body_overlay.insert("cache_ttl".into(), Value::String(ttl));
            }
            if let Some(items) = cache_anchor_items {
                body_overlay.insert("cache_anchor_items".into(), Value::Number(items.into()));
            }
            Ok(PreparedGatewayRequest {
                request: request.clone(),
                body_overlay,
            })
        }
        GatewayApiKind::Chat => {
            if let Some(th) = thinking_in {
                let enabled = th.get("type").and_then(Value::as_str) != Some("disabled");
                let mut reasoning = Map::new();
                reasoning.insert("enabled".into(), Value::Bool(enabled));
                if let Some(budget) = th
                    .get("budgetTokens")
                    .or_else(|| th.get("budget_tokens"))
                    .and_then(Value::as_u64)
                {
                    reasoning.insert("max_tokens".into(), Value::Number(budget.into()));
                }
                body_overlay.insert("reasoning".into(), Value::Object(reasoning));
            }
            Ok(PreparedGatewayRequest {
                request: request.clone(),
                body_overlay,
            })
        }
    }
}

fn affinity_header() -> RequestHeadersFn {
    Arc::new(|request: &Request| {
        let mut map = BTreeMap::new();
        if let Some(affinity) = &request.affinity {
            map.insert("x-session-affinity".into(), affinity.clone());
        }
        map
    })
}

/// Build the Vercel AI Gateway provider reading `AI_GATEWAY_API_KEY` or `VERCEL_OIDC_TOKEN` lazily.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let messages_api = Api::language(
        "messages",
        Arc::new(GatewayProtocol::new(
            "vercel-ai-gateway-messages",
            Arc::new(anthropic_messages::AnthropicMessagesProtocol),
            MESSAGES_NATIVE_KEYS,
            |req| prepare_gateway(GatewayApiKind::Messages, req),
        )),
    )
    .with(|o| {
        o.http
            .headers
            .insert("anthropic-version".into(), "2023-06-01".into());
        o.request_headers = Some(affinity_header());
        o.model_compatibility = Some(Arc::new(|model_id: &str| Compatibility {
            require_signature: Some(model_id.starts_with("anthropic/")),
            ..Compatibility::default()
        }));
        o.model_capabilities = Some(Arc::new(|model_id: &str| Capabilities {
            explicit_cache: gateway_cache(model_id),
            ..Capabilities::default()
        }));
    });

    let responses_api = Api::language(
        "responses",
        Arc::new(GatewayProtocol::new(
            "vercel-ai-gateway-responses",
            Arc::new(open_responses::OpenResponsesProtocol),
            RESPONSES_NATIVE_KEYS,
            |req| prepare_gateway(GatewayApiKind::Responses, req),
        )),
    )
    .with(|o| {
        o.native_defaults = open_responses::stateless_responses();
        o.request_headers = Some(affinity_header());
    });

    let chat_api = Api::language(
        "chat-completions",
        Arc::new(GatewayProtocol::new(
            "vercel-ai-gateway-chat",
            Arc::new(openai_chat::OpenAiChatProtocol),
            CHAT_NATIVE_KEYS,
            |req| prepare_gateway(GatewayApiKind::Chat, req),
        )),
    )
    .with(|o| {
        o.compatibility = Compatibility {
            reasoning_field: Some("reasoning".into()),
            ..Compatibility::default()
        };
        o.request_headers = Some(affinity_header());
    });

    let mut pb = Provider::builder("vercel-ai-gateway")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env([
            "AI_GATEWAY_API_KEY",
            "VERCEL_OIDC_TOKEN",
        ]))
        .api(messages_api)
        .api(responses_api)
        .api(chat_api);
    #[cfg(feature = "image")]
    {
        let sizing = Arc::new(
            |request: &crate::media::image::ImageRequest| -> Option<Map<String, Value>> {
                let id = request.model.id();
                if !id.starts_with("spacexai/") && !id.starts_with("xai/") {
                    return crate::protocols::openai_images::pixel_size(request);
                }
                if request.aspect.is_none() && request.resolution.is_none() {
                    return None;
                }
                let mut xai = Map::new();
                if let Some(aspect) = &request.aspect {
                    xai.insert(
                        "aspect_ratio".into(),
                        Value::String(aspect.as_str().to_owned()),
                    );
                }
                if let Some(res) = crate::protocols::xai_images::resolution(
                    request.resolution.as_ref().map(|r| r.as_str()),
                ) {
                    xai.insert("resolution".into(), Value::String(res.to_owned()));
                }
                let mut provider_options = Map::new();
                provider_options.insert("xai".into(), Value::Object(xai));
                let mut out = Map::new();
                out.insert("providerOptions".into(), Value::Object(provider_options));
                Some(out)
            },
        );
        pb = pb.api(crate::protocols::openai_images::variant(
            Some(sizing),
            crate::protocols::openai_images::OpenAiImageInput::Edits,
            crate::protocols::openai_images::OpenAiImageField::ImageArray,
        ));
    }
    #[cfg(feature = "embedding")]
    {
        pb = pb.api(crate::protocols::openai_embeddings::api());
    }
    #[cfg(feature = "decision")]
    {
        pb = pb.api(crate::protocols::openai_decisions::api());
    }
    pb.build_builtin()
});

/// Select the recommended API for a Gateway model family (mirrors `VercelAIGateway.model`):
/// - `openai/gpt-*` and `spacexai/grok-*` -> `"responses"`
/// - `meta/muse-*` -> `"chat-completions"`
/// - everything else -> `"messages"`
fn select_api(model_id: &str) -> &'static str {
    if model_id.starts_with("openai/gpt-") || model_id.starts_with("spacexai/grok-") {
        "responses"
    } else if model_id.starts_with("meta/muse-") {
        "chat-completions"
    } else {
        "messages"
    }
}

define_provider_handle! {
    /// Typed Vercel AI Gateway provider handle serving Messages, Responses, Chat Completions,
    /// images, embeddings, and decisions.
    pub struct VercelAiGateway;
}
impl_provider_default_from_env!(VercelAiGateway);
impl_provider_named_api!(
    VercelAiGateway,
    messages,
    crate::api::ApiKind::Language,
    "messages",
    "Build a Vercel AI Gateway Anthropic Messages model."
);
impl_provider_named_api!(
    VercelAiGateway,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build a Vercel AI Gateway Open Responses model."
);
impl_provider_named_api!(
    VercelAiGateway,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build a Vercel AI Gateway Chat Completions model."
);
impl_provider_image!(VercelAiGateway);
impl_provider_embedding!(VercelAiGateway);
impl_provider_decision!(VercelAiGateway);

impl VercelAiGateway {
    /// Build the Vercel AI Gateway provider reading `AI_GATEWAY_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }

    /// Build a language [`Model`], automatically selecting the recommended Gateway API for
    /// `model_id` (`openai/gpt-*` & `spacexai/grok-*` -> Responses, `meta/muse-*` -> Chat,
    /// all others -> Messages).
    pub fn model(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Model {
        let id = model_id.into();
        let api_name = select_api(&id);
        self.inner.expect_model_for_kind(
            crate::api::ApiKind::Language,
            id,
            ModelDefinition::api(api_name),
            "vercel-ai-gateway serves messages, responses, and chat-completions",
        )
    }

    /// Build a language [`Model`] with explicit API selection and/or overrides.
    pub fn model_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: ModelDefinition,
    ) -> crate::error::Result<Model> {
        self.inner.try_model_with(model_id, definition)
    }
}
