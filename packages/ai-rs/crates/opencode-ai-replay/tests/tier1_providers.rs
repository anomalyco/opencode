//! In-place cassette conformance tests for all 61 Tier 1 router & OpenAI-compatible provider
//! cassettes under `packages/ai/test/fixtures/recordings/`.
//!
//! Every test replays the exact TypeScript cassette byte-for-byte with strict `http-recorder`
//! matching and asserts `transport.assert_exhausted()`.

use std::sync::Arc;

use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::{
    cerebras, cloudflare_ai_gateway, cloudflare_workers_ai, cohere, deepinfra, digitalocean, groq,
    mistral, openai_compatible, openrouter, venice, vercel_ai_gateway, xai,
};
use opencode_ai::schema::options::FreeformFormat;
use opencode_ai::{
    AiErrorReason, CachePolicy, Client, FinishReason, Freeform, HttpOptions, MediaAsset, MediaPart,
    Message, Model, StreamEvent, SystemPart, TextPart, TextRequest, ToolCallPart, ToolChoice,
    ToolDefinition, ToolResultContentPart, ToolResultPart, ToolResultValue, UserContentPart,
};
use opencode_ai_replay::{CassetteTransport, RedactOptions, ReplayOptions};
use serde_json::{Map, Value, json};

const PDF_CODE: &str = "ORCHID-7391";
const PDF_B64: &str = "JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvUmVzb3VyY2VzIDw8IC9Gb250IDw8IC9GMSA1IDAgUiA+PiA+PiAvQ29udGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA3NSA+PgpzdHJlYW0KQlQKL0YxIDE4IFRmCjcyIDcyMCBUZAooUERGIGNhc3NldHRlIHZlcmlmaWNhdGlvbiBjb2RlOiBPUkNISUQtNzM5MSkgVGoKRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzNjUgMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MzUKJSVFT0YK";

fn large_cacheable_system() -> String {
    "You are a concise, factual assistant. Answer precisely and avoid filler. Cite numbers when known. "
        .repeat(250)
}

fn client_for(cassette: &str, options: ReplayOptions) -> (Client, CassetteTransport) {
    let transport = CassetteTransport::load(cassette, options)
        .unwrap_or_else(|e| panic!("failed to load cassette {cassette}: {e}"));
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    (client, transport)
}

fn weather_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string" } },
        "required": ["city"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new("get_weather", "Get current weather for a city.", schema)
}

fn groq_weather_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string", "enum": ["Paris", "London"] } },
        "required": ["city"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new(
        "lookup_weather",
        "Look up the current weather for a city",
        schema,
    )
}

fn mistral_weather_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "city": { "type": "string", "enum": ["Paris"] } },
        "required": ["city"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new(
        "lookup_weather",
        "Look up the current weather for a city",
        schema,
    )
}

fn venice_rate_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "code": { "type": "string", "enum": ["ZEBRA", "MOOSE"] } },
        "required": ["code"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new(
        "lookup_rate",
        "Retrieve the private conversion rate for a code. Only this tool knows the rate.",
        schema,
    )
}

fn freeform_run_tool() -> ToolDefinition {
    let schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "code": { "type": "string" } },
        "required": ["code"],
        "additionalProperties": false
    }))
    .unwrap();
    ToolDefinition::new("run", "Run a Python snippet.", schema).freeform(Freeform::text())
}

fn cloudflare_replay_options(allow_anthropic_version: bool) -> ReplayOptions {
    let mut redact = RedactOptions::default();
    if allow_anthropic_version {
        redact
            .allow_request_headers
            .push("anthropic-version".into());
    }
    redact.url = Some(Arc::new(|url: &str| {
        let mut out = url.to_owned();
        if let Some(pos) = out.find("/client/v4/accounts/") {
            let after = &out[pos + "/client/v4/accounts/".len()..];
            if let Some(end) = after.find("/ai/v1/") {
                out = format!(
                    "{}/client/v4/accounts/{{account}}/ai/v1/{}",
                    &out[..pos],
                    &after[end + "/ai/v1/".len()..]
                );
            }
        }
        if let Some(pos) = out.find("gateway.ai.cloudflare.com/v1/") {
            let prefix_end = pos + "gateway.ai.cloudflare.com/v1/".len();
            let after = &out[prefix_end..];
            let parts: Vec<&str> = after.splitn(4, '/').collect();
            if parts.len() == 4 && (parts[2] == "anthropic" || parts[2] == "openai") {
                out = format!(
                    "{}{{account}}/{{gateway}}/{}/{}",
                    &out[..prefix_end],
                    parts[2],
                    parts[3]
                );
            }
        }
        out
    }));
    ReplayOptions {
        redact,
        ..ReplayOptions::default()
    }
}

async fn run_weather_tool_loop(
    client: &Client,
    first_req: TextRequest,
) -> (
    opencode_ai::TextResponse,
    opencode_ai::TextResponse,
    Vec<StreamEvent>,
    Vec<StreamEvent>,
) {
    let stream1 = client.stream(first_req.clone()).await.unwrap();
    let (first, events1) = opencode_ai_replay::collect_stream_events(stream1)
        .await
        .expect("step 1 finished");
    assert_eq!(first.finish.reason, FinishReason::ToolCalls);
    let calls = first.message.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "get_weather");
    assert_eq!(calls[0].input, json!({ "city": "Paris" }));

    let mut follow_up = first_req;
    follow_up
        .messages
        .push(Message::assistant(first.message.clone()));
    follow_up.messages.push(Message::tool(ToolResultPart::new(
        calls[0].id.clone(),
        calls[0].name.clone(),
        ToolResultValue::json(json!({ "temperature": 22, "condition": "sunny" })),
    )));

    let stream2 = client.stream(follow_up).await.unwrap();
    let (second, events2) = opencode_ai_replay::collect_stream_events(stream2)
        .await
        .expect("step 2 finished");
    assert_eq!(second.finish.reason, FinishReason::Stop);
    assert!(second.message.text().contains("Paris"));
    (first, second, events1, events2)
}

fn golden_weather_req(model: Model, max_tokens: u64, temperature: Option<f64>) -> TextRequest {
    let mut req = TextRequest::prompt(model, "What is the weather in Paris?")
        .system("Use the get_weather tool exactly once. After the tool result, reply exactly: Paris is sunny.")
        .tools([weather_tool()])
        .cache(CachePolicy::None)
        .max_tokens(max_tokens);
    if let Some(t) = temperature {
        req = req.temperature(t);
    }
    req
}

