//! Typed (`schemars::JsonSchema`) and raw JSON Schema tools — mirrors `packages/ai/examples/tools/schemas.ts`.

use opencode_ai::providers::openai;
use opencode_ai::{Client, FinishDetails, JsonSchema, Model, Request, Result, Tool};
use serde::Deserialize;
use serde_json::{Map, Value, json};

fn json_number(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({ "type": "number" })
}

#[derive(Deserialize, JsonSchema)]
struct ConvertInput {
    #[schemars(schema_with = "json_number")]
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
        |input: ConvertInput, _ctx| async move {
            let converted = input.amount * 0.9;
            Ok(if converted.fract() == 0.0 {
                json!(converted as i64)
            } else {
                json!(converted)
            })
        },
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
        .agent_loop(
            Request::prompt(model, "Convert 100 USD to EUR.").tools([convert, rate, holidays]),
        )
        .collect()
        .await?;
    // #endregion
    Ok(answer.finish)
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = openai::OpenAi::from_env().model("gpt-4.1-mini");
    let finish = run(&Client::default_http(), model).await?;
    println!("{finish:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::providers::openai;
    use opencode_ai::{Client, FinishReason};
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    use super::run;

    #[tokio::test]
    async fn replays_tools_schemas_example() {
        let transport = CassetteTransport::load("examples/tools/schemas", ReplayOptions::default())
            .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let model = openai::OpenAi::from_env()
            .api_key("fixture")
            .model("gpt-4.1-mini");

        let finish = run(&client, model).await.unwrap();
        assert_eq!(finish.reason, FinishReason::Stop);
        transport.assert_exhausted();
    }
}
