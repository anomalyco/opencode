#[cfg(all(
    feature = "openai",
    feature = "openai-compatible",
    feature = "opencode",
    feature = "catalog",
))]
mod example {
    use opencode_ai::apis;
    use opencode_ai::provider::ModelDefinition;
    use opencode_ai::providers::{openai, openai_compatible, opencode};
    use opencode_ai::{AuthSource, Provider, Result};

    pub fn run() -> Result<Vec<String>> {
        // #region catalog
        // Built-in providers with bundled models.dev catalogs and wire APIs. Building a model sends nothing.
        let models = vec![
            openai::OpenAi::from_env().model("gpt-5.4"),
            openai::OpenAi::from_env()
                .model_with("gpt-4.1-mini", ModelDefinition::api("chat-completions"))?,
            openai_compatible::OpenAiCompatible::with_id("local", "http://localhost:8080/v1")
                .no_auth()
                .model("llama-3.3-70b"),
            openai_compatible::OpenAiCompatible::with_id("local", "http://localhost:8080/v1")
                .no_auth()
                .model_with("gpt-oss-120b", ModelDefinition::api("responses"))?,
            opencode::OpenCode::from_env().model("gpt-5-nano"),
            opencode::OpenCode::from_env().model("deepseek-v4.1-flash"),
        ];

        // The built-in wire APIs, to serve from a provider of your own. The first API of each kind is its default.
        let host = Provider::builder("my-host")
            .base_url("https://llm.example.com/v1")
            .auth(AuthSource::bearer_env(["MY_HOST_API_KEY"]))
            .api(apis::responses())
            .api(apis::chat_completions())
            .build()?;
        let served = vec![
            host.try_model("default")?,
            host.try_model_with("chat", ModelDefinition::api("chat-completions"))?,
        ];
        // #endregion

        Ok(models
            .into_iter()
            .chain(served)
            .map(|m| {
                format!(
                    "{}/{} {:?} {}",
                    m.provider(),
                    m.id(),
                    m.kind(),
                    m.api().name()
                )
            })
            .collect())
    }
}

#[cfg(all(
    feature = "openai",
    feature = "openai-compatible",
    feature = "opencode",
    feature = "catalog",
))]
fn main() -> opencode_ai::Result<()> {
    for line in example::run()? {
        println!("{line}");
    }
    Ok(())
}

#[cfg(not(all(
    feature = "openai",
    feature = "openai-compatible",
    feature = "opencode",
    feature = "catalog",
)))]
fn main() {}

#[cfg(all(
    test,
    feature = "openai",
    feature = "openai-compatible",
    feature = "opencode",
    feature = "catalog",
))]
mod tests {
    #[test]
    fn builds_catalog_and_custom_host_models_offline() {
        let lines = super::example::run().unwrap();
        assert!(
            lines
                .iter()
                .any(|l| l == "openai/gpt-5.4 Language responses")
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "openai/gpt-4.1-mini Language chat-completions")
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "opencode/gpt-5-nano Language responses")
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "opencode/deepseek-v4.1-flash Language chat-completions")
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "my-host/default Language responses")
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "my-host/chat Language chat-completions")
        );
    }
}