// =============================================================================
// 1. Cerebras (3 cassettes)
// =============================================================================

#[tokio::test]
async fn replays_cerebras_all_cassettes() {
    let model = cerebras::Cerebras::from_env()
        .api_key("fixture")
        .model("gpt-oss-120b");

    // 1. text
    {
        let (client, transport) = client_for(
            "cerebras-chat/cerebras-gpt-oss-120b-text",
            ReplayOptions::default(),
        );
        let req = TextRequest::prompt(model.clone(), "Reply exactly with: Hello!")
            .system("You are concise.")
            .cache(CachePolicy::None)
            .max_tokens(256);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::Stop);
        assert!(res.message.text().trim().starts_with("Hello"));
        transport.assert_exhausted();
    }

    // 2. tool-call
    {
        let (client, transport) = client_for(
            "cerebras-chat/cerebras-gpt-oss-120b-tool-call",
            ReplayOptions::default(),
        );
        let req = TextRequest::prompt(model.clone(), "Call get_weather with city exactly Paris.")
            .system("Call tools exactly as requested.")
            .tools([weather_tool()])
            .tool_choice(ToolChoice::tool("get_weather"))
            .cache(CachePolicy::None)
            .max_tokens(512);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::ToolCalls);
        assert_eq!(
            res.message.tool_calls()[0].input,
            json!({ "city": "Paris" })
        );
        transport.assert_exhausted();
    }

    // 3. tool-loop
    {
        let (client, transport) = client_for(
            "cerebras-chat/cerebras-gpt-oss-120b-tool-loop",
            ReplayOptions::default(),
        );
        let req = golden_weather_req(model.clone(), 512, None);
        let (_, second, _, _) = run_weather_tool_loop(&client, req).await;
        assert!(second.message.text().trim().starts_with("Paris is sunny"));
        transport.assert_exhausted();
    }
}

// =============================================================================
// 2. DeepInfra (3 cassettes)
// =============================================================================

#[tokio::test]
async fn replays_deepinfra_all_cassettes() {
    let model = deepinfra::DeepInfra::from_env()
        .api_key("fixture")
        .model("meta-llama/Llama-3.3-70B-Instruct-Turbo");

    // 1. text
    {
        let (client, transport) = client_for(
            "deepinfra-chat/deepinfra-llama-3-3-70b-text",
            ReplayOptions::default(),
        );
        let req = TextRequest::prompt(model.clone(), "Reply exactly with: Hello!")
            .system("You are concise.")
            .cache(CachePolicy::None)
            .max_tokens(40)
            .temperature(0.0);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::Stop);
        assert!(res.message.text().trim().starts_with("Hello"));
        transport.assert_exhausted();
    }

    // 2. tool-call
    {
        let (client, transport) = client_for(
            "deepinfra-chat/deepinfra-llama-3-3-70b-tool-call",
            ReplayOptions::default(),
        );
        let req = TextRequest::prompt(model.clone(), "Call get_weather with city exactly Paris.")
            .system("Call tools exactly as requested.")
            .tools([weather_tool()])
            .tool_choice(ToolChoice::tool("get_weather"))
            .cache(CachePolicy::None)
            .max_tokens(80)
            .temperature(0.0);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::ToolCalls);
        assert_eq!(
            res.message.tool_calls()[0].input,
            json!({ "city": "Paris" })
        );
        transport.assert_exhausted();
    }

    // 3. tool-loop
    {
        let (client, transport) = client_for(
            "deepinfra-chat/deepinfra-llama-3-3-70b-tool-loop",
            ReplayOptions::default(),
        );
        let req = golden_weather_req(model.clone(), 80, Some(0.0));
        let (_, second, _, _) = run_weather_tool_loop(&client, req).await;
        assert!(second.message.text().trim().starts_with("Paris is sunny"));
        transport.assert_exhausted();
    }
}

// =============================================================================
// 3. Cloudflare AI Gateway (6 cassettes) & Cloudflare Workers AI (2 cassettes)
// =============================================================================

