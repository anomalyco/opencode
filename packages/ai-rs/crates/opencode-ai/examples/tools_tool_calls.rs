//! Manual tool calls without `execute` — mirrors `packages/ai/examples/tools/tool-calls.ts`.

use opencode_ai::providers::openai;
use opencode_ai::{
    Client, Message, Model, Result, TextRequest, Tool, ToolChoice, ToolResultPart, ToolResultValue,
};
use schemars::JsonSchema;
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
        Tool::typed::<OrderLookup>("lookup_order", "Look up an order's status by ID.").build();
    let mut messages = vec![Message::user("Where is order A-17?")];

    // Force the tool on the first call.
    let first = client
        .generate(
            TextRequest::messages(model.clone(), messages.clone())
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
        .generate(TextRequest::messages(model, messages).tools([lookup]))
        .await?;
    let answer = second.message.text();
    // #endregion
    Ok(answer)
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = openai::OpenAi::from_env().model("gpt-4.1-mini");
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
    async fn replays_tools_tool_calls_example() {
        let transport =
            CassetteTransport::load("examples/tools/tool-calls", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let model = openai::OpenAi::from_env()
            .api_key("fixture")
            .model("gpt-4.1-mini");

        let answer = run(&client, model).await.unwrap();
        assert!(!answer.is_empty());
        transport.assert_exhausted();
    }
}
