//! Alibaba Cloud Model Studio multi-API provider example (Chat, Messages, Responses + hosted tools).

#[cfg(feature = "alibaba")]
mod example {
    use opencode_ai::providers::alibaba::{self, REGION_AP_SOUTHEAST_1};
    use opencode_ai::{Client, Request, Result, Secret};

    pub async fn run(client: &Client) -> Result<String> {
        // #region alibaba
        // Configure an explicit region (or `.workspace_id(...)` / `provider_base_url(...)`).
        // Without `.api_key(...)`, Alibaba reads `DASHSCOPE_API_KEY`, then `ALIBABA_API_KEY`.
        let provider =
            alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)?.api_key(Secret::new("fixture"));

        // Default language API is Chat Completions; Messages and Responses are also served.
        let chat = provider.model("qwen3.8-max");
        let _messages = provider.messages("qwen3.8-max");
        let _responses = provider.responses("qwen3.8-max");

        let answer = client
            .text(
                Request::prompt(
                    chat,
                    "What is 173 multiplied by 219? Reply with only the final integer.",
                )
                .reasoning_effort(opencode_ai::ReasoningEffort::Low)
                .max_tokens(4096),
            )
            .await?;
        // #endregion
        Ok(answer)
    }

    pub async fn run_hosted_code_interpreter(client: &Client) -> Result<String> {
        // #region alibaba-hosted-tools
        let provider =
            alibaba::Alibaba::region(REGION_AP_SOUTHEAST_1)?.api_key(Secret::new("fixture"));
        let model = provider.responses("qwen3.8-max");

        let answer = client
            .generate(
                Request::prompt(
                    model,
                    "Use the code interpreter to compute the SHA-256 hash of the UTF-8 string hello (no newline). Reply with only the hash.",
                )
                .tools([alibaba::code_interpreter()])
                .reasoning_effort(opencode_ai::ReasoningEffort::Low)
                .max_tokens(4096),
            )
            .await?
            .message
            .text();
        // #endregion
        Ok(answer)
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "alibaba"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    println!("{}", example::run(&client).await?);
    println!("{}", example::run_hosted_code_interpreter(&client).await?);
    Ok(())
}

#[cfg(not(all(feature = "reqwest-transport", feature = "alibaba")))]
fn main() {}

#[cfg(all(test, feature = "alibaba"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_alibaba_chat_and_hosted_code_interpreter_cassettes() {
        let transport = CassetteTransport::load(
            "alibaba-chat/qwen-3-8-max-streams-low-effort",
            ReplayOptions::default(),
        )
        .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let answer = super::example::run(&client).await.unwrap();
        assert!(answer.replace(',', "").contains("37887"));
        transport.assert_exhausted();

        let hosted = CassetteTransport::load(
            "alibaba-responses/qwen-3-8-max-uses-hosted-code-interpreter",
            ReplayOptions::default(),
        )
        .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(hosted.clone()))
            .build()
            .unwrap();
        let hash = super::example::run_hosted_code_interpreter(&client)
            .await
            .unwrap();
        assert!(hash.contains("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"));
        hosted.assert_exhausted();
    }
}