#[tokio::test]
async fn replays_cloudflare_all_cassettes() {
    let gw_cfg = || {
        cloudflare_ai_gateway::CloudflareAiGatewayConfig::account("fixture-account")
            .gateway_api_key("fixture")
    };

    // 1. Gateway Workers AI Llama text
    {
        let (client, transport) = client_for(
            "cloudflare-ai-gateway/cloudflare-ai-gateway-workers-ai-llama-3-1-8b-text",
            cloudflare_replay_options(false),
        );
        let model = cloudflare_ai_gateway::CloudflareAiGateway::from_config(gw_cfg())
            .model("workers-ai/@cf/meta/llama-3.1-8b-instruct");
        let req = TextRequest::prompt(model, "Reply exactly with: Hello!")
            .system("You are concise.")
            .cache(CachePolicy::None)
            .max_tokens(40)
            .temperature(0.0);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::Stop);
        assert!(res.message.text().trim().starts_with("Hello"));
        transport.assert_exhausted();
    }

    // 2. Gateway Workers AI GPT-OSS tool-call
    {
        let (client, transport) = client_for(
            "cloudflare-ai-gateway/cloudflare-ai-gateway-workers-ai-gpt-oss-20b-tools-tool-call",
            cloudflare_replay_options(false),
        );
        let model = cloudflare_ai_gateway::CloudflareAiGateway::from_config(gw_cfg())
            .model("workers-ai/@cf/openai/gpt-oss-20b");
        let req = TextRequest::prompt(model, "Call get_weather with city exactly Paris.")
            .system("Call tools exactly as requested.")
            .tools([weather_tool()])
            .tool_choice(ToolChoice::tool("get_weather"))
            .cache(CachePolicy::None)
            .max_tokens(120)
            .temperature(0.0);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::ToolCalls);
        assert_eq!(
            res.message.tool_calls()[0].input,
            json!({ "city": "Paris" })
        );
        transport.assert_exhausted();
    }

    // 3. Gateway Claude Haiku 4.5 text (Messages)
    {
        let (client, transport) = client_for(
            "cloudflare-ai-gateway/cloudflare-ai-gateway-claude-haiku-4-5-text",
            cloudflare_replay_options(true),
        );
        let model = cloudflare_ai_gateway::CloudflareAiGateway::from_config(gw_cfg())
            .model("anthropic/claude-haiku-4.5");
        let req = TextRequest::prompt(model, "Reply exactly with: Hello!")
            .system("You are concise.")
            .cache(CachePolicy::None)
            .max_tokens(40)
            .temperature(0.0);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::Stop);
        assert!(res.message.text().trim().starts_with("Hello"));
        transport.assert_exhausted();
    }

    // 4. Gateway Claude Haiku 4.5 tool-loop (Messages)
    {
        let (client, transport) = client_for(
            "cloudflare-ai-gateway/cloudflare-ai-gateway-claude-haiku-4-5-tool-loop",
            cloudflare_replay_options(true),
        );
        let model = cloudflare_ai_gateway::CloudflareAiGateway::from_config(gw_cfg())
            .model("anthropic/claude-haiku-4.5");
        let req = golden_weather_req(model, 80, Some(0.0));
        let (_, second, _, _) = run_weather_tool_loop(&client, req).await;
        assert!(second.message.text().trim().starts_with("Paris is sunny"));
        transport.assert_exhausted();
    }

    // 5. Gateway OpenAI GPT-5 Nano text (Responses)
    {
        let (client, transport) = client_for(
            "cloudflare-ai-gateway/cloudflare-ai-gateway-openai-gpt-5-nano-text",
            cloudflare_replay_options(false),
        );
        let model = cloudflare_ai_gateway::CloudflareAiGateway::from_config(gw_cfg())
            .model("openai/gpt-5-nano");
        let req = TextRequest::prompt(model, "Reply exactly with: Hello!")
            .system("You are concise.")
            .cache(CachePolicy::None)
            .max_tokens(2000);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::Stop);
        assert!(res.message.text().trim().starts_with("Hello"));
        transport.assert_exhausted();
    }

    // 6. Gateway OpenAI GPT-5 Nano tool-loop (Responses)
    {
        let (client, transport) = client_for(
            "cloudflare-ai-gateway/cloudflare-ai-gateway-openai-gpt-5-nano-tool-loop",
            cloudflare_replay_options(false),
        );
        let model = cloudflare_ai_gateway::CloudflareAiGateway::from_config(gw_cfg())
            .model("openai/gpt-5-nano");
        let req = golden_weather_req(model, 2000, None);
        let (_, second, _, _) = run_weather_tool_loop(&client, req).await;
        assert!(second.message.text().trim().starts_with("Paris is sunny"));
        transport.assert_exhausted();
    }

    // 7. Workers AI Llama text
    let workers_prov = cloudflare_workers_ai::CloudflareWorkersAi::from_config(
        cloudflare_workers_ai::CloudflareWorkersAiConfig::account("fixture-account"),
    )
    .api_key("fixture");
    {
        let (client, transport) = client_for(
            "cloudflare-workers-ai/cloudflare-workers-ai-llama-3-1-8b-text",
            cloudflare_replay_options(false),
        );
        let req = TextRequest::prompt(
            workers_prov.model("@cf/meta/llama-3.1-8b-instruct"),
            "Reply exactly with: Hello!",
        )
        .system("You are concise.")
        .cache(CachePolicy::None)
        .max_tokens(40)
        .temperature(0.0);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::Stop);
        assert!(res.message.text().trim().starts_with("Hello"));
        transport.assert_exhausted();
    }

    // 8. Workers AI GPT-OSS tool-call
    {
        let (client, transport) = client_for(
            "cloudflare-workers-ai/cloudflare-workers-ai-gpt-oss-20b-tools-tool-call",
            cloudflare_replay_options(false),
        );
        let req = TextRequest::prompt(
            workers_prov.model("@cf/openai/gpt-oss-20b"),
            "Call get_weather with city exactly Paris.",
        )
        .system("Call tools exactly as requested.")
        .tools([weather_tool()])
        .tool_choice(ToolChoice::tool("get_weather"))
        .cache(CachePolicy::None)
        .max_tokens(120)
        .temperature(0.0);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::ToolCalls);
        assert_eq!(
            res.message.tool_calls()[0].input,
            json!({ "city": "Paris" })
        );
        transport.assert_exhausted();
    }
}

// =============================================================================
// 4. Cohere (4 cassettes: 3 native v2 + 1 OpenAI-compatible chat)
// =============================================================================

#[tokio::test]
async fn replays_cohere_all_cassettes() {
    let prov = cohere::Cohere::from_env().api_key("fixture");

    // 1. streams-native-text-and-usage
    {
        let (client, transport) = client_for(
            "cohere/streams-native-text-and-usage",
            ReplayOptions::default(),
        );
        let req = TextRequest::prompt(prov.model("command-a-03-2025"), "Reply exactly: OK")
            .max_tokens(64);
        let res = client.generate(req).await.unwrap();
        assert!(res.message.text().trim().starts_with("OK"));
        assert_eq!(res.finish.reason, FinishReason::Stop);
        assert_eq!(res.finish.raw.as_deref(), Some("COMPLETE"));
        let u = res.usage.expect("usage");
        assert!(u.input_tokens.unwrap_or(0) > 0);
        assert!(u.output_tokens.unwrap_or(0) > 0);
        assert!(
            u.native
                .as_ref()
                .and_then(|m| m.get("cohere"))
                .and_then(|c| c.get("billed_units"))
                .is_some()
        );
        transport.assert_exhausted();
    }

    // 2. streams-native-thinking-with-a-budget
    {
        let (client, transport) = client_for(
            "cohere/streams-native-thinking-with-a-budget",
            ReplayOptions::default(),
        );
        let req = TextRequest::prompt(
            prov.model("command-a-reasoning-08-2025"),
            "What is 17 times 23? Answer briefly.",
        )
        .native(cohere::CohereOptions::new().thinking(cohere::CohereThinking::enabled(Some(128))))
        .max_tokens(2048);
        let res = client.generate(req).await.unwrap();
        assert!(!res.message.reasoning().is_empty());
        assert!(res.message.text().contains("391"));
        let u = res.usage.expect("usage");
        assert!(u.reasoning_tokens.unwrap_or(0) > 0);
        assert!(u.reasoning_tokens.unwrap_or(0) <= 128);
        transport.assert_exhausted();
    }

    // 3. continues-a-native-tool-call
    {
        let (client, transport) = client_for(
            "cohere/continues-a-native-tool-call",
            ReplayOptions::default(),
        );
        let req = TextRequest::prompt(
            prov.model("command-a-plus-05-2026"),
            "What is the weather in Paris?",
        )
        .system_parts([
            SystemPart::new("Use the get_weather tool exactly once."),
            SystemPart::new("After the tool result, reply exactly: Paris is sunny."),
        ])
        .tools([weather_tool()])
        .cache(CachePolicy::None)
        .max_tokens(2048);
        let (_, _, events1, _) = run_weather_tool_loop(&client, req).await;
        assert!(
            events1
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolInputDelta(_)))
        );
        transport.assert_exhausted();
    }

    // 4. streams-compatible-chat-reasoning
    {
        let (client, transport) = client_for(
            "cohere/streams-compatible-chat-reasoning",
            ReplayOptions::default(),
        );
        let model = prov
            .model_with(
                "command-a-reasoning-08-2025",
                ModelDefinition::api("chat-completions"),
            )
            .unwrap();
        let req = TextRequest::prompt(model, "What is 17 times 23? Answer briefly.")
            .reasoning(opencode_ai::ReasoningEffort::High)
            .max_tokens(2048);
        let res = client.generate(req).await.unwrap();
        assert!(!res.message.reasoning().is_empty());
        assert!(res.message.text().contains("391"));
        assert_eq!(res.finish.reason, FinishReason::Stop);
        let u = res.usage.expect("usage");
        assert!(u.input_tokens.unwrap_or(0) > 0);
        assert!(u.reasoning_tokens.unwrap_or(0) > 0);
        transport.assert_exhausted();
    }
}

