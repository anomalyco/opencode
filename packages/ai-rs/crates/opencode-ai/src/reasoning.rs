//! Pure, capability-driven lowering of [`crate::TextRequest::reasoning`] into protocol-native options.
//!
//! Mirrors `packages/ai/src/reasoning.ts`.

use serde_json::{Map, Value, json};

use crate::schema::options::{ReasoningBudget, ReasoningCapabilities, ReasoningEffort};

static LADDER: [ReasoningEffort; 7] = [
    ReasoningEffort::None,
    ReasoningEffort::Minimal,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::XHigh,
    ReasoningEffort::Max,
];

const MINIMAL_BUDGET: u64 = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolvedReasoning<'a> {
    Disabled,
    Enabled,
    Effort(&'a str),
    Budget(u64),
}

/// Lower a portable `reasoning` setting into the target protocol's internal `native` option map
/// using `capabilities`, `protocol_id`, and `model_id` (for multi-family protocols such as
/// `bedrock-converse`).
///
/// Returns `None` when nothing should be emitted (non-reasoning models or unsupported control
/// shapes).
pub(crate) fn lower_reasoning(
    requested: &ReasoningEffort,
    capabilities: Option<&ReasoningCapabilities>,
    protocol_id: &str,
    model_id: &str,
) -> Option<Map<String, Value>> {
    to_native(
        resolve_reasoning(requested, capabilities)?,
        protocol_id,
        model_id,
    )
}

fn resolve_reasoning<'a>(
    requested: &'a ReasoningEffort,
    capabilities: Option<&ReasoningCapabilities>,
) -> Option<ResolvedReasoning<'a>> {
    if capabilities.and_then(|c| c.supported) == Some(false) {
        return None;
    }
    if let ReasoningEffort::Other(value) = requested {
        return Some(ResolvedReasoning::Effort(value.as_str()));
    }
    let toggle = capabilities.and_then(|c| c.toggle) == Some(true);
    if let Some(efforts) = capabilities
        .and_then(|c| c.effort.as_deref())
        .filter(|e| !e.is_empty())
    {
        let level = clamp_level(requested, efforts, toggle);
        return Some(if matches!(level, ReasoningEffort::None) {
            ResolvedReasoning::Disabled
        } else {
            ResolvedReasoning::Effort(level.as_str())
        });
    }
    if let Some(budget) = capabilities.and_then(|c| c.budget.as_ref()) {
        if matches!(requested, ReasoningEffort::None) {
            if toggle || budget.min == Some(0) {
                return Some(ResolvedReasoning::Disabled);
            }
            let base = budget.min.unwrap_or(MINIMAL_BUDGET);
            return Some(ResolvedReasoning::Budget(clamp_budget(base, budget)));
        }
        return Some(ResolvedReasoning::Budget(clamp_budget(
            default_budget(requested),
            budget,
        )));
    }
    if toggle {
        return Some(if matches!(requested, ReasoningEffort::None) {
            ResolvedReasoning::Disabled
        } else {
            ResolvedReasoning::Enabled
        });
    }
    Some(if matches!(requested, ReasoningEffort::None) {
        ResolvedReasoning::Disabled
    } else {
        ResolvedReasoning::Effort(requested.as_str())
    })
}

fn ladder_index(level: &ReasoningEffort) -> Option<usize> {
    LADDER.iter().position(|item| item == level)
}

/// Clamp `requested` against the supported `LADDER` subset: search up first, then down.
fn clamp_level<'a>(
    requested: &'a ReasoningEffort,
    efforts: &[ReasoningEffort],
    toggle: bool,
) -> &'a ReasoningEffort {
    let is_available = |level: &ReasoningEffort| {
        efforts.contains(level) || (toggle && matches!(level, ReasoningEffort::None))
    };
    if is_available(requested) {
        return requested;
    }
    let Some(index) = ladder_index(requested) else {
        return requested;
    };
    LADDER[index + 1..]
        .iter()
        .find(|level| is_available(level))
        .or_else(|| {
            LADDER[..index]
                .iter()
                .rev()
                .find(|level| is_available(level))
        })
        .unwrap_or(requested)
}

