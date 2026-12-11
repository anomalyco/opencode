//! Manual tool calls without `execute` — mirrors `packages/ai/examples/tools/tool-calls.ts`.

use opencode_ai::providers::openai_compatible;
use opencode_ai::{
    Client, JsonSchema, Message, Model, Request, Result, Tool, ToolChoice, ToolResultPart,
    ToolResultValue,
};
use serde::Deserialize;
use serde_json::json;

#[allow(dead_code)]
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OrderLookup {
    id: String,
}

pub async fn run(client: &Client, model: Model) -> Result<String> {
    // #region tool-calls
    // A tool without `execute` is only described to the model; you run its calls yourself.
    let lookup =
        Tool::typed_decl::<OrderLookup>("lookup_order", "Look up an order's status by ID.");
    let mut messages = vec![Message::user("Where is order A-17?")];

    // Force the tool on the first call.
    let first = client
        .generate(
            Request::messages(model.clone(), messages.clone())
                .tools([lookup.clone()])
                .tool_choice(ToolChoice::tool("lookup_order")),
        )
        .await?;

    messages.push(Message::assistant(first.message.clone()));
    for call in first.message.tool_calls() {
        messages.push(Message::tool(ToolResultPart::new(
            &call.id,
            &call.name,
            ToolResultValue::json(json!({ "status": "shipped" })),
        )));
    }

    let second = client
        .generate(Request::messages(model, messages).tools([lookup]))
        .await?;
    let answer = second.message.text();
    // #endregion
    Ok(answer)
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = openai_compatible::provider_with_id("openai", "https://api.openai.com/v1")
        .api_key(std::env::var("OPENAI_API_KEY").unwrap_or_default())
        .model("gpt-4.1-mini");
    let answer = run(&Client::default_http(), model).await?;
    println!("{answer}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::providers::openai_compatible;
    use opencode_ai::{
        Client, Compatibility, FinishReason, JsonSchema, MaxTokensField, Message, ModelDefinition,
        Request, Tool, ToolResultPart, ToolResultValue,
    };
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};
    use serde::Deserialize;
    use serde_json::json;

    #[allow(dead_code)]
    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct WeatherInput {
        city: String,
    }

    // Replays the 2-step manual tool-call flow in place against a Chat Completions cassette
    // (TS `examples/tools/tool-calls` targets OpenAI Responses, added in a parallel PR).
    #[tokio::test]
    async fn replays_manual_tool_calls_flow() {
        let transport = CassetteTransport::load(
            "deepinfra-chat/deepinfra-llama-3-3-70b-tool-loop",
            ReplayOptions::default(),
        )
        .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let model =
            openai_compatible::provider_with_id("deepinfra", "https://api.deepinfra.com/v1/openai")
                .api_key("fixture")
                .model_with(
                    "meta-llama/Llama-3.3-70B-Instruct-Turbo",
                    ModelDefinition::default().compatibility(Compatibility {
                        max_tokens_field: Some(MaxTokensField::MaxTokens),
                        require_reasoning: Some(true),
                        ..Default::default()
                    }),
                )
                .unwrap();

        let weather =
            Tool::typed_decl::<WeatherInput>("get_weather", "Get current weather for a city.");
        let system = "Use the get_weather tool exactly once. After the tool result, reply exactly: Paris is sunny.";
        let mut messages = vec![Message::user("What is the weather in Paris?")];

        let first = client
            .generate(
                Request::messages(model.clone(), messages.clone())
                    .system(system)
                    .tools([weather.clone()])
                    .max_tokens(80)
                    .temperature(0.0),
            )
            .await
            .unwrap();
        assert_eq!(first.finish.reason, FinishReason::ToolCalls);

        messages.push(Message::assistant(first.message.clone()));
        for call in first.message.tool_calls() {
            messages.push(Message::tool(ToolResultPart::new(
                &call.id,
                &call.name,
                ToolResultValue::json(json!({ "temperature": 22, "condition": "sunny" })),
            )));
        }

        let second = client
            .generate(
                Request::messages(model, messages)
                    .system(system)
                    .tools([weather])
                    .max_tokens(80)
                    .temperature(0.0),
            )
            .await
            .unwrap();
        assert_eq!(second.finish.reason, FinishReason::Stop);
        assert_eq!(second.message.text().trim(), "Paris is sunny.");
        transport.assert_exhausted();
    }
}