// =============================================================================
// 5. Groq (4 cassettes)
// =============================================================================

#[tokio::test]
async fn replays_groq_all_cassettes() {
    // 1. streams-text-with-usage
    {
        let (client, transport) = client_for(
            "groq-chat/streams-text-with-usage",
            ReplayOptions::default(),
        );
        let model = groq::Groq::from_env()
            .api_key("fixture")
            .model_with(
                "openai/gpt-oss-20b",
                ModelDefinition::default().native(
                    groq::GroqOptions::default()
                        .include_reasoning(false)
                        .reasoning_effort("low")
                        .service_tier("on_demand")
                        .user("recorded-test"),
                ),
            )
            .unwrap();
        let req = TextRequest::prompt(model, "Reply with exactly one word: hello").max_tokens(512);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.message.text().trim().to_ascii_lowercase(), "hello");
        assert!(res.message.reasoning().is_empty());
        assert!(res.usage.as_ref().and_then(|u| u.input_tokens).unwrap_or(0) > 0);
        transport.assert_exhausted();
    }

    // 2. continues-qwen-parallel-tool-calls & 3. replays-gpt-oss-reasoning-through-a-tool-loop
    for (cassette, model_id, opts, cities, has_reasoning) in [
        (
            "groq-chat/continues-qwen-parallel-tool-calls",
            "qwen/qwen3.6-27b",
            groq::GroqOptions::default()
                .parallel_tool_calls(true)
                .reasoning_effort("none"),
            vec!["Paris", "London"],
            false,
        ),
        (
            "groq-chat/replays-gpt-oss-reasoning-through-a-tool-loop",
            "openai/gpt-oss-20b",
            groq::GroqOptions::default()
                .include_reasoning(true)
                .reasoning_effort("low"),
            vec!["Paris"],
            true,
        ),
    ] {
        let (client, transport) = client_for(cassette, ReplayOptions::default());
        let model = groq::Groq::from_env()
            .api_key("fixture")
            .model_with(model_id, ModelDefinition::default().native(opts))
            .unwrap();
        let prompt = format!(
            "Look up the current weather in {}. Call lookup_weather once for each city in the same response before answering. After receiving all results, report each city's weather in one short sentence.",
            cities.join(" and ")
        );
        let req = TextRequest::prompt(model, prompt)
            .tools([groq_weather_tool()])
            .tool_choice(ToolChoice::required())
            .max_tokens(1536);

        let first = client.generate(req.clone()).await.unwrap();
        assert_eq!(first.finish.reason, FinishReason::ToolCalls);
        assert_eq!(first.message.tool_calls().len(), cities.len());
        if has_reasoning {
            assert!(!first.message.reasoning().is_empty());
        }

        let mut follow = req;
        follow.tool_choice = Some(ToolChoice::none());
        follow
            .messages
            .push(Message::assistant(first.message.clone()));
        for call in first.message.tool_calls() {
            follow.messages.push(Message::tool(ToolResultPart::new(
                call.id.clone(),
                call.name.clone(),
                ToolResultValue::json(json!({ "condition": "sunny", "temperature": "18C" })),
            )));
        }

        let second = client.generate(follow).await.unwrap();
        assert_eq!(second.finish.reason, FinishReason::Stop);
        assert!(second.message.text().to_ascii_lowercase().contains("sunny"));
        for city in &cities {
            assert!(second.message.text().contains(city));
        }
        transport.assert_exhausted();
    }

    // 4. streams-qwen-parsed-reasoning
    {
        let (client, transport) = client_for(
            "groq-chat/streams-qwen-parsed-reasoning",
            ReplayOptions::default(),
        );
        let model = groq::Groq::from_env()
            .api_key("fixture")
            .model_with(
                "qwen/qwen3.6-27b",
                ModelDefinition::default()
                    .native(groq::GroqOptions::default().reasoning_effort("default")),
            )
            .unwrap();
        let req = TextRequest::prompt(
            model,
            "What is 173 multiplied by 219? Think through the arithmetic, then reply with only the final integer.",
        )
        .max_tokens(2048);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.message.text().replace(',', "").trim(), "37887");
        assert!(!res.message.text().contains("<think>"));
        assert!(!res.message.reasoning().is_empty());
        assert!(
            res.usage
                .as_ref()
                .and_then(|u| u.native.as_ref())
                .is_some_and(|m| m.contains_key("groq"))
        );
        transport.assert_exhausted();
    }
}

// =============================================================================
// 6. Mistral (4 cassettes: 3 mistral-chat + 1 mistral-chat-glm)
// =============================================================================

