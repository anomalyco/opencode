//! Streaming tool loop and `collect` — mirrors `packages/ai/examples/tools/loop.ts`.

use futures_util::StreamExt;
use opencode_ai::providers::openai_compatible;
use opencode_ai::{Client, JsonSchema, LoopOptions, Model, Request, Result, StreamEvent, Tool};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WeatherInput {
    city: String,
}

#[derive(Serialize, JsonSchema)]
struct WeatherOutput {
    celsius: i32,
}

pub async fn run(client: &Client, model: Model) -> Result<String> {
    // #region loop
    let weather = Tool::typed(
        "weather",
        "Get the current temperature for a city.",
        |input: WeatherInput, _ctx| async move {
            Ok(WeatherOutput {
                celsius: if input.city == "Paris" { 18 } else { 25 },
            })
        },
    );

    let mut events = client
        .loop_stream(
            Request::prompt(
                model.clone(),
                "Is it warmer in Paris or in Lisbon right now?",
            )
            .tools([weather.clone()]),
            LoopOptions::new().until(|state| state.steps.len() >= 4),
        )
        .await?;
    while let Some(event) = events.next().await {
        match event? {
            StreamEvent::ToolResult(ev) => println!("{} {:?}", ev.name, ev.result),
            StreamEvent::StepFinish(ev) => println!("step {:?}", ev.finish.reason),
            _ => {}
        }
    }
    // #endregion

    // #region loop-collect
    let result = client
        .collect(
            client
                .loop_stream(
                    Request::prompt(model, "How warm is Paris?").tools([weather]),
                    LoopOptions::new(),
                )
                .await?,
        )
        .await?;
    let _history = &result.messages; // each step's assistant message and tool results
    // #endregion
    Ok(result.message.text())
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
    use opencode_ai::{Client, FinishReason, JsonSchema, LoopOptions, Request, Tool};
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};
    use serde::{Deserialize, Serialize};

    #[allow(dead_code)]
    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct CityInput {
        city: String,
    }

    #[derive(Serialize, JsonSchema)]
    struct CityWeather {
        temperature: i32,
        condition: String,
    }

    // Replays a real 2-step tool loop cassette in place via `loop_stream` + `collect`.
    // (TS `examples/tools/loop` cassette targets OpenAI Responses, added in a parallel PR.)
    #[tokio::test]
    async fn replays_loop_and_collect_against_cassette() {
        let transport = CassetteTransport::load(
            "cerebras-chat/cerebras-gpt-oss-120b-tool-loop",
            ReplayOptions::default(),
        )
        .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let model = openai_compatible::provider_with_id("cerebras", "https://api.cerebras.ai/v1")
            .api_key("fixture")
            .model("gpt-oss-120b");

        let weather = Tool::typed(
            "get_weather",
            "Get current weather for a city.",
            |_input: CityInput, _ctx| async move {
                Ok(CityWeather {
                    temperature: 22,
                    condition: "sunny".into(),
                })
            },
        );

        let collected = client
            .collect(
                client
                    .loop_stream(
                        Request::prompt(model, "What is the weather in Paris?")
                            .system("Use the get_weather tool exactly once. After the tool result, reply exactly: Paris is sunny.")
                            .tools([weather])
                            .max_tokens(512),
                        LoopOptions::new().until(|s| s.steps.len() >= 4),
                    )
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(collected.finish.reason, FinishReason::Stop);
        assert_eq!(collected.steps.len(), 2);
        assert_eq!(collected.message.text().trim(), "Paris is sunny.");
        transport.assert_exhausted();
    }
}