fn default_budget(level: &ReasoningEffort) -> u64 {
    match level {
        ReasoningEffort::None | ReasoningEffort::Minimal => MINIMAL_BUDGET,
        ReasoningEffort::Low => 2048,
        ReasoningEffort::Medium => 8192,
        ReasoningEffort::High
        | ReasoningEffort::XHigh
        | ReasoningEffort::Max
        | ReasoningEffort::Other(_) => 16384,
    }
}

fn clamp_budget(tokens: u64, budget: &ReasoningBudget) -> u64 {
    let floored = budget.min.map_or(tokens, |min| tokens.max(min));
    budget.max.map_or(floored, |max| floored.min(max))
}

fn obj(value: Value) -> Option<Map<String, Value>> {
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Claude 4.6+ pairs effort with adaptive thinking; earlier Claude models (such as
/// `claude-opus-4-5`) are manual-only. Non-Claude models reusing `anthropic-messages` accept
/// adaptive thinking.
fn supports_adaptive_thinking(model_id: &str) -> bool {
    #[cfg(proto_anthropic_messages)]
    {
        crate::protocols::anthropic_messages::claude_version(model_id)
            .is_none_or(|v| v.major > 4 || (v.major == 4 && v.minor >= 6))
    }
    #[cfg(not(proto_anthropic_messages))]
    {
        let _ = model_id;
        true
    }
}

fn to_native(
    resolved: ResolvedReasoning<'_>,
    protocol_id: &str,
    model_id: &str,
) -> Option<Map<String, Value>> {
    let value = match protocol_id {
        "bedrock-converse" if !model_id.contains("anthropic") => match resolved {
            ResolvedReasoning::Effort(v) => json!({ "effort": v }),
            ResolvedReasoning::Budget(_) => return None,
            ResolvedReasoning::Disabled if model_id.contains("amazon.nova") => {
                json!({ "reasoningConfig": { "type": "disabled" } })
            }
            ResolvedReasoning::Enabled if model_id.contains("amazon.nova") => {
                json!({ "reasoningConfig": { "type": "enabled" } })
            }
            ResolvedReasoning::Disabled => json!({ "effort": "none" }),
            ResolvedReasoning::Enabled => json!({ "effort": "high" }),
        },
        "anthropic-messages" | "bedrock-converse" => match resolved {
            ResolvedReasoning::Disabled => json!({ "thinking": { "type": "disabled" } }),
            ResolvedReasoning::Enabled => {
                json!({ "thinking": { "type": "adaptive", "display": "summarized" } })
            }
            ResolvedReasoning::Effort(v) if supports_adaptive_thinking(model_id) => {
                json!({ "thinking": { "type": "adaptive", "display": "summarized" }, "effort": v })
            }
            ResolvedReasoning::Effort(v) => json!({ "effort": v }),
            ResolvedReasoning::Budget(t) => {
                json!({ "thinking": { "type": "enabled", "budgetTokens": t } })
            }
        },
        "meta-messages" => match resolved {
            // Meta's /v1/messages rejects `thinking: { type: "disabled" }` with HTTP 400.
            ResolvedReasoning::Disabled => return None,
            ResolvedReasoning::Enabled => json!({ "thinking": { "type": "adaptive" } }),
            ResolvedReasoning::Effort(v) => json!({ "effort": v }),
            ResolvedReasoning::Budget(t) => {
                json!({ "thinking": { "type": "enabled", "budgetTokens": t } })
            }
        },
        "alibaba-messages" => match resolved {
            ResolvedReasoning::Disabled => json!({ "thinking": { "type": "disabled" } }),
            ResolvedReasoning::Enabled => json!({ "thinking": { "type": "enabled" } }),
            ResolvedReasoning::Effort(v) => json!({ "effort": v }),
            ResolvedReasoning::Budget(t) => {
                json!({ "thinking": { "type": "enabled", "budgetTokens": t } })
            }
        },
        "zai-messages" => match resolved {
            ResolvedReasoning::Disabled => json!({ "thinking": { "type": "disabled" } }),
            ResolvedReasoning::Enabled => json!({ "thinking": { "type": "enabled" } }),
            ResolvedReasoning::Effort(v) => json!({ "effort": v }),
            ResolvedReasoning::Budget(_) => return None,
        },
        "gemini" => match resolved {
            ResolvedReasoning::Disabled => {
                json!({ "thinkingConfig": { "thinkingBudget": 0, "includeThoughts": false } })
            }
            ResolvedReasoning::Enabled => json!({ "thinkingConfig": { "thinkingBudget": -1 } }),
            ResolvedReasoning::Effort(v) => json!({ "thinkingConfig": { "thinkingLevel": v } }),
            ResolvedReasoning::Budget(t) => json!({ "thinkingConfig": { "thinkingBudget": t } }),
        },
        "google-interactions" => match resolved {
            ResolvedReasoning::Disabled => json!({ "thinkingLevel": "minimal" }),
            ResolvedReasoning::Enabled => {
                json!({ "thinkingLevel": "high", "thinkingSummaries": "auto" })
            }
            ResolvedReasoning::Effort(v) => {
                json!({ "thinkingLevel": v, "thinkingSummaries": "auto" })
            }
            ResolvedReasoning::Budget(_) => return None,
        },
        "openai-responses"
        | "open-responses"
        | "openrouter-responses"
        | "xai-responses"
        | "meta-responses"
        | "vercel-ai-gateway-responses" => match resolved {
            ResolvedReasoning::Disabled | ResolvedReasoning::Effort("none") => {
                json!({ "reasoningEffort": "none" })
            }
            ResolvedReasoning::Effort(v) => json!({
                "reasoningEffort": v,
                "reasoningSummary": "auto",
                "include": ["reasoning.encrypted_content"],
            }),
            ResolvedReasoning::Enabled | ResolvedReasoning::Budget(_) => return None,
        },
        "openrouter-chat" => match resolved {
            ResolvedReasoning::Disabled => json!({ "reasoning": { "enabled": false } }),
            ResolvedReasoning::Enabled => json!({ "reasoning": { "enabled": true } }),
            ResolvedReasoning::Effort(v) => json!({ "reasoning": { "effort": v } }),
            ResolvedReasoning::Budget(t) => json!({ "reasoning": { "max_tokens": t } }),
        },
        "venice-chat" => match resolved {
            ResolvedReasoning::Disabled => json!({ "reasoning": { "enabled": false } }),
            ResolvedReasoning::Enabled => json!({ "reasoning": { "enabled": true } }),
            ResolvedReasoning::Effort(v) => json!({ "reasoningEffort": v }),
            ResolvedReasoning::Budget(_) => return None,
        },
        "alibaba-chat" => match resolved {
            ResolvedReasoning::Disabled => json!({ "enableThinking": false }),
            ResolvedReasoning::Enabled => json!({ "enableThinking": true }),
            ResolvedReasoning::Effort(v) => json!({ "reasoningEffort": v }),
            ResolvedReasoning::Budget(t) => {
                json!({ "enableThinking": true, "thinkingBudget": t })
            }
        },
        "alibaba-responses" => match resolved {
            ResolvedReasoning::Disabled => json!({ "enableThinking": false }),
            ResolvedReasoning::Enabled => json!({ "enableThinking": true }),
            ResolvedReasoning::Effort(v) => json!({ "reasoningEffort": v }),
            ResolvedReasoning::Budget(_) => return None,
        },
        "zai-chat" | "moonshot-chat" => match resolved {
            ResolvedReasoning::Disabled => json!({ "thinking": { "type": "disabled" } }),
            ResolvedReasoning::Enabled => json!({ "thinking": { "type": "enabled" } }),
            ResolvedReasoning::Effort(v) => json!({ "reasoningEffort": v }),
            ResolvedReasoning::Budget(_) => return None,
        },
        "minimax-chat" => match resolved {
            ResolvedReasoning::Disabled => json!({ "thinking": { "type": "disabled" } }),
            ResolvedReasoning::Enabled => json!({ "thinking": { "type": "adaptive" } }),
            ResolvedReasoning::Effort(v) => json!({ "reasoningEffort": v }),
            ResolvedReasoning::Budget(_) => return None,
        },
        "cohere-chat" => match resolved {
            ResolvedReasoning::Disabled => json!({ "thinking": { "type": "disabled" } }),
            ResolvedReasoning::Enabled => json!({ "thinking": { "type": "enabled" } }),
            ResolvedReasoning::Budget(t) => {
                json!({ "thinking": { "type": "enabled", "tokenBudget": t } })
            }
            ResolvedReasoning::Effort(_) => return None,
        },
        "vercel-ai-gateway-chat" | "vercel-ai-gateway-messages" => match resolved {
            ResolvedReasoning::Disabled => json!({ "thinking": { "type": "disabled" } }),
            ResolvedReasoning::Enabled => json!({ "thinking": { "type": "adaptive" } }),
            ResolvedReasoning::Effort(v) => json!({ "reasoningEffort": v }),
            ResolvedReasoning::Budget(t) => {
                json!({ "thinking": { "type": "enabled", "budgetTokens": t } })
            }
        },
        _ => match resolved {
            ResolvedReasoning::Disabled => json!({ "reasoningEffort": "none" }),
            ResolvedReasoning::Effort(v) => json!({ "reasoningEffort": v }),
            ResolvedReasoning::Enabled | ResolvedReasoning::Budget(_) => return None,
        },
    };
    obj(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::options::ReasoningBudget;

    fn caps(
        supported: Option<bool>,
        toggle: Option<bool>,
        effort: Option<Vec<ReasoningEffort>>,
        budget: Option<ReasoningBudget>,
    ) -> ReasoningCapabilities {
        ReasoningCapabilities {
            supported,
            toggle,
            effort,
            budget,
            ..Default::default()
        }
    }

    #[test]
    fn clamps_up_then_down_and_handles_always_on_and_other() {
        let always_on = caps(
            Some(true),
            None,
            Some(vec![
                ReasoningEffort::Low,
                ReasoningEffort::High,
                ReasoningEffort::Max,
            ]),
            None,
        );
        assert_eq!(
            lower_reasoning(&ReasoningEffort::None, Some(&always_on), "openai-chat", ""),
            obj(json!({ "reasoningEffort": "low" }))
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::Medium,
                Some(&always_on),
                "openai-chat",
                ""
            ),
            obj(json!({ "reasoningEffort": "high" }))
        );
        assert_eq!(
            lower_reasoning(&ReasoningEffort::XHigh, Some(&always_on), "openai-chat", ""),
            obj(json!({ "reasoningEffort": "max" }))
        );

        let capped = caps(
            Some(true),
            None,
            Some(vec![
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
            ]),
            None,
        );
        assert_eq!(
            lower_reasoning(&ReasoningEffort::Max, Some(&capped), "openai-chat", ""),
            obj(json!({ "reasoningEffort": "high" }))
        );

        let toggleable = caps(
            Some(true),
            Some(true),
            Some(vec![ReasoningEffort::Low, ReasoningEffort::High]),
            None,
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::None,
                Some(&toggleable),
                "anthropic-messages",
                ""
            ),
            obj(json!({ "thinking": { "type": "disabled" } }))
        );

        let off = caps(Some(false), None, None, None);
        assert_eq!(
            lower_reasoning(&ReasoningEffort::High, Some(&off), "openai-chat", ""),
            None
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::Other("future-effort".into()),
                Some(&capped),
                "openai-chat",
                ""
            ),
            obj(json!({ "reasoningEffort": "future-effort" }))
        );
        assert_eq!(
            lower_reasoning(&ReasoningEffort::XHigh, None, "openai-chat", ""),
            obj(json!({ "reasoningEffort": "xhigh" }))
        );
        assert_eq!(
            lower_reasoning(&ReasoningEffort::None, None, "meta-messages", ""),
            None
        );
    }

    #[test]
    fn lowers_toggle_and_budget_only_models() {
        let toggle = caps(Some(true), Some(true), None, None);
        assert_eq!(
            lower_reasoning(&ReasoningEffort::None, Some(&toggle), "alibaba-chat", ""),
            obj(json!({ "enableThinking": false }))
        );
        assert_eq!(
            lower_reasoning(&ReasoningEffort::High, Some(&toggle), "alibaba-chat", ""),
            obj(json!({ "enableThinking": true }))
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::None,
                Some(&toggle),
                "google-interactions",
                ""
            ),
            obj(json!({ "thinkingLevel": "minimal" }))
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::Low,
                Some(&toggle),
                "google-interactions",
                ""
            ),
            obj(json!({ "thinkingLevel": "high", "thinkingSummaries": "auto" }))
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::Low,
                Some(&toggle),
                "anthropic-messages",
                ""
            ),
            obj(json!({ "thinking": { "type": "adaptive", "display": "summarized" } }))
        );
        assert_eq!(
            lower_reasoning(&ReasoningEffort::High, Some(&toggle), "openai-chat", ""),
            None
        );

        let budget = caps(
            Some(true),
            Some(true),
            None,
            Some(ReasoningBudget {
                min: Some(1024),
                max: Some(12_000),
            }),
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::None,
                Some(&budget),
                "anthropic-messages",
                ""
            ),
            obj(json!({ "thinking": { "type": "disabled" } }))
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::Medium,
                Some(&budget),
                "anthropic-messages",
                ""
            ),
            obj(json!({ "thinking": { "type": "enabled", "budgetTokens": 8192 } }))
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::Max,
                Some(&budget),
                "anthropic-messages",
                ""
            ),
            obj(json!({ "thinking": { "type": "enabled", "budgetTokens": 12_000 } }))
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::High,
                Some(&budget),
                "bedrock-converse",
                "deepseek.v3.2"
            ),
            None
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::High,
                Some(&budget),
                "bedrock-converse",
                "amazon.nova-2-lite-v1:0"
            ),
            None
        );

        let always_on_budget = caps(
            Some(true),
            None,
            None,
            Some(ReasoningBudget {
                min: Some(128),
                max: Some(32_768),
            }),
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::None,
                Some(&always_on_budget),
                "gemini",
                ""
            ),
            obj(json!({ "thinkingConfig": { "thinkingBudget": 128 } }))
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::High,
                Some(&always_on_budget),
                "gemini",
                ""
            ),
            obj(json!({ "thinkingConfig": { "thinkingBudget": 16_384 } }))
        );
    }

    #[test]
    fn enables_summaries_and_encrypted_content_for_effort() {
        for protocol in [
            "openai-responses",
            "open-responses",
            "openrouter-responses",
            "xai-responses",
            "meta-responses",
            "vercel-ai-gateway-responses",
        ] {
            assert_eq!(
                lower_reasoning(&ReasoningEffort::None, None, protocol, ""),
                obj(json!({ "reasoningEffort": "none" })),
                "{protocol} none"
            );
            assert_eq!(
                lower_reasoning(&ReasoningEffort::Other("none".into()), None, protocol, ""),
                obj(json!({ "reasoningEffort": "none" })),
                "{protocol} other none"
            );
            assert_eq!(
                lower_reasoning(&ReasoningEffort::High, None, protocol, ""),
                obj(json!({
                    "reasoningEffort": "high",
                    "reasoningSummary": "auto",
                    "include": ["reasoning.encrypted_content"],
                })),
                "{protocol} high"
            );
        }
        assert_eq!(
            lower_reasoning(&ReasoningEffort::High, None, "alibaba-responses", ""),
            obj(json!({ "reasoningEffort": "high" }))
        );
        assert_eq!(
            lower_reasoning(&ReasoningEffort::Low, None, "google-interactions", ""),
            obj(json!({ "thinkingLevel": "low", "thinkingSummaries": "auto" }))
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::High,
                None,
                "anthropic-messages",
                "claude-opus-4-7"
            ),
            obj(json!({
                "thinking": { "type": "adaptive", "display": "summarized" },
                "effort": "high",
            }))
        );
        assert_eq!(
            lower_reasoning(
                &ReasoningEffort::High,
                None,
                "anthropic-messages",
                "MiniMax-M4"
            ),
            obj(json!({
                "thinking": { "type": "adaptive", "display": "summarized" },
                "effort": "high",
            }))
        );
        #[cfg(proto_anthropic_messages)]
        {
            assert_eq!(
                lower_reasoning(
                    &ReasoningEffort::High,
                    None,
                    "anthropic-messages",
                    "claude-opus-4-5"
                ),
                obj(json!({ "effort": "high" }))
            );
            assert_eq!(
                lower_reasoning(
                    &ReasoningEffort::High,
                    None,
                    "bedrock-converse",
                    "us.anthropic.claude-opus-4-5-20251101-v1:0"
                ),
                obj(json!({ "effort": "high" }))
            );
        }
    }

    #[cfg(all(
        feature = "openai",
        feature = "openrouter",
        feature = "anthropic",
        feature = "google"
    ))]
    #[test]
    fn merges_defaults_then_reasoning_then_native() {
        use crate::client::Client;
        use crate::provider::ModelDefinition;
        use crate::providers::anthropic::{Anthropic, AnthropicOptions, AnthropicThinking};
        use crate::providers::google::{Google, GoogleInteractionsOptions};
        use crate::providers::openai::{OpenAi, OpenAiResponsesOptions};
        use crate::providers::openrouter::{OpenRouter, OpenRouterOptions};
        use crate::schema::request::TextRequest;

        let client = Client::default();
        let model = OpenAi::from_env()
            .api_key("test")
            .model_with(
                "custom-model",
                ModelDefinition::default().native(
                    OpenAiResponsesOptions::default()
                        .reasoning_effort(ReasoningEffort::Low)
                        .include(["web_search_call.results"]),
                ),
            )
            .unwrap();
        let over_default = client
            .compile_request(
                &TextRequest::prompt(model.clone(), "hi").reasoning(ReasoningEffort::High),
            )
            .unwrap();
        assert_eq!(
            over_default.body["reasoning"],
            json!({ "effort": "high", "summary": "auto" })
        );
        assert_eq!(
            over_default.body["include"],
            json!(["web_search_call.results", "reasoning.encrypted_content"])
        );

        let over_reasoning = client
            .compile_request(
                &TextRequest::prompt(model, "hi")
                    .reasoning(ReasoningEffort::High)
                    .native(
                        OpenAiResponsesOptions::default()
                            .reasoning_effort(ReasoningEffort::Medium)
                            .reasoning_summary("concise")
                            .include(["web_search_call.results"]),
                    ),
            )
            .unwrap();
        assert_eq!(
            over_reasoning.body["reasoning"],
            json!({ "effort": "medium", "summary": "concise" })
        );
        assert_eq!(
            over_reasoning.body["include"],
            json!(["web_search_call.results"])
        );

        let claude = Anthropic::from_env()
            .api_key("test")
            .model("claude-opus-4-7");
        let claude_override = client
            .compile_request(
                &TextRequest::prompt(claude, "hi")
                    .reasoning(ReasoningEffort::High)
                    .native(
                        AnthropicOptions::default()
                            .thinking(AnthropicThinking::adaptive().display("omitted")),
                    ),
            )
            .unwrap();
        assert_eq!(
            claude_override.body["thinking"],
            json!({ "type": "adaptive", "display": "omitted" })
        );
        assert_eq!(
            claude_override.body["output_config"],
            json!({ "effort": "high" })
        );

        let interactions = Google::from_env()
            .api_key("test")
            .model_with("gemini-3.8-flash", ModelDefinition::api("interactions"))
            .unwrap();
        let interactions_override = client
            .compile_request(
                &TextRequest::prompt(interactions, "hi")
                    .reasoning(ReasoningEffort::High)
                    .native(GoogleInteractionsOptions::default().thinking_summaries("none")),
            )
            .unwrap();
        assert_eq!(
            interactions_override.body["generation_config"]["thinking_level"],
            json!("high")
        );
        assert_eq!(
            interactions_override.body["generation_config"]["thinking_summaries"],
            json!("none")
        );

        let or_model = OpenRouter::from_env().api_key("test").model("custom/model");
        let composed = client
            .compile_request(
                &TextRequest::prompt(or_model, "hi")
                    .reasoning(ReasoningEffort::High)
                    .native(OpenRouterOptions::new().reasoning(json!({ "exclude": true }))),
            )
            .unwrap();
        assert_eq!(
            composed.body["reasoning"],
            json!({ "effort": "high", "exclude": true })
        );
    }
    #[cfg(all(feature = "amazon-bedrock", feature = "catalog"))]
    #[test]
    fn lowers_bedrock_converse_reasoning_toggles_per_model_family() {
        use crate::client::Client;
        use crate::provider::ModelDefinition;
        use crate::providers::AmazonBedrock;
        use crate::schema::options::Capabilities;
        use crate::schema::request::TextRequest;

        let client = Client::default();
        let bedrock = AmazonBedrock::builder()
            .region("us-east-1")
            .api_key("test")
            .build()
            .unwrap();
        let fields = |model, level| {
            client
                .compile_request(&TextRequest::prompt(model, "hi").reasoning(level))
                .unwrap()
                .body["additionalModelRequestFields"]
                .clone()
        };

        let claude = bedrock.model("us.anthropic.claude-sonnet-4-6");
        assert_eq!(
            fields(claude.clone(), ReasoningEffort::None),
            json!({ "thinking": { "type": "disabled" } })
        );
        assert_eq!(
            fields(claude, ReasoningEffort::High),
            json!({
                "thinking": { "type": "adaptive", "display": "summarized" },
                "output_config": { "effort": "high" },
            })
        );

        let nova = bedrock.model("us.amazon.nova-2-lite-v1:0");
        assert_eq!(
            fields(nova.clone(), ReasoningEffort::None),
            json!({ "reasoningConfig": { "type": "disabled" } })
        );
        assert_eq!(
            fields(nova, ReasoningEffort::High),
            json!({ "reasoningConfig": { "type": "enabled", "maxReasoningEffort": "high" } })
        );
        let nova_toggle = bedrock
            .model_with(
                "amazon.nova-2-lite-v1:0",
                ModelDefinition::default().capabilities(Capabilities {
                    reasoning: Some(caps(Some(true), Some(true), None, None)),
                    ..Capabilities::default()
                }),
            )
            .unwrap();
        assert_eq!(
            fields(nova_toggle, ReasoningEffort::High),
            json!({ "reasoningConfig": { "type": "enabled" } })
        );

        for id in ["deepseek.v3.2", "qwen.qwen3-32b-v1:0"] {
            let model = bedrock.model(id);
            assert_eq!(
                fields(model.clone(), ReasoningEffort::None),
                json!({ "reasoning_effort": "none" }),
                "{id} none"
            );
            assert_eq!(
                fields(model, ReasoningEffort::High),
                json!({ "reasoning_effort": "high" }),
                "{id} high"
            );
        }
    }

    #[cfg(all(feature = "catalog", feature = "all-providers"))]
    #[test]
    fn every_bundled_catalog_language_model_compiles_with_reasoning() {
        use crate::catalog;
        use crate::client::Client;
        use crate::provider::{ModelDefinition, Provider};
        use crate::providers::*;
        use crate::schema::request::TextRequest;

        let providers: [(&str, Provider, &catalog::Catalog); 33] = [
            (
                "alibaba",
                Alibaba::region("ap-southeast-1")
                    .unwrap()
                    .api_key("test")
                    .into_provider(),
                catalog::alibaba(),
            ),
            (
                "amazon-bedrock",
                AmazonBedrock::builder()
                    .region("us-east-1")
                    .api_key("test")
                    .build()
                    .unwrap()
                    .into_provider(),
                catalog::amazon_bedrock(),
            ),
            (
                "anthropic",
                Anthropic::from_env().api_key("test").into_provider(),
                catalog::anthropic(),
            ),
            (
                "azure",
                Azure::resource("test")
                    .api_key("test")
                    .build()
                    .unwrap()
                    .into_provider(),
                catalog::azure(),
            ),
            (
                "baseten",
                Baseten::from_env().api_key("test").into_provider(),
                catalog::baseten(),
            ),
            (
                "byteplus",
                BytePlus::from_env().api_key("test").into_provider(),
                catalog::byteplus(),
            ),
            (
                "cerebras",
                Cerebras::from_env().api_key("test").into_provider(),
                catalog::cerebras(),
            ),
            (
                "cloudflare-ai-gateway",
                CloudflareAiGateway::account("test")
                    .build()
                    .api_key("test")
                    .into_provider(),
                catalog::cloudflare_ai_gateway(),
            ),
            (
                "cloudflare-workers-ai",
                CloudflareWorkersAi::account("test")
                    .build()
                    .api_key("test")
                    .into_provider(),
                catalog::cloudflare_workers_ai(),
            ),
            (
                "cohere",
                Cohere::from_env().api_key("test").into_provider(),
                catalog::cohere(),
            ),
            (
                "deepinfra",
                DeepInfra::from_env().api_key("test").into_provider(),
                catalog::deepinfra(),
            ),
            (
                "deepseek",
                DeepSeek::from_env().api_key("test").into_provider(),
                catalog::deepseek(),
            ),
            (
                "digitalocean",
                DigitalOcean::from_env().api_key("test").into_provider(),
                catalog::digitalocean(),
            ),
            (
                "elevenlabs",
                ElevenLabs::from_env().api_key("test").into_provider(),
                catalog::elevenlabs(),
            ),
            (
                "fireworks",
                Fireworks::from_env().api_key("test").into_provider(),
                catalog::fireworks(),
            ),
            (
                "google",
                Google::from_env().api_key("test").into_provider(),
                catalog::google(),
            ),
            (
                "google-vertex",
                GoogleVertex::builder()
                    .project("test")
                    .location("global")
                    .no_auth()
                    .build()
                    .into_provider(),
                catalog::google_vertex(),
            ),
            (
                "groq",
                Groq::from_env().api_key("test").into_provider(),
                catalog::groq(),
            ),
            (
                "meta",
                Meta::from_env().api_key("test").into_provider(),
                catalog::meta(),
            ),
            (
                "minimax",
                MiniMax::from_env().api_key("test").into_provider(),
                catalog::minimax(),
            ),
            (
                "mistral",
                Mistral::from_env().api_key("test").into_provider(),
                catalog::mistral(),
            ),
            (
                "moonshot",
                Moonshot::from_env().api_key("test").into_provider(),
                catalog::moonshot(),
            ),
            (
                "openai",
                OpenAi::from_env().api_key("test").into_provider(),
                catalog::openai(),
            ),
            (
                "opencode",
                OpenCode::from_env().api_key("test").into_provider(),
                catalog::opencode(),
            ),
            (
                "openrouter",
                OpenRouter::from_env().api_key("test").into_provider(),
                catalog::openrouter(),
            ),
            (
                "togetherai",
                TogetherAi::from_env().api_key("test").into_provider(),
                catalog::togetherai(),
            ),
            (
                "typesafe-ai",
                TypesafeAi::from_env().api_key("test").into_provider(),
                catalog::typesafe_ai(),
            ),
            (
                "venice",
                Venice::from_env().api_key("test").into_provider(),
                catalog::venice(),
            ),
            (
                "vercel-ai-gateway",
                VercelAiGateway::from_env().api_key("test").into_provider(),
                catalog::vercel_ai_gateway(),
            ),
            (
                "volcengine",
                Volcengine::from_env().api_key("test").into_provider(),
                catalog::volcengine(),
            ),
            (
                "xai",
                Xai::from_env().api_key("test").into_provider(),
                catalog::xai(),
            ),
            (
                "zai",
                Zai::from_env().api_key("test").into_provider(),
                catalog::zai(),
            ),
            (
                "zai-coding-plan",
                ZaiCodingPlan::from_env().api_key("test").into_provider(),
                catalog::zai_coding_plan(),
            ),
        ];

        let client = Client::default();
        let levels = [
            ReasoningEffort::None,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Max,
        ];
        let mut compiled_count = 0usize;
        for (name, provider, cat) in &providers {
            for (api_name, models) in &cat.apis {
                if !matches!(
                    api_name.as_str(),
                    "chat-completions"
                        | "responses"
                        | "messages"
                        | "generate-content"
                        | "interactions"
                        | "mistral-chat"
                        | "converse"
                        | "cohere-chat"
                ) {
                    continue;
                }
                for model_id in models.keys() {
                    let model = provider
                        .try_model_with(model_id, ModelDefinition::api(api_name.as_str()))
                        .unwrap_or_else(|e| panic!("{name}/{api_name}/{model_id}: {e}"));
                    for level in &levels {
                        let req =
                            TextRequest::prompt(model.clone(), "Hello").reasoning(level.clone());
                        client.compile_request(&req).unwrap_or_else(|e| {
                            panic!("{name}/{api_name}/{model_id} reasoning={level:?}: {e}")
                        });
                        compiled_count += 1;
                    }
                }
            }
        }
        assert!(compiled_count > 0);
    }
}
