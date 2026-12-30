//! Built-in providers, API selectors & `Secret` credentials — mirrors `packages/ai/examples/providers/built-in.ts`.

use opencode_ai::provider::ModelDefinition;
use opencode_ai::providers::{anthropic, google, openai};
use opencode_ai::{Client, Result, Secret, TextRequest};

async fn run(client: &Client, key: Option<&str>) -> Result<(Vec<String>, usize)> {
    // #region providers
    // Without `api_key(...)`, each provider reads its environment variables
    // (OPENAI_API_KEY, ANTHROPIC_API_KEY, GEMINI_API_KEY, ...) when a request is sent.
    let provider = match key {
        Some(k) => openai::OpenAi::from_env().api_key(k),
        None => openai::OpenAi::from_env(),
    };
    let gpt = provider.model("gpt-4.1-mini"); // default language API: Responses
    let chat = provider.model_with("gpt-4.1-mini", ModelDefinition::api("chat-completions"))?;
    let claude = match key {
        Some(k) => anthropic::Anthropic::from_env().api_key(k),
        None => anthropic::Anthropic::from_env(),
    }
    .model("claude-haiku-4-5");
    let gemini = match key {
        Some(k) => google::Google::from_env().api_key(k),
        None => google::Google::from_env(),
    }
    .model("gemini-2.5-flash");

    // A `Secret` prints as "<redacted>" in Debug, Display and Serialize.
    let secret = Secret::new(
        key.map(str::to_owned)
            .unwrap_or_else(|| std::env::var("OPENAI_API_KEY").unwrap_or_default()),
    );
    let keyed = openai::OpenAi::from_env()
        .api_key(secret)
        .model("gpt-4.1-mini");

    // Provider-level headers apply to every model built from that provider.
    let with_header = provider
        .clone()
        .header("x-application", "examples")
        .model("gpt-4.1-mini");
    // #endregion

    let prompt = "Reply with the single word: ready.";
    let mut answers = Vec::new();
    answers.push(
        client
            .text(TextRequest::prompt(gpt, prompt).max_tokens(20))
            .await?,
    );
    for model in [chat, claude, gemini, keyed, with_header] {
        answers.push(client.text(TextRequest::prompt(model, prompt)).await?);
    }
    Ok((answers, provider.models().len()))
}

#[tokio::main]
async fn main() -> Result<()> {
    let (answers, bundled) = run(&Client::default_http(), None).await?;
    println!("answers={answers:?} bundled={bundled}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_providers_built_in_example() {
        let transport =
            CassetteTransport::load("examples/providers/built-in", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let (answers, bundled) = super::run(&client, Some("fixture")).await.unwrap();
        assert_eq!(answers.len(), 6);
        assert!(answers.iter().all(|a| !a.is_empty()));
        assert!(bundled > 0);
        transport.assert_exhausted();
    }
}