#[tokio::test]
async fn replays_mistral_all_cassettes() {
    // 1. streams-text-with-usage
    {
        let (client, transport) = client_for(
            "mistral-chat/streams-text-with-usage",
            ReplayOptions::default(),
        );
        let model = mistral::Mistral::from_env()
            .api_key("fixture")
            .model_with(
                "mistral-small-latest",
                ModelDefinition::default().native(
                    mistral::MistralOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::None),
                ),
            )
            .unwrap();
        let req = TextRequest::prompt(model, "Reply with exactly one word: hello")
            .max_tokens(40)
            .temperature(0.0);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::Stop);
        assert!(res.usage.as_ref().and_then(|u| u.input_tokens).unwrap_or(0) > 0);
        transport.assert_exhausted();
    }

    // 2. replays-native-reasoning
    {
        let (client, transport) = client_for(
            "mistral-chat/replays-native-reasoning",
            ReplayOptions::default(),
        );
        let model = mistral::Mistral::from_env()
            .api_key("fixture")
            .model_with(
                "mistral-small-latest",
                ModelDefinition::default().native(
                    mistral::MistralOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::High),
                ),
            )
            .unwrap();
        let first_req = TextRequest::prompt(
            model,
            "Calculate 17 multiplied by 23. Think briefly, then reply with only the integer.",
        )
        .max_tokens(512)
        .temperature(0.0);
        let first = client.generate(first_req.clone()).await.unwrap();
        assert_eq!(first.message.text().trim(), "391");
        assert!(!first.message.reasoning().is_empty());

        let mut follow = first_req;
        follow.messages.push(Message::assistant(first.message));
        follow
            .messages
            .push(Message::user("Reply with exactly: Done."));
        follow.max_tokens = Some(256);
        let second = client.generate(follow).await.unwrap();
        assert_eq!(second.finish.reason, FinishReason::Stop);
        assert!(second.message.text().contains("Done"));
        transport.assert_exhausted();
    }

    // 3. drives-a-tool-loop
    {
        let (client, transport) =
            client_for("mistral-chat/drives-a-tool-loop", ReplayOptions::default());
        let model = mistral::Mistral::from_env()
            .api_key("fixture")
            .model_with(
                "mistral-small-latest",
                ModelDefinition::default().native(
                    mistral::MistralOptions::new()
                        .reasoning_effort(opencode_ai::ReasoningEffort::None),
                ),
            )
            .unwrap();
        let first_req = TextRequest::prompt(model, "What is the weather?")
            .system_parts([
                SystemPart::new("Call lookup_weather exactly once with Paris."),
                SystemPart::new("After the tool result, describe the weather briefly."),
            ])
            .tools([mistral_weather_tool()])
            .tool_choice(ToolChoice::tool("lookup_weather"))
            .max_tokens(160)
            .temperature(0.0);
        let first = client.generate(first_req.clone()).await.unwrap();
        assert_eq!(first.finish.reason, FinishReason::ToolCalls);
        let call = first.message.tool_calls()[0];
        assert_eq!(call.name, "lookup_weather");
        assert_eq!(call.input, json!({ "city": "Paris" }));

        let mut follow = first_req;
        follow.tool_choice = Some(ToolChoice::none());
        follow
            .messages
            .push(Message::assistant(first.message.clone()));
        follow.messages.push(Message::tool(ToolResultPart::new(
            call.id.clone(),
            call.name.clone(),
            ToolResultValue::json(json!({ "condition": "sunny", "temperature": "18C" })),
        )));
        let second = client.generate(follow).await.unwrap();
        assert_eq!(second.finish.reason, FinishReason::Stop);
        assert!(second.message.text().to_ascii_lowercase().contains("sunny"));
        transport.assert_exhausted();
    }

    // 4. mistral-chat-glm/streams-an-indexed-tool-call
    {
        let (client, transport) = client_for(
            "mistral-chat-glm/streams-an-indexed-tool-call",
            ReplayOptions::default(),
        );
        let model = mistral::Mistral::from_env()
            .api_key("fixture")
            .model("zai-glm-5-2");
        let req = TextRequest::prompt(model, "What is the weather?")
            .system("Call lookup_weather exactly once with Paris.")
            .tools([mistral_weather_tool()])
            .tool_choice(ToolChoice::tool("lookup_weather"))
            .max_tokens(256)
            .temperature(0.0);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::ToolCalls);
        assert_eq!(res.message.tool_calls()[0].name, "lookup_weather");
        assert_eq!(
            res.message.tool_calls()[0].input,
            json!({ "city": "Paris" })
        );
        transport.assert_exhausted();
    }
}

// =============================================================================
// 7. DigitalOcean Chat (4 cassettes)
// =============================================================================

#[tokio::test]
async fn replays_digitalocean_chat_all_cassettes() {
    for (id, cache_cassette, tool_cassette, max_tokens, effort) in [
        (
            "anthropic-claude-haiku-4.5",
            "digitalocean-chat/haiku-reuses-a-cached-prompt",
            "digitalocean-chat/haiku-continues-a-tool-call-with-cache-markers",
            128u64,
            None,
        ),
        (
            "openai-gpt-5-nano",
            "digitalocean-chat/gpt-nano-reuses-a-cached-prompt",
            "digitalocean-chat/gpt-nano-continues-a-tool-call-with-cache-markers",
            1024u64,
            Some("minimal"),
        ),
    ] {
        let prov = digitalocean::DigitalOcean::from_env().api_key("fixture");
        let mut def = ModelDefinition::default();
        if let Some(e) = effort {
            def = def.native(
                openrouter::OpenRouterOptions::new()
                    .reasoning_effort(opencode_ai::ReasoningEffort::from(e)),
            );
        }
        let model = prov.model_with(id, def).unwrap();

        // 1. reuses-a-cached-prompt
        {
            let (client, transport) = client_for(cache_cassette, ReplayOptions::default());
            let req = TextRequest::prompt(model.clone(), "Reply exactly: OK")
                .system(large_cacheable_system())
                .affinity(format!("digitalocean-recorded-{id}"))
                .max_tokens(max_tokens);
            let first = client.generate(req.clone()).await.unwrap();
            let second = client.generate(req).await.unwrap();
            assert!(first.message.text().trim().starts_with("OK"));
            assert!(second.message.text().trim().starts_with("OK"));
            let u2 = second.usage.expect("second usage");
            assert!(u2.cache_read_input_tokens.unwrap_or(0) > 0);
            transport.assert_exhausted();
        }

        // 2. continues-a-tool-call-with-cache-markers
        {
            let (client, transport) = client_for(tool_cassette, ReplayOptions::default());
            let req = golden_weather_req(model.clone(), max_tokens, None).cache(CachePolicy::Auto);
            run_weather_tool_loop(&client, req).await;
            transport.assert_exhausted();
        }
    }
}

// =============================================================================
// 8. OpenRouter & Vercel AI Gateway Chat Reasoning (4 cassettes)
// =============================================================================

