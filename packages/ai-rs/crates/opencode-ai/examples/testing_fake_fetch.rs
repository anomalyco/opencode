//! Offline testing with a custom `Transport` — mirrors `packages/ai/examples/testing/fake-fetch.ts`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use opencode_ai::providers::openai;
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};
use opencode_ai::{Client, Result, TextRequest};
use serde_json::json;

async fn run() -> Result<(String, usize)> {
    // #region fake-fetch
    // Test any call offline by plugging a custom `Transport` into `Client::builder()`.
    struct FakeTransport(Arc<Mutex<Vec<String>>>);

    impl Transport for FakeTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            let body =
                String::from_utf8_lossy(request.body.as_deref().unwrap_or_default()).into_owned();
            self.0.lock().unwrap().push(body);
            Box::pin(async {
                let events = [
                    json!({
                        "type": "response.output_item.added",
                        "output_index": 0,
                        "item": { "type": "message", "id": "msg_1", "role": "assistant", "status": "in_progress", "content": [] }
                    }),
                    json!({
                        "type": "response.output_text.delta",
                        "item_id": "msg_1",
                        "output_index": 0,
                        "content_index": 0,
                        "delta": "Hello!"
                    }),
                    json!({
                        "type": "response.completed",
                        "response": { "id": "resp_1", "status": "completed", "output": [], "usage": null }
                    }),
                ];
                let sse: String = events
                    .iter()
                    .map(|event| format!("data: {event}\n\n"))
                    .collect();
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

    let sent = Arc::new(Mutex::new(Vec::new()));
    let client = Client::builder()
        .transport(Arc::new(FakeTransport(Arc::clone(&sent))))
        .build()?;
    let answer = client
        .text(TextRequest::prompt(
            openai::OpenAi::from_env()
                .api_key("test")
                .model("gpt-4.1-mini"),
            "Hi",
        ))
        .await?;
    // #endregion
    let requests = sent.lock().unwrap().len();
    Ok((answer, requests))
}

#[tokio::main]
async fn main() -> Result<()> {
    let (answer, requests) = run().await?;
    println!("answer={answer:?} requests={requests}");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn runs_fake_transport_example() {
        let (answer, requests) = super::run().await.unwrap();
        assert_eq!(answer, "Hello!");
        assert_eq!(requests, 1);
    }
}
