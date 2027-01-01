//! Anthropic-compatible Messages provider example (text & tool loop).

#[cfg(feature = "anthropic-compatible")]
mod example {
    use opencode_ai::providers::anthropic_compatible;
    use opencode_ai::{
        CachePolicy, Client, Message, Result, TextRequest, ToolDefinition, ToolResultPart,
        ToolResultValue,
    };
    use serde_json::{Map, json};

    pub async fn run_text(client: &Client) -> Result<String> {
        // #region anthropic-compatible
        let model = anthropic_compatible::AnthropicCompatible::with_id(
            "minimax",
            "https://api.minimax.io/anthropic/v1",
        )
        .api_key("fixture")
        .model("MiniMax-M3");

        let answer = client
            .text(
                TextRequest::prompt(model, "Reply exactly with: Hello!")
                    .system("You are concise.")
                    .cache(CachePolicy::None)
                    .max_tokens(40)
                    .temperature(0.0),
            )
            .await?;
        // #endregion
        Ok(answer)
    }

    pub async fn run_tool_loop(client: &Client) -> Result<String> {
        let model = anthropic_compatible::AnthropicCompatible::with_id(
            "minimax",
            "https://api.minimax.io/anthropic/v1",
        )
        .api_key("fixture")
        .model("MiniMax-M3");

        let schema: Map<String, serde_json::Value> = serde_json::from_value(json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"],
            "additionalProperties": false
        }))
        .unwrap();
        let weather = ToolDefinition::new("get_weather", "Get current weather for a city.", schema);
        let sys = "Use the get_weather tool exactly once. After the tool result, reply exactly: Paris is sunny.";

        let first = client
            .generate(
                TextRequest::prompt(model.clone(), "What is the weather in Paris?")
                    .system(sys)
                    .tools([weather.clone()])
                    .cache(CachePolicy::None)
                    .max_tokens(80)
                    .temperature(0.0),
            )
            .await?;
        let call = first.message.tool_calls()[0];

        let second = client
            .generate(
                TextRequest::messages(
                    model,
                    [
                        Message::user("What is the weather in Paris?"),
                        Message::assistant(first.message.clone()),
                        Message::tool(ToolResultPart::new(
                            &call.id,
                            &call.name,
                            ToolResultValue::json(
                                json!({ "temperature": 22, "condition": "sunny" }),
                            ),
                        )),
                    ],
                )
                .system(sys)
                .tools([weather])
                .cache(CachePolicy::None)
                .max_tokens(80)
                .temperature(0.0),
            )
            .await?;
        Ok(second.message.text())
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "anthropic-compatible"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    println!("{}", example::run_text(&client).await?);
    println!("{}", example::run_tool_loop(&client).await?);
    Ok(())
}

#[cfg(not(all(feature = "reqwest-transport", feature = "anthropic-compatible")))]
fn main() {}

#[cfg(all(test, feature = "anthropic-compatible"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, RedactOptions, ReplayOptions};

    fn replay_opts() -> ReplayOptions {
        ReplayOptions {
            redact: RedactOptions {
                allow_request_headers: vec!["anthropic-version".into()],
                ..RedactOptions::default()
            },
            ..ReplayOptions::default()
        }
    }

    #[tokio::test]
    async fn replays_anthropic_compatible_cassettes() {
        let transport = CassetteTransport::load(
            "anthropic-compatible-messages/minimax-m3-anthropic-compatible-text",
            replay_opts(),
        )
        .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        assert_eq!(
            super::example::run_text(&client).await.unwrap().trim(),
            "Hello!"
        );
        transport.assert_exhausted();

        let transport = CassetteTransport::load(
            "anthropic-compatible-messages/minimax-m3-anthropic-compatible-tool-loop",
            replay_opts(),
        )
        .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        assert!(
            super::example::run_tool_loop(&client)
                .await
                .unwrap()
                .contains("Paris is sunny")
        );
        transport.assert_exhausted();
    }
}
