//! Async tools with `running: true` intermediate results — mirrors `packages/ai/examples/tools/async-tools.ts`.

use opencode_ai::providers::openai_compatible;
use opencode_ai::{
    Capabilities, Client, JsonSchema, Message, Model, ModelDefinition, Request, Result, Tool,
    ToolCapabilities, ToolResultPart, ToolResultValue,
};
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
    let weather = Tool::typed_decl::<WeatherInput>(
        "get_weather",
        "Look up the weather for a city. Slow: the result arrives later.",
    )
    .with_async(true);
    let system =
        "Start the weather lookup, then answer the rest without waiting. Never invent the weather.";
    let build_req = |messages: Vec<Message>| {
        Request::messages(model.clone(), messages)
            .system(system)
            .tools([weather.clone()])
            .native_entry("reasoningEffort", "low")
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
    let model = openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.com/v1")
        .api_key(std::env::var("OPENAI_API_KEY").unwrap_or_default())
        .model_with(
            "gpt-6-luna",
            ModelDefinition::default().capabilities(Capabilities {
                tools: Some(ToolCapabilities {
                    async_tools: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        )?;
    let answer = run(&Client::default_http(), model).await?;
    println!("{answer}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use opencode_ai::schema::events::{
        TextDeltaEvent, TextEndEvent, TextStartEvent, ToolCallEvent,
    };
    use opencode_ai::{
        Api, Client, EventStream, FinishDetails, FinishEvent, FinishReason, Provider, StreamEvent,
    };
    use serde_json::json;

    use super::run;

    // Exercises the 3-step async tool flow (`running: true` -> continue -> late final result) offline.
    // (TS `examples/tools/async-tools` cassette targets OpenAI Responses, added in a parallel PR.)
    #[tokio::test]
    async fn runs_async_tools_example() {
        let steps = Arc::new(Mutex::new(VecDeque::from([
            vec![
                StreamEvent::ToolCall(ToolCallEvent {
                    id: "call_1".into(),
                    name: "get_weather".into(),
                    namespace: None,
                    input: json!({ "city": "Paris" }),
                    provider_executed: None,
                    native: None,
                }),
                StreamEvent::Finish(FinishEvent {
                    finish: FinishDetails::new(FinishReason::ToolCalls),
                    usage: None,
                    message: None,
                    native: None,
                }),
            ],
            vec![
                StreamEvent::TextStart(TextStartEvent {
                    id: "t1".into(),
                    native: None,
                }),
                StreamEvent::TextDelta(TextDeltaEvent {
                    id: "t1".into(),
                    text: "The Louvre is in Paris.".into(),
                    native: None,
                }),
                StreamEvent::TextEnd(TextEndEvent {
                    id: "t1".into(),
                    text: None,
                    native: None,
                }),
                StreamEvent::Finish(FinishEvent {
                    finish: FinishDetails::new(FinishReason::Stop),
                    usage: None,
                    message: None,
                    native: None,
                }),
            ],
            vec![
                StreamEvent::TextStart(TextStartEvent {
                    id: "t2".into(),
                    native: None,
                }),
                StreamEvent::TextDelta(TextDeltaEvent {
                    id: "t2".into(),
                    text: "Paris is 22°C and clear.".into(),
                    native: None,
                }),
                StreamEvent::TextEnd(TextEndEvent {
                    id: "t2".into(),
                    text: None,
                    native: None,
                }),
                StreamEvent::Finish(FinishEvent {
                    finish: FinishDetails::new(FinishReason::Stop),
                    usage: None,
                    message: None,
                    native: None,
                }),
            ],
        ])));

        let api = Api::custom_language("scripted", move |_req| {
            let evs = steps.lock().unwrap().pop_front().unwrap();
            Ok(EventStream::new(futures_util::stream::iter(
                evs.into_iter().map(Ok),
            )))
        });
        let model = Provider::builder("fixture")
            .api(api)
            .build()
            .unwrap()
            .try_model("gpt-6-luna")
            .unwrap();

        let answer = run(&Client::default_http(), model).await.unwrap();
        assert!(answer.contains("22°C"));
    }
}
