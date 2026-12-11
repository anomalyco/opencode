//! Z.AI and Z.AI Coding Plan provider example (Chat, Messages, Responses).

#[cfg(all(feature = "zai", feature = "zai-coding-plan"))]
mod example {
    use opencode_ai::providers::{zai, zai_coding_plan};
    use opencode_ai::{Client, Request, Result, Secret};

    pub async fn run(client: &Client) -> Result<String> {
        // #region zai
        // Standard Z.AI reads `ZAI_API_KEY` and defaults to Chat Completions.
        let standard = zai::provider().api_key(Secret::new("fixture"));
        let model = standard.model("glm-5.3");

        // Z.AI Coding Plan uses dedicated coding endpoints and also serves Messages and Responses.
        let coding = zai_coding_plan::provider().api_key(Secret::new("fixture"));
        let _coding_chat = coding.model("glm-5.3");
        let _coding_messages = zai_coding_plan::messages_model(&coding, "glm-5.3");
        let _coding_responses = zai_coding_plan::responses_model(&coding, "glm-5.3");

        let answer = client
            .text(
                Request::prompt(
                    model,
                    "What is 173 multiplied by 219? Reply with only the final integer.",
                )
                .native_entry("reasoningEffort", "low")
                .max_tokens(4096),
            )
            .await?;
        // #endregion
        Ok(answer)
    }
}

#[cfg(all(
    feature = "reqwest-transport",
    feature = "zai",
    feature = "zai-coding-plan"
))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    println!("{}", example::run(&client).await?);
    Ok(())
}

#[cfg(not(all(
    feature = "reqwest-transport",
    feature = "zai",
    feature = "zai-coding-plan"
)))]
fn main() {}

#[cfg(all(test, feature = "zai", feature = "zai-coding-plan"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_zai_glm_5_3_cassette() {
        let transport = CassetteTransport::load(
            "zai-chat/glm-5-3-streams-low-effort",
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
    }
}