#[tokio::test]
async fn replays_openrouter_and_vercel_chat_reasoning_cassettes() {
    let or_model = openrouter::OpenRouter::from_env()
        .api_key("fixture")
        .model_with(
            "anthropic/claude-sonnet-4.6",
            ModelDefinition::default().native(
                openrouter::OpenRouterOptions::new().reasoning(json!({ "max_tokens": 1024 })),
            ),
        )
        .unwrap();

    let mut vg_body = Map::new();
    vg_body.insert(
        "reasoning".into(),
        json!({ "enabled": true, "max_tokens": 1024 }),
    );
    let vg_model = openai_compatible::OpenAiCompatible::with_id(
        "vercel-ai-gateway",
        "https://ai-gateway.vercel.sh/v1",
    )
    .api_key("fixture")
    .model_with(
        "anthropic/claude-sonnet-4.6",
        ModelDefinition::default().http(HttpOptions::default().body(vg_body)),
    )
    .unwrap();

    for (base_cassette, loop_cassette, model) in [
        (
            "openrouter-reasoning",
            "openrouter-reasoning-tool-loop",
            or_model,
        ),
        (
            "vercel-ai-gateway-reasoning",
            "vercel-ai-gateway-reasoning-tool-loop",
            vg_model,
        ),
    ] {
        // 1. reasoning
        {
            let (client, transport) = client_for(base_cassette, ReplayOptions::default());
            let req = TextRequest::prompt(model.clone(), "What is 173 multiplied by 219?")
                .system("Think through the arithmetic, then reply with only the final integer.")
                .max_tokens(1536)
                .temperature(0.0);
            let res = client.generate(req).await.unwrap();
            assert_eq!(res.message.text().replace(',', "").trim(), "37887");
            assert!(!res.message.reasoning().is_empty());
            transport.assert_exhausted();
        }

        // 2. reasoning-tool-loop
        {
            let (client, transport) = client_for(loop_cassette, ReplayOptions::default());
            let req = golden_weather_req(model.clone(), 1536, None);
            let (_, second, _, _) = run_weather_tool_loop(&client, req).await;
            assert!(second.message.text().trim().starts_with("Paris is sunny"));
            transport.assert_exhausted();
        }
    }
}

// =============================================================================
// 9. OpenRouter / DigitalOcean / Venice Responses Routes (9 cassettes)
// =============================================================================

#[tokio::test]
async fn replays_responses_routes_all_cassettes() {
    let targets = [
        (
            "openrouter",
            "openrouter-responses/streams-text",
            "openrouter-responses/continues-a-tool-call",
            "openrouter-responses/calls-a-freeform-text-tool",
            openrouter::OpenRouter::from_env()
                .api_key("fixture")
                .into_provider(),
            "openai/gpt-5.4-mini",
        ),
        (
            "digitalocean",
            "digitalocean-responses/streams-text",
            "digitalocean-responses/continues-a-tool-call",
            "digitalocean-responses/calls-a-freeform-text-tool",
            digitalocean::DigitalOcean::from_env()
                .api_key("fixture")
                .into_provider(),
            "openai-gpt-5.4-mini",
        ),
        (
            "venice",
            "venice-responses/streams-text",
            "venice-responses/continues-a-tool-call",
            "venice-responses/calls-a-freeform-text-tool",
            venice::Venice::from_env()
                .api_key("fixture")
                .into_provider(),
            "openai-gpt-54-mini",
        ),
    ];

    for (provider_name, text_cassette, loop_cassette, freeform_cassette, provider, model_id) in
        targets
    {
        let model = provider
            .try_model_with(model_id, ModelDefinition::api("responses"))
            .unwrap();
        // 1. streams-text
        {
            let (client, transport) = client_for(text_cassette, ReplayOptions::default());
            let req = TextRequest::prompt(model.clone(), "Reply exactly: OK").max_tokens(64);
            let res = client.generate(req).await.unwrap();
            assert_eq!(res.finish.reason, FinishReason::Stop);
            assert!(res.message.text().trim().starts_with("OK"));
            assert!(
                res.usage
                    .as_ref()
                    .and_then(|u| u.output_tokens)
                    .unwrap_or(0)
                    > 0
            );
            transport.assert_exhausted();
        }

        // 2. continues-a-tool-call
        {
            let (client, transport) = client_for(loop_cassette, ReplayOptions::default());
            let req = TextRequest::prompt(model.clone(), "What is the weather in Paris?")
                .system("Use the get_weather tool, then answer in one short sentence.")
                .tools([weather_tool()])
                .cache(CachePolicy::None)
                .max_tokens(256);
            run_weather_tool_loop(&client, req).await;
            transport.assert_exhausted();
        }

        // 3. calls-a-freeform-text-tool
        {
            let (client, transport) = client_for(freeform_cassette, ReplayOptions::default());
            let mut caps = model.capabilities().clone();
            caps.freeform_tools = Some(vec![FreeformFormat::Text]);
            let ff_model = provider
                .try_model_with(
                    model_id,
                    ModelDefinition::api("responses").capabilities(caps),
                )
                .unwrap();
            let req = TextRequest::prompt(
                ff_model,
                "Use the run tool to execute exactly this code: print(1)",
            )
            .tools([freeform_run_tool()])
            .tool_choice(ToolChoice::required())
            .max_tokens(256);
            let res = client.generate(req).await.unwrap();
            assert_eq!(res.finish.reason, FinishReason::ToolCalls);
            let calls = res.message.tool_calls();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].name, "run");
            assert!(
                calls[0]
                    .input
                    .get("code")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.contains("print(1)"))
            );
            assert_eq!(
                calls[0]
                    .native
                    .as_ref()
                    .and_then(|m| m.get(provider_name))
                    .and_then(|m| m.get("custom"))
                    .and_then(Value::as_bool),
                Some(true)
            );
            transport.assert_exhausted();
        }
    }
}

// =============================================================================
// 10. Venice Chat (7 cassettes)
// =============================================================================

