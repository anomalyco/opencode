//! Freeform (OpenAI custom) tool — mirrors `packages/ai/examples/tools/freeform.ts`.

use opencode_ai::providers::openai_compatible;
use opencode_ai::{
    Capabilities, Client, Freeform, FreeformFormat, JsonSchema, Model, ModelDefinition, Request,
    Result, Tool, ToolCapabilities, ToolChoice,
};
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
    let calculate = Tool::typed_decl::<ExpressionInput>(
        "calculate",
        "Evaluate an arithmetic expression such as 12*7.",
    )
    .with_freeform(Freeform::regex("^[0-9+*/() -]+$"))?;

    let response = client
        .generate(
            Request::prompt(model, "What is 12 times 7? Use the calculator.")
                .tools([calculate])
                .tool_choice(ToolChoice::required())
                .native_entry("reasoningEffort", "low"),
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
    let model = openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.com/v1")
        .api_key(std::env::var("OPENAI_API_KEY").unwrap_or_default())
        .model_with(
            "gpt-5.4-mini",
            ModelDefinition::default().capabilities(Capabilities {
                tools: Some(ToolCapabilities {
                    freeform: Some(vec![
                        FreeformFormat::Text,
                        FreeformFormat::Lark,
                        FreeformFormat::Regex,
                    ]),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        )?;
    let inputs = run(&Client::default_http(), model).await?;
    println!("{inputs:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use bytes::Bytes;
    use opencode_ai::providers::openai_compatible;
    use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
    use opencode_ai::{Capabilities, Client, FreeformFormat, ModelDefinition, ToolCapabilities};
    use serde_json::{Value, json};

    use super::run;

    // Exercises `run()` over OpenAI Chat custom tool wire format offline.
    // (TS `examples/tools/freeform` cassette targets OpenAI Responses, added in a parallel PR.)
    #[tokio::test]
    async fn runs_freeform_tool_example() {
        let seen_body: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let seen_clone = seen_body.clone();

        struct MockFreeform(Arc<Mutex<Option<Value>>>);
        impl Transport for MockFreeform {
            fn send(
                &self,
                req: HttpRequest,
            ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
                let body: Value =
                    serde_json::from_slice(req.body.as_deref().unwrap_or(b"{}")).unwrap();
                *self.0.lock().unwrap() = Some(body);
                Box::pin(async {
                    let sse = format!(
                        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        json!({
                            "id": "c1",
                            "choices": [{ "index": 0, "delta": { "tool_calls": [{ "index": 0, "id": "call_1", "type": "custom", "custom": { "name": "calculate", "input": "12*7" } }] } }]
                        }),
                        json!({
                            "id": "c1",
                            "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }]
                        })
                    );
                    let mut headers = BTreeMap::new();
                    headers.insert("content-type".into(), "text/event-stream".into());
                    Ok(HttpResponse {
                        status: 200,
                        headers,
                        body: Box::pin(futures_util::stream::iter(vec![Ok(Bytes::from(sse))])),
                    })
                })
            }
        }

        let client = Client::builder()
            .transport(Arc::new(MockFreeform(seen_clone)))
            .build()
            .unwrap();
        let model =
            openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.test/v1")
                .api_key("fixture")
                .model_with(
                    "gpt-5.4-mini",
                    ModelDefinition::default().capabilities(Capabilities {
                        tools: Some(ToolCapabilities {
                            freeform: Some(vec![
                                FreeformFormat::Text,
                                FreeformFormat::Lark,
                                FreeformFormat::Regex,
                            ]),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                )
                .unwrap();

        let inputs = run(&client, model).await.unwrap();
        assert_eq!(inputs, vec![json!({ "expression": "12*7" })]);
        let body = seen_body.lock().unwrap().clone().unwrap();
        assert_eq!(body["tools"][0]["type"], "custom");
        assert_eq!(
            body["tools"][0]["custom"]["format"]["grammar"]["syntax"],
            "regex"
        );
    }
}
