//! Client-wide and per-call HTTP middleware — mirrors `packages/ai/examples/http/middleware.ts`.

use std::sync::{Arc, Mutex};

use opencode_ai::providers::openai;
use opencode_ai::{Client, Result, TextRequest, Transport, middleware_fn};

async fn run(
    transport: Option<Arc<dyn Transport>>,
    provider: openai::OpenAi,
) -> Result<(String, Vec<u16>)> {
    // #region client
    // Client-wide middleware runs on every request the client makes, outside per-call middleware.
    let mut builder = Client::builder().middleware(middleware_fn(|mut req, next| async move {
        req.set_header("x-team", "search");
        next.run(req).await
    }));
    if let Some(transport) = transport {
        builder = builder.transport(transport);
    }
    let client = builder.build()?;
    // #endregion

    let model = provider.model("gpt-4.1-mini");

    // #region per-call
    // Per-call middleware runs inside the client's, on every request the call makes.
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let statuses_hook = Arc::clone(&statuses);
    let answer = client
        .text(TextRequest::prompt(model, "Say ok."))
        .middleware(middleware_fn(move |req, next| {
            let statuses = Arc::clone(&statuses_hook);
            async move {
                let response = next.run(req).await?;
                statuses.lock().unwrap().push(response.status);
                Ok(response)
            }
        }))
        .await?;
    // #endregion

    let recorded = statuses.lock().unwrap().clone();
    Ok((answer, recorded))
}

#[tokio::main]
async fn main() -> Result<()> {
    let (answer, statuses) = run(None, openai::OpenAi::from_env()).await?;
    println!("answer={answer:?} statuses={statuses:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::providers::openai;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_http_middleware_example() {
        let transport =
            CassetteTransport::load("examples/http/middleware", ReplayOptions::default())
                .expect("cassette loads");
        let (answer, statuses) = super::run(
            Some(Arc::new(transport.clone())),
            openai::OpenAi::from_env().api_key("fixture"),
        )
        .await
        .unwrap();
        assert!(!answer.is_empty());
        assert_eq!(statuses, vec![200]);
        transport.assert_exhausted();
    }
}
