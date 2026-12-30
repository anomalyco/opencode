//! Build custom providers over built-in wire APIs with `Provider::builder` and `Api::with`.
//! Mirrors `packages/ai/examples/providers/provider-make.ts`.

use opencode_ai::{AuthSource, Client, Provider, Result, TextRequest, apis};

pub async fn run(client: &Client, api_key: Option<&str>) -> Result<Vec<String>> {
    // #region provider-make
    // A provider from plain data, serving the built-in Chat Completions API against any compatible host.
    let mut local = Provider::builder("my-openai")
        .base_url("https://api.openai.com/v1")
        .auth(AuthSource::bearer_env(["OPENAI_API_KEY"]))
        .api(apis::chat_completions())
        .build()?;
    if let Some(key) = api_key {
        local = local.api_key(key);
    }
    let model = local.try_model("gpt-4.1-mini")?;

    // `api.with` copies an API with what one host changes.
    let mut proxied = Provider::builder("proxy")
        .auth(AuthSource::bearer_env(["OPENAI_API_KEY"]))
        .api(apis::chat_completions().with(|o| {
            o.base_url = Some("https://api.openai.com/v1".into());
        }))
        .build()?;
    if let Some(key) = api_key {
        proxied = proxied.api_key(key);
    }

    let answers = vec![
        client
            .text(TextRequest::prompt(
                model,
                "Reply with the single word: one.",
            ))
            .await?,
        client
            .text(TextRequest::prompt(
                proxied.try_model("gpt-4.1-mini")?,
                "Reply with the single word: two.",
            ))
            .await?,
    ];
    // #endregion
    Ok(answers)
}

#[tokio::main]
async fn main() -> Result<()> {
    #[cfg(feature = "reqwest-transport")]
    {
        let client = Client::default();
        let answers = run(&client, None).await?;
        println!("answers={answers:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_provider_make_example_cassette() {
        let transport =
            CassetteTransport::load("examples/providers/provider-make", ReplayOptions::default())
                .expect("provider-make cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let answers = super::run(&client, Some("fixture")).await.unwrap();
        assert_eq!(answers.len(), 2);
        assert!(answers[0].to_ascii_lowercase().contains("one"));
        assert!(answers[1].to_ascii_lowercase().contains("two"));
        transport.assert_exhausted();
    }
}
