//! Build custom providers over built-in wire APIs with `Provider::builder` and `Api::with`.
//! Mirrors `packages/ai/examples/providers/provider-make.ts`.

use opencode_ai::{AuthSource, Client, Provider, Request, Result, apis};

pub async fn run(
    client: &Client,
    api_key: Option<&str>,
) -> Result<(Vec<String>, &'static [&'static str])> {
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
    let native_keys = model.api().native_keys(); // typed `native` keys; any other key passes through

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
            .text(Request::prompt(model, "Reply with the single word: one."))
            .await?,
        client
            .text(Request::prompt(
                proxied.try_model("gpt-4.1-mini")?,
                "Reply with the single word: two.",
            ))
            .await?,
    ];
    // #endregion
    Ok((answers, native_keys))
}

#[tokio::main]
async fn main() -> Result<()> {
    #[cfg(feature = "reqwest-transport")]
    {
        let client = Client::default_http();
        let (answers, native_keys) = run(&client, None).await?;
        println!(
            "answers={answers:?} native_keys_count={}",
            native_keys.len()
        );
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
        let (answers, native_keys) = super::run(&client, Some("fixture")).await.unwrap();
        assert_eq!(answers.len(), 2);
        assert!(answers[0].to_ascii_lowercase().contains("one"));
        assert!(answers[1].to_ascii_lowercase().contains("two"));
        assert!(!native_keys.is_empty());
        transport.assert_exhausted();
    }
}
