//! Anthropic message threads example (`MemoryContinuation` + `RunOptions::continuation`).

#[cfg(feature = "anthropic")]
mod example {
    use std::sync::Arc;

    use opencode_ai::providers::anthropic;
    use opencode_ai::{Client, MemoryContinuation, Message, Request, Result, RunOptions};

    pub async fn run(client: &Client) -> Result<(String, String)> {
        // #region anthropic-threads
        // On `api.anthropic.com`, message threads are enabled automatically when a continuation is bound.
        let model = anthropic::provider()
            .api_key("fixture")
            .model("claude-opus-5-5");
        let continuation = Arc::new(MemoryContinuation::new());

        let first = Request::prompt(model.clone(), "Remember the code: 42.")
            .system("You are terse.")
            .max_tokens(100);
        let reply1 = client
            .generate_with(
                first.clone(),
                RunOptions::new().continuation(continuation.clone()),
            )
            .await?;

        // The second call sends only the new user message with `thread: { type: "continue" }`.
        let second = Request::messages(
            model,
            [
                Message::user("Remember the code: 42."),
                Message::assistant(reply1.message.clone()),
                Message::user("What was the code?"),
            ],
        )
        .system("You are terse.")
        .max_tokens(100);
        let reply2 = client
            .generate_with(second, RunOptions::new().continuation(continuation))
            .await?;
        // #endregion
        Ok((reply1.message.text(), reply2.message.text()))
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "anthropic"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let (r1, r2) = example::run(&client).await?;
    println!("{r1}\n{r2}");
    Ok(())
}

#[cfg(not(all(feature = "reqwest-transport", feature = "anthropic")))]
fn main() {}

#[cfg(all(test, feature = "anthropic"))]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use bytes::Bytes;
    use opencode_ai::{Client, HttpRequest, HttpResponse, Transport, TransportError};
    use serde_json::{Value, json};

    struct ThreadMockTransport {
        bodies: Arc<Mutex<Vec<Value>>>,
    }

    impl Transport for ThreadMockTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> opencode_ai::transport::BoxFuture<'_, Result<HttpResponse, TransportError>> {
            let bodies = self.bodies.clone();
            Box::pin(async move {
                let body: Value =
                    serde_json::from_slice(&request.body.unwrap_or_default()).unwrap();
                let idx = {
                    let mut guard = bodies.lock().unwrap();
                    guard.push(body);
                    guard.len()
                };
                let (msg_id, text) = if idx == 1 {
                    ("msg_1", "Got it.")
                } else {
                    ("msg_2", "42")
                };
                let sse = format!(
                    "event: message_start\ndata: {}\n\n\
                     event: content_block_start\ndata: {}\n\n\
                     event: content_block_delta\ndata: {}\n\n\
                     event: content_block_stop\ndata: {}\n\n\
                     event: message_delta\ndata: {}\n\n\
                     event: message_stop\ndata: {}\n\n",
                    json!({ "type": "message_start", "message": { "id": msg_id, "usage": { "input_tokens": 5 } } }),
                    json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
                    json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": text } }),
                    json!({ "type": "content_block_stop", "index": 0 }),
                    json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 2 } }),
                    json!({ "type": "message_stop" }),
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

    #[tokio::test]
    async fn runs_create_then_continue_thread() {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let client = Client::builder()
            .transport(Arc::new(ThreadMockTransport {
                bodies: bodies.clone(),
            }))
            .build()
            .unwrap();
        let (r1, r2) = super::example::run(&client).await.unwrap();
        assert_eq!(r1, "Got it.");
        assert_eq!(r2, "42");
        let sent = bodies.lock().unwrap();
        assert_eq!(sent[0]["thread"], json!({ "type": "create" }));
        assert_eq!(
            sent[1]["thread"],
            json!({ "type": "continue", "previous_message_id": "msg_1" })
        );
        assert_eq!(sent[1]["messages"].as_array().unwrap().len(), 1);
    }
}
