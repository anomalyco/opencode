use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_ai::providers::openai;
use opencode_ai::transport::{
    WebSocketConnector, WebSocketFallback, WebSocketPool, WebSocketPoolSettings,
};
use opencode_ai::{Client, Message, Result, TextRequest, WebSocketOptions};

async fn run(
    provider: openai::OpenAi,
    connector: Option<Arc<dyn WebSocketConnector>>,
) -> Result<(String, Vec<String>)> {
    // #region pool
    // OpenAI Responses can stream over a WebSocket. A pool keeps one socket per session, so each call after the first
    // sends only the new input.
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = events.clone();
    let mut settings = WebSocketPoolSettings::new()
        .close_idle_after(Duration::from_secs(10 * 60))
        .fallback(WebSocketFallback::Never) // fail instead of falling back to HTTP
        .on_event(move |event| {
            events_cb
                .lock()
                .expect("events lock")
                .push(event.event_type.as_str().to_owned());
        });
    if let Some(c) = connector {
        settings = settings.connector(c);
    }
    let pool = WebSocketPool::new(settings)?;
    let client = Client::builder().websocket_pool_arc(pool.clone()).build()?;

    let model = provider.model("gpt-4.1-mini");
    let mut messages = vec![Message::user("Remember the number 7. Reply with ok.")];
    let first = client
        .generate(TextRequest::messages(model.clone(), messages.clone()))
        .websocket(WebSocketOptions::session("chat-123"))
        .await?;
    messages.push(Message::assistant(first.message));
    messages.push(Message::user("Which number did I ask you to remember?"));
    let second = client
        .generate(TextRequest::messages(model, messages))
        .websocket(WebSocketOptions::session("chat-123").idle_timeout(Duration::from_secs(60)))
        .await?;

    pool.close("chat-123").await; // or pool.close_all().await
    // #endregion
    let recorded = events.lock().expect("events lock").clone();
    Ok((second.message.text(), recorded))
}

#[tokio::main]
async fn main() -> Result<()> {
    let (answer, events) = run(openai::OpenAi::from_env(), None).await?;
    println!("answer={answer} events={events:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteWebSocketConnector, RedactOptions};

    #[tokio::test]
    async fn replays_websocket_pool_example() {
        let ws =
            CassetteWebSocketConnector::load("examples/websocket/pool", RedactOptions::default())
                .expect("cassette loads");
        let (answer, events) = super::run(
            openai::OpenAi::from_env().api_key("fixture"),
            Some(Arc::new(ws.clone())),
        )
        .await
        .unwrap();
        assert!(answer.contains('7'), "got {answer:?}");
        assert!(events.iter().any(|e| e == "connect"));
        assert!(events.iter().any(|e| e == "reuse"));
        ws.assert_exhausted();
    }
}
