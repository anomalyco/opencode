//! Async tools with `running: true` intermediate results — mirrors `packages/ai/examples/tools/async-tools.ts`.

use opencode_ai::providers::openai;
use opencode_ai::{
    Client, Message, Model, Result, TextRequest, Tool, ToolResultPart, ToolResultValue,
};
use schemars::JsonSchema;
use serde::Deserialize;

#[allow(dead_code)]
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WeatherInput {
    city: String,
}

pub async fn run(client: &Client, model: Model) -> Result<String> {
    // #region async-tools
    // Models with `capabilities.tools.async` take async tools: a call can answer later while the model keeps working.
    let weather = Tool::typed::<WeatherInput>(
        "get_weather",
        "Look up the weather for a city. Slow: the result arrives later.",
    )
    .is_async(true)
    .build();
    let system =
        "Start the weather lookup, then answer the rest without waiting. Never invent the weather.";
    let build_req = |messages: Vec<Message>| {
        TextRequest::messages(model.clone(), messages)
            .system(system)
            .tools([weather.clone()])
            .native(
                openai::OpenAiResponsesOptions::default()
                    .reasoning_effort(opencode_ai::ReasoningEffort::Low),
            )
    };

    let mut messages = vec![Message::user(
        "Check the weather for Paris. Meanwhile, name one museum there.",
    )];
    let first = client.generate(build_req(messages.clone())).await?;
    let call = first.message.tool_calls()[0].clone();

    // Answer that the call is still running; the model keeps working.
    messages.push(Message::assistant(first.message));
    messages.push(Message::tool(
        ToolResultPart::new(&call.id, &call.name, ToolResultValue::text("Started.")).running(true),
    ));
    let second = client.generate(build_req(messages.clone())).await?;

    // The final result goes out later under the same call ID.
    messages.push(Message::assistant(second.message));
    messages.push(Message::tool(ToolResultPart::new(
        &call.id,
        &call.name,
        ToolResultValue::text("22°C and clear"),
    )));
    let answer = client.generate(build_req(messages)).await?.message.text();
    // #endregion
    Ok(answer)
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = openai::OpenAi::from_env().model("gpt-6-luna");
    let answer = run(&Client::default_http(), model).await?;
    println!("{answer}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    use super::run;

    #[tokio::test]
    async fn replays_tools_async_tools_example() {
        let transport =
            CassetteTransport::load("examples/tools/async-tools", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let model = openai::OpenAi::from_env()
            .api_key("fixture")
            .model("gpt-6-luna");

        let answer = run(&client, model).await.unwrap();
        assert!(!answer.is_empty());
        transport.assert_exhausted();
    }
}
