//! Typed (`schemars::JsonSchema`) and raw JSON Schema tools — mirrors `packages/ai/examples/tools/schemas.ts`.

use opencode_ai::providers::openai_compatible;
use opencode_ai::{Client, FinishDetails, JsonSchema, LoopOptions, Model, Request, Result, Tool};
use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Deserialize, JsonSchema)]
struct ConvertInput {
    amount: f64,
    #[allow(dead_code)]
    from: String,
    #[allow(dead_code)]
    to: String,
}

#[derive(Deserialize, JsonSchema)]
struct RateInput {
    #[allow(dead_code)]
    from: String,
    #[allow(dead_code)]
    to: String,
}

pub async fn run(client: &Client, model: Model) -> Result<FinishDetails> {
    // #region schemas
    // Typed tools derive their JSON Schema automatically via `schemars::JsonSchema`.
    let convert = Tool::typed(
        "convert",
        "Convert an amount between currencies.",
        |input: ConvertInput, _ctx| async move { Ok(input.amount * 0.9) },
    );
    let rate = Tool::typed(
        "rate",
        "Get an exchange rate.",
        |_input: RateInput, _ctx| async move { Ok(0.9_f64) },
    );
    // A raw JSON Schema, such as an MCP tool's: arguments arrive as `serde_json::Value`.
    let holidays_schema: Map<String, Value> = serde_json::from_value(json!({
        "type": "object",
        "properties": { "country": { "type": "string" } },
        "required": ["country"]
    }))
    .unwrap();
    let holidays = Tool::raw(
        "holidays",
        "List public holidays for a country.",
        holidays_schema,
    )
    .with_execute(|_input, _ctx| async move { Ok(json!(["2026-12-25"])) });

    let answer = client
        .collect(
            client
                .loop_stream(
                    Request::prompt(model, "Convert 100 USD to EUR.")
                        .tools([convert, rate, holidays]),
                    LoopOptions::new(),
                )
                .await?,
        )
        .await?;
    // #endregion
    Ok(answer.finish)
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = openai_compatible::provider_with_id("openai", "https://api.openai.com/v1")
        .api_key(std::env::var("OPENAI_API_KEY").unwrap_or_default())
        .model("gpt-4.1-mini");
    let finish = run(&Client::default_http(), model).await?;
    println!("{finish:?}");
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

    // Exercises typed + raw JSON Schema tools through `run()` offline without network.
    // (TS `examples/tools/schemas` cassette targets OpenAI Responses, added in a parallel PR.)
    #[tokio::test]
    async fn runs_typed_and_raw_schema_tools_example() {
        let steps = Arc::new(Mutex::new(VecDeque::from([
            vec![
                StreamEvent::ToolCall(ToolCallEvent {
                    id: "call_1".into(),
                    name: "convert".into(),
                    namespace: None,
                    input: json!({ "amount": 100.0, "from": "USD", "to": "EUR" }),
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
                    text: "100 USD is 90 EUR.".into(),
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
        ])));

        let api = Api::custom_language("scripted", move |req| {
            assert_eq!(req.tools.len(), 3);
            let evs = steps.lock().unwrap().pop_front().unwrap();
            Ok(EventStream::new(futures_util::stream::iter(
                evs.into_iter().map(Ok),
            )))
        });
        let model = Provider::builder("fixture")
            .api(api)
            .build()
            .unwrap()
            .model("gpt-4.1-mini");

        let finish = run(&Client::default_http(), model).await.unwrap();
        assert_eq!(finish.reason, FinishReason::Stop);
    }
}
