//! Define a custom language API from a single streaming closure using `Api::custom_language`.
//! Mirrors `packages/ai/examples/providers/custom-api.ts`.

use std::sync::Arc;

use bytes::Bytes;
use opencode_ai::schema::events::{FinishEvent, TextDeltaEvent};
use opencode_ai::transport::HttpRequest;
use opencode_ai::{
    AiError, Api, AuthSource, Client, EventStream, FinishDetails, FinishReason, Provider, Result,
    StreamEvent, TextRequest, Transport,
};
use serde_json::{Value, json};

pub async fn run(transport: Arc<dyn Transport>, api_key: Option<&str>) -> Result<String> {
    let client = Client::builder().transport(transport.clone()).build()?;
    let key_owned = api_key.map(str::to_owned);
    // #region custom-api
    // A custom language API for a host or protocol the SDK does not speak natively.
    let completions = Api::custom_language("plain-completions", move |request: TextRequest| {
        let transport = transport.clone();
        let stream = futures_util::stream::once(async move {
            let auth = request
                .model
                .auth()
                .resolve(request.model.provider(), request.api_key.as_ref())?;
            let messages: Vec<Value> = request
                .messages
                .iter()
                .map(|msg| {
                    let role = match msg {
                        opencode_ai::Message::System(_) => "system",
                        opencode_ai::Message::User(_) => "user",
                        opencode_ai::Message::Assistant(_) => "assistant",
                        opencode_ai::Message::Tool(_) => "tool",
                    };
                    json!({ "role": role, "content": msg.text() })
                })
                .collect();
            let body = serde_json::to_vec(&json!({
                "model": request.model.id(),
                "messages": messages,
            }))
            .map_err(|e| AiError::invalid_request(e.to_string()))?;

            let mut http_req =
                HttpRequest::new("POST", "https://api.openai.com/v1/chat/completions");
            http_req.set_header("content-type", "application/json");
            if let Some((h, v)) = auth {
                http_req.set_header(h, v);
            }
            http_req.body = Some(Bytes::from(body));

            let resp = transport
                .send(http_req)
                .await
                .map_err(|e| AiError::invalid_request(e.to_string()))?;
            let raw = resp
                .bytes()
                .await
                .map_err(|e| AiError::invalid_request(e.to_string()))?;
            let parsed: Value = serde_json::from_slice(&raw)
                .map_err(|e| AiError::invalid_output("plain-completions", e.to_string(), None))?;
            let content = parsed["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            Ok::<_, AiError>(vec![
                Ok(StreamEvent::TextDelta(TextDeltaEvent {
                    id: "text-0".into(),
                    text: content,
                    native: None,
                })),
                Ok(StreamEvent::Finish(FinishEvent {
                    finish: FinishDetails::new(FinishReason::Stop),
                    usage: None,
                    message: None,
                    native: None,
                })),
            ])
        });
        let flat = futures_util::StreamExt::flat_map(stream, |res| match res {
            Ok(events) => futures_util::stream::iter(events),
            Err(err) => futures_util::stream::iter(vec![Err(err)]),
        });
        Ok(EventStream::new(flat))
    });

    let mut custom = Provider::builder("custom")
        .auth(AuthSource::bearer_env(["OPENAI_API_KEY"]))
        .api(completions)
        .build()?;
    if let Some(key) = key_owned {
        custom = custom.api_key(key);
    }

    let answer = client
        .text(TextRequest::prompt(
            custom.try_model("gpt-4.1-mini")?,
            "Reply with the single word: custom.",
        ))
        .await?;
    // #endregion
    Ok(answer)
}

#[tokio::main]
async fn main() -> Result<()> {
    #[cfg(feature = "reqwest-transport")]
    {
        let transport = Arc::new(opencode_ai::ReqwestTransport::default());
        let answer = run(transport, None).await?;
        println!("{answer}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_custom_api_example_cassette() {
        let transport =
            CassetteTransport::load("examples/providers/custom-api", ReplayOptions::default())
                .expect("custom-api cassette loads");
        let answer = super::run(Arc::new(transport.clone()), Some("fixture"))
            .await
            .unwrap();
        assert!(answer.to_ascii_lowercase().contains("custom"));
        transport.assert_exhausted();
    }
}