#[tokio::test]
async fn replays_venice_chat_all_cassettes() {
    let prov = venice::Venice::from_env().api_key("fixture");

    // 1..4 reasoning + tool-loop + follow-up (3 interactions each)
    for (model_id, cassette, effort) in [
        (
            "deepseek-v4-flash",
            "venice-chat/deepseek-v4-flash-preserves-reasoning-through-a-tool-loop-and-follow-up",
            None,
        ),
        (
            "claude-opus-4-8",
            "venice-chat/claude-opus-4-8-preserves-reasoning-through-a-tool-loop-and-follow-up",
            Some("high"),
        ),
        (
            "gemini-3-1-pro-preview",
            "venice-chat/gemini-3-1-pro-preview-preserves-reasoning-through-a-tool-loop-and-follow-up",
            Some("high"),
        ),
        (
            "openai-gpt-54-mini",
            "venice-chat/openai-gpt-54-mini-preserves-reasoning-through-a-tool-loop-and-follow-up",
            None,
        ),
    ] {
        let (client, transport) = client_for(cassette, ReplayOptions::default());
        let model = prov
            .model_with(model_id, ModelDefinition::api("chat-completions"))
            .unwrap();
        let mut req = TextRequest::prompt(
            model,
            "Look up conversion rate for code ZEBRA. Then multiply that rate by 17 and add 9. You must use lookup_rate before answering.",
        )
        .system("Use the provided tool for private data. After receiving the result, give only the requested number; do not call the tool again.")
        .tools([venice_rate_tool()])
        .max_tokens(4096);
        if let Some(e) = effort {
            req = req.reasoning(e);
        }

        let first = client.generate(req.clone()).await.unwrap();
        assert_eq!(first.finish.reason, FinishReason::ToolCalls);
        assert!(
            !first
                .message
                .reasoning()
                .contains("__ENCRYPTED_REASONING__")
        );

        let mut cont = req;
        cont.tool_choice = Some(ToolChoice::none());
        cont.messages
            .push(Message::assistant(first.message.clone()));
        for call in first.message.tool_calls() {
            cont.messages.push(Message::tool(ToolResultPart::new(
                call.id.clone(),
                call.name.clone(),
                ToolResultValue::json(json!({ "code": "ZEBRA", "rate": 23 })),
            )));
        }

        let second = client.generate(cont.clone()).await.unwrap();
        assert_eq!(second.finish.reason, FinishReason::Stop);
        assert!(second.message.text().contains("400"));
        assert!(
            !second
                .message
                .reasoning()
                .contains("__ENCRYPTED_REASONING__")
        );

        let mut follow = cont;
        follow.messages.push(Message::assistant(second.message));
        follow.messages.push(Message::user(
            "Add 7 to your previous final answer. Reply with just the number.",
        ));
        let third = client.generate(follow).await.unwrap();
        assert_eq!(third.finish.reason, FinishReason::Stop);
        assert!(third.message.text().contains("407"));
        transport.assert_exhausted();
    }

    // 5. Gemini parallel tool signatures (3 interactions)
    {
        let (client, transport) = client_for(
            "venice-chat/gemini-preserves-per-call-signatures-through-parallel-tools",
            ReplayOptions::default(),
        );
        let model = prov
            .model_with("gemini-3-8-flash", ModelDefinition::api("chat-completions"))
            .unwrap();
        let req = TextRequest::prompt(
            model,
            "Look up private rates for both ZEBRA and MOOSE using two calls to lookup_rate. Then add the rates and multiply by 7. Use parallel calls if possible.",
        )
        .tools([venice_rate_tool()])
        .native(
            venice::VeniceOptions::new()
                .reasoning_effort(opencode_ai::ReasoningEffort::High)
                .parallel_tool_calls(true),
        )
        .max_tokens(4096);

        let first = client.generate(req.clone()).await.unwrap();
        assert_eq!(first.message.tool_calls().len(), 2);

        let mut cont = req;
        cont.tool_choice = Some(ToolChoice::none());
        cont.messages
            .push(Message::assistant(first.message.clone()));
        for call in first.message.tool_calls() {
            let rate = if call.input.get("code").and_then(Value::as_str) == Some("ZEBRA") {
                23
            } else {
                31
            };
            cont.messages.push(Message::tool(ToolResultPart::new(
                call.id.clone(),
                call.name.clone(),
                ToolResultValue::json(json!({ "rate": rate })),
            )));
        }

        let second = client.generate(cont.clone()).await.unwrap();
        assert!(second.message.text().contains("378"));

        let mut follow = cont;
        follow.messages.push(Message::assistant(second.message));
        follow.messages.push(Message::user(
            "Add 7 to your previous final answer. Reply with just the number.",
        ));
        let third = client.generate(follow).await.unwrap();
        assert!(third.message.text().contains("385"));
        transport.assert_exhausted();
    }

    // 6. qwen-disables-reasoning
    {
        let (client, transport) = client_for(
            "venice-chat/qwen-disables-reasoning",
            ReplayOptions::default(),
        );
        let model = prov
            .model_with("qwen3-6-27b", ModelDefinition::api("chat-completions"))
            .unwrap();
        let req = TextRequest::prompt(
            model,
            "What is 23 multiplied by 17 plus 9? Reply with just the number.",
        )
        .native(venice::VeniceOptions::new().reasoning(json!({ "enabled": false })))
        .max_tokens(4096);
        let res = client.generate(req).await.unwrap();
        assert!(res.message.text().contains("400"));
        assert!(res.message.reasoning().is_empty());
        transport.assert_exhausted();
    }

    // 7. surfaces-venice-model-errors
    {
        let (client, transport) = client_for(
            "venice-chat/surfaces-venice-model-errors",
            ReplayOptions::default(),
        );
        let model = prov
            .model_with(
                "no-such-model-xyz",
                ModelDefinition::api("chat-completions"),
            )
            .unwrap();
        let err = client
            .generate(TextRequest::prompt(model, "Hello"))
            .await
            .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
        assert!(err.to_string().contains("Specified model not found"));
        assert_eq!(err.status(), Some(404));
        transport.assert_exhausted();
    }
}

// =============================================================================
// 11. Vercel AI Gateway Native (9 cassettes)
// =============================================================================

