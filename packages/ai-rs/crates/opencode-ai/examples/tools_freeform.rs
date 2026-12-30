//! Freeform (OpenAI custom) tool — mirrors `packages/ai/examples/tools/freeform.ts`.

use opencode_ai::providers::openai;
use opencode_ai::{Client, Freeform, Model, Result, TextRequest, Tool, ToolChoice};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

#[allow(dead_code)]
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExpressionInput {
    expression: String,
}

pub async fn run(client: &Client, model: Model) -> Result<Vec<Value>> {
    // #region freeform
    // The model writes `expression` as raw text matching the grammar instead of JSON arguments.
    let calculate = Tool::typed::<ExpressionInput>(
        "calculate",
        "Evaluate an arithmetic expression such as 12*7.",
    )
    .freeform(Freeform::regex("^[0-9+*/() -]+$"))?
    .build();

    let response = client
        .generate(
            TextRequest::prompt(model, "What is 12 times 7? Use the calculator.")
                .tools([calculate])
                .tool_choice(ToolChoice::required())
                .reasoning(opencode_ai::ReasoningEffort::Low),
        )
        .await?;
    let inputs: Vec<Value> = response
        .message
        .tool_calls()
        .into_iter()
        .map(|call| call.input.clone())
        .collect(); // input is always the { expression } object
    // #endregion
    Ok(inputs)
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = openai::OpenAi::from_env().model("gpt-5.4-mini");
    let inputs = run(&Client::default_http(), model).await?;
    println!("{inputs:?}");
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
    async fn replays_tools_freeform_example() {
        let transport =
            CassetteTransport::load("examples/tools/freeform", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let model = openai::OpenAi::from_env()
            .api_key("fixture")
            .model("gpt-5.4-mini");

        let _inputs = run(&client, model).await.unwrap();
        transport.assert_exhausted();
    }
}
