//! Meta direct Model API example (Responses, Chat, Messages + hosted web search).

#[cfg(feature = "meta")]
mod example {
    use opencode_ai::providers::meta::{self, WebSearchOptions};
    use opencode_ai::providers::openai::OpenAiResponsesOptions;
    use opencode_ai::{Client, Message, Result, Secret, TextRequest};

    pub async fn run(client: &Client) -> Result<String> {
        // #region meta
        // Without `.api_key(...)`, `meta::Meta::from_env()` reads `META_API_KEY` lazily.
        // Default language API is stateless Responses (`store: false`, encrypted reasoning).
        let provider = meta::Meta::from_env().api_key(Secret::new("fixture"));
        let responses = provider.model("muse-spark-1.3");
        let _chat = provider.chat("muse-spark-1.3");
        let _messages = provider.messages("muse-spark-1.3");

        let answer = client
            .text(
                TextRequest::prompt(
                    responses,
                    "What is 173 multiplied by 219? Reply with only the final integer.",
                )
                .native(
                    OpenAiResponsesOptions::default()
                        .reasoning_effort(opencode_ai::ReasoningEffort::Low),
                )
                .max_tokens(1024),
            )
            .await?;
        // #endregion
        Ok(answer)
    }

    pub async fn run_hosted_search(client: &Client) -> Result<String> {
        // #region meta-search
        let provider = meta::Meta::from_env().api_key(Secret::new("fixture"));
        let model = provider.model("muse-spark-1.3");
        let prompt = "Use web search to find NASA's page identifying the first person to walk on the Moon. Answer in one sentence with a source citation.";

        let first = client
            .generate(
                TextRequest::prompt(model.clone(), prompt)
                    .tools([meta::web_search(WebSearchOptions::default())])
                    .native(
                        OpenAiResponsesOptions::default()
                            .reasoning_effort(opencode_ai::ReasoningEffort::Low)
                            .include(["reasoning.encrypted_content", "web_search_call.results"]),
                    )
                    .max_tokens(2048),
            )
            .await?;

        let follow_up = client
            .text(
                TextRequest::messages(
                    model,
                    [
                        Message::user(prompt),
                        Message::assistant(first.message),
                        Message::user(
                            "Using the information already found, reply with just that person's surname.",
                        ),
                    ],
                )
                .native(
                    OpenAiResponsesOptions::default()
                        .reasoning_effort(opencode_ai::ReasoningEffort::Low)
                        .include(["reasoning.encrypted_content", "web_search_call.results"]),
                )
                .max_tokens(2048),
            )
            .await?;
        // #endregion
        Ok(follow_up)
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "meta"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    println!("{}", example::run(&client).await?);
    println!("{}", example::run_hosted_search(&client).await?);
    Ok(())
}

#[cfg(not(all(feature = "reqwest-transport", feature = "meta")))]
fn main() {}

#[cfg(all(test, feature = "meta"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_meta_responses_and_search_cassettes() {
        let transport = CassetteTransport::load(
            "meta-responses/streams-text-with-low-reasoning",
            ReplayOptions::default(),
        )
        .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let answer = super::example::run(&client).await.unwrap();
        assert_eq!(answer.replace(',', "").trim(), "37887");
        transport.assert_exhausted();

        let search_transport = CassetteTransport::load(
            "meta-search/searches-and-replays-grounded-responses",
            ReplayOptions::default(),
        )
        .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(search_transport.clone()))
            .build()
            .unwrap();
        let surname = super::example::run_hosted_search(&client).await.unwrap();
        assert!(surname.to_ascii_lowercase().contains("armstrong"));
        search_transport.assert_exhausted();
    }
}
