//! Streaming tool loop and `collect` — mirrors `packages/ai/examples/tools/loop.ts`.

// #region docs
use opencode_ai::providers::openai::OpenAi;
use opencode_ai::{Client, Result, TextRequest, Tool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
// #endregion
use opencode_ai::{Model, StreamEvent};

// #region docs
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WeatherInput {
    city: String,
}

#[derive(Serialize, JsonSchema)]
struct WeatherOutput {
    celsius: i32,
}
// #endregion

pub async fn run(client: &Client, model: Model) -> Result<String> {
    // #region loop
    let weather = Tool::typed::<WeatherInput>("weather", "Get the current temperature for a city.")
        .output_schema::<WeatherOutput>()
        .execute(|input, _ctx| async move {
            Ok(WeatherOutput {
                celsius: if input.city == "Paris" { 18 } else { 25 },
            })
        });

    let mut events = client
        .agent_loop(
            TextRequest::prompt(
                model.clone(),
                "Is it warmer in Paris or in Lisbon right now?",
            )
            .tools([weather.clone()]),
        )
        .until(|state| state.steps.len() >= 4)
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
        .agent_loop(TextRequest::prompt(model, "How warm is Paris?").tools([weather]))
        .collect()
        .await?;
    let _history = &result.messages; // each step's assistant message and tool results
    // #endregion
    Ok(result.message.text())
}

#[expect(dead_code)]
async fn docs_example() -> Result<()> {
    // #region docs
    let client = Client::default_http();
    let model = OpenAi::from_env().model("gpt-4.1-mini");
    let weather = Tool::typed::<WeatherInput>("weather", "Get the current temperature for a city.")
        .execute(|input, _ctx| async move {
            Ok(WeatherOutput {
                celsius: if input.city == "Paris" { 18 } else { 25 },
            })
        });

    let result = client
        .agent_loop(TextRequest::prompt(model, "How warm is Paris?").tools([weather]))
        .collect()
        .await?;
    println!("{}", result.message.text());
    // #endregion
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = OpenAi::from_env().model("gpt-4.1-mini");
    let answer = run(&Client::default_http(), model).await?;
    println!("{answer}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai::OpenAi;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    use super::run;

    #[tokio::test]
    async fn replays_tools_loop_example() {
        let transport = CassetteTransport::load("examples/tools/loop", ReplayOptions::default())
            .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let model = OpenAi::from_env().api_key("fixture").model("gpt-4.1-mini");

        let answer = run(&client, model).await.unwrap();
        assert!(!answer.is_empty());
        transport.assert_exhausted();
    }
}