#[tokio::test]
async fn replays_vercel_native_all_cassettes() {
    let gw = vercel_ai_gateway::VercelAiGateway::from_env().api_key("fixture");

    // 1..7 continues-{messages|responses|chat}-*-reasoning-and-tools
    for (cassette, model_id, api_name, effort, expect_reasoning) in [
        (
            "vercel-native/continues-messages-claude-reasoning-and-tools",
            "anthropic/claude-sonnet-5.5",
            "messages",
            "low",
            false,
        ),
        (
            "vercel-native/continues-messages-gemini-reasoning-and-tools",
            "google/gemini-3.8-flash",
            "messages",
            "low",
            true,
        ),
        (
            "vercel-native/continues-responses-gpt-reasoning-and-tools",
            "openai/gpt-6-luna",
            "responses",
            "low",
            false,
        ),
        (
            "vercel-native/continues-chat-muse-reasoning-and-tools",
            "meta/muse-spark-1.3",
            "chat-completions",
            "low",
            false,
        ),
        (
            "vercel-native/continues-messages-deepseek-reasoning-and-tools",
            "deepseek/deepseek-v4.1-flash",
            "messages",
            "high",
            true,
        ),
        (
            "vercel-native/continues-responses-grok-reasoning-and-tools",
            "spacexai/grok-4.7",
            "responses",
            "low",
            true,
        ),
        (
            "vercel-native/continues-chat-claude-reasoning-and-tools",
            "anthropic/claude-sonnet-5.5",
            "chat-completions",
            "low",
            false,
        ),
    ] {
        let (client, transport) = client_for(cassette, ReplayOptions::default());
        let model = gw
            .model_with(model_id, ModelDefinition::api(api_name))
            .unwrap();
        let req = golden_weather_req(model, 2048, None);
        let req = if api_name == "responses" {
            req.native(
                opencode_ai::providers::openai::OpenAiResponsesOptions::default()
                    .reasoning_effort(effort),
            )
        } else {
            req.reasoning(effort)
        };
        let (_, _, events1, events2) = run_weather_tool_loop(&client, req).await;

        let all_events: Vec<&StreamEvent> = events1.iter().chain(events2.iter()).collect();
        let finishes: Vec<_> = all_events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::Finish(f) => Some(f),
                _ => None,
            })
            .collect();
        assert_eq!(finishes.len(), 2);
        assert!(
            finishes
                .iter()
                .all(|f| f.native.as_ref().is_some_and(|m| m.contains_key("gateway"))),
            "expected gateway metadata on finish events for {cassette}"
        );
        if expect_reasoning {
            assert!(
                all_events
                    .iter()
                    .any(|e| matches!(e, StreamEvent::ReasoningEnd(_))),
                "expected reasoning-end for {cassette}"
            );
        }
        transport.assert_exhausted();
    }

    // 8. rejects-invalid-credentials-without-retryable-classification
    {
        let (client, transport) = client_for(
            "vercel-native/rejects-invalid-credentials-without-retryable-classification",
            ReplayOptions::default(),
        );
        let model = vercel_ai_gateway::VercelAiGateway::from_env()
            .api_key("invalid-gateway-key")
            .model_with(
                "anthropic/claude-sonnet-5.5",
                ModelDefinition::api("messages"),
            )
            .unwrap();
        let err = client
            .generate(TextRequest::prompt(model, "Hello").max_tokens(32))
            .await
            .unwrap_err();
        assert_eq!(err.status(), Some(401));
        assert!(!err.is_retryable());
        transport.assert_exhausted();
    }

    // 9. automatically-caches-distinct-claude-system-blocks
    {
        let (client, transport) = client_for(
            "vercel-native/automatically-caches-distinct-claude-system-blocks",
            ReplayOptions::default(),
        );
        let model = gw
            .model_with(
                "anthropic/claude-sonnet-5.5",
                ModelDefinition::api("messages"),
            )
            .unwrap();
        let big_block: String = (0..250)
            .map(|i| {
                format!(
                    "Rule {i}: Preserve provider reasoning state and keep stable prompt prefixes intact."
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let req = TextRequest::prompt(model, "Confirm.")
            .system_parts([
                SystemPart::new(big_block),
                SystemPart::new("Reply with OK only."),
            ])
            .max_tokens(32)
            .native(
                vercel_ai_gateway::VercelAiGatewayOptions::new()
                    .gateway(json!({ "only": ["anthropic"] })),
            );
        let _first = client.generate(req.clone()).await.unwrap();
        let second = client.generate(req).await.unwrap();
        assert!(
            second
                .usage
                .as_ref()
                .and_then(|u| u.cache_read_input_tokens)
                .unwrap_or(0)
                > 0
        );
        transport.assert_exhausted();
    }
}

// =============================================================================
// 12. xAI Responses PDF (2 cassettes)
// =============================================================================

#[tokio::test]
async fn replays_xai_pdf_all_cassettes() {
    let model = xai::Xai::from_env()
        .api_key("fixture")
        .model_with("grok-4.5", ModelDefinition::api("responses"))
        .unwrap();

    // 1. pdf/xai-user-input
    {
        let (client, transport) = client_for("pdf/xai-user-input", ReplayOptions::default());
        let req = TextRequest::messages(
            model.clone(),
            [Message::user_parts([
                UserContentPart::Media(
                    MediaPart::new(MediaAsset::from_base64(PDF_B64, "application/pdf"))
                        .filename("verification.pdf"),
                ),
                UserContentPart::Text(TextPart::new(
                    "Return only the verification code from the PDF.",
                )),
            ])],
        )
        .cache(CachePolicy::None)
        .max_tokens(40)
        .temperature(0.0);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::Stop);
        assert!(res.message.text().to_ascii_uppercase().contains(PDF_CODE));
        transport.assert_exhausted();
    }

    // 2. pdf/xai-tool-result
    {
        let (client, transport) = client_for("pdf/xai-tool-result", ReplayOptions::default());
        let read_pdf_schema: Map<String, Value> = serde_json::from_value(json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }))
        .unwrap();
        let read_pdf = ToolDefinition::new("read_pdf", "Read the attached PDF.", read_pdf_schema);
        let req = TextRequest::messages(
            model,
            [
                Message::user("Return only the verification code from the PDF."),
                Message::assistant(opencode_ai::AssistantMessage::new(vec![
                    opencode_ai::AssistantContentPart::ToolCall(ToolCallPart::new(
                        "call_pdf_1",
                        "read_pdf",
                        json!({}),
                    )),
                ])),
                Message::tool(ToolResultPart::new(
                    "call_pdf_1",
                    "read_pdf",
                    ToolResultValue::Content {
                        value: vec![
                            ToolResultContentPart::Text {
                                text: "PDF read successfully".into(),
                            },
                            ToolResultContentPart::File {
                                uri: Some(format!("data:application/pdf;base64,{PDF_B64}")),
                                data: None,
                                mime: "application/pdf".into(),
                                filename: Some("verification.pdf".into()),
                            },
                        ],
                    },
                )),
            ],
        )
        .system("Read the PDF returned by the tool and follow the user's response format exactly.")
        .tools([read_pdf])
        .cache(CachePolicy::None)
        .max_tokens(40)
        .temperature(0.0);
        let res = client.generate(req).await.unwrap();
        assert_eq!(res.finish.reason, FinishReason::Stop);
        assert!(res.message.text().to_ascii_uppercase().contains(PDF_CODE));
        transport.assert_exhausted();
    }
}
