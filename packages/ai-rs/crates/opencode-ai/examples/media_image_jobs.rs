//! Queued image job calls (`start`, `status`, `result`, `cancel`).
//!
//! Mirrors `packages/ai/examples/media/image-jobs.ts`.

#[cfg(feature = "image")]
mod example {
    use opencode_ai::{AiErrorReason, Client, ImageRequest, Result, providers::openai};

    pub async fn run(client: &Client, api_key: Option<&str>) -> Result<String> {
        let mut provider = openai::OpenAi::from_env();
        if let Some(key) = api_key {
            provider = provider.api_key(key);
        }
        // #region image-jobs
        // Queued image routes (such as Google Interactions images) take the same job calls as video.
        // Inline and streamed image routes fail with an `Unsupported` reason before sending anything.
        let model = provider.image("gpt-image-2");
        let outcome = match client
            .image()
            .start(ImageRequest::new(model.clone(), "A lighthouse"))
            .await
        {
            Ok(job) => {
                let status = client.image().status(&model, &job.id).await?;
                if status.is_completed() {
                    let _ = client.image().result(&model, &job.id).await?;
                } else {
                    client.image().cancel(&model, &job.id).await?;
                }
                status.label().to_owned()
            }
            Err(err) => match err.reason() {
                AiErrorReason::Unsupported { operation, .. } => operation.clone(),
                _ => return Err(err),
            },
        };
        // #endregion
        Ok(outcome)
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "image"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    let outcome = example::run(&client, None).await?;
    println!("{outcome}");
    Ok(())
}

#[cfg(not(all(feature = "reqwest-transport", feature = "image")))]
fn main() {}

#[cfg(all(test, feature = "image"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};

    struct PanicTransport;

    impl Transport for PanicTransport {
        fn send(&self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            panic!("image.start on a non-queued route must fail before sending");
        }
    }

    #[tokio::test]
    async fn runs_example_media_image_jobs_without_network() {
        let client = Client::builder()
            .transport(Arc::new(PanicTransport))
            .build()
            .unwrap();
        let outcome = super::example::run(&client, Some("fixture")).await.unwrap();
        assert_eq!(outcome, "image.start");
    }
}
