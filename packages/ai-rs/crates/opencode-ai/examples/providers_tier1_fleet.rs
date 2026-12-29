//! Tier 1 router and OpenAI-compatible provider fleet catalog & live/recorded usage.
//! Mirrors the Tier 1 provider section of `packages/ai/examples/providers/catalog.ts`.

#[cfg(all(
    feature = "cerebras",
    feature = "cloudflare-ai-gateway",
    feature = "cloudflare-workers-ai",
    feature = "cohere",
    feature = "deepinfra",
    feature = "deepseek",
    feature = "digitalocean",
    feature = "fireworks",
    feature = "groq",
    feature = "mistral",
    feature = "openai-compatible",
    feature = "openrouter",
    feature = "togetherai",
    feature = "venice",
    feature = "vercel-ai-gateway",
    feature = "xai"
))]
pub fn tier1_models() -> Vec<opencode_ai::Model> {
    use opencode_ai::provider::ModelDefinition;
    use opencode_ai::providers::{
        cerebras, cloudflare_ai_gateway, cloudflare_workers_ai, cohere, deepinfra, deepseek,
        digitalocean, fireworks, groq, mistral, openai_compatible, openrouter, togetherai, venice,
        vercel_ai_gateway, xai,
    };

    // #region catalog
    // Every Tier 1 provider. Building a model sends nothing; URL settings (account, gateway, base_url) are bound now.
    let local =
        openai_compatible::OpenAiCompatible::with_id("local", "http://localhost:8080/v1").no_auth();
    vec![
        cerebras::Cerebras::from_env().model("llama-3.3-70b"),
        cloudflare_ai_gateway::CloudflareAiGateway::account("account")
            .gateway_id("default")
            .build()
            .model("workers-ai/@cf/meta/llama-3.1-8b-instruct"),
        cloudflare_workers_ai::CloudflareWorkersAi::from_config(
            cloudflare_workers_ai::CloudflareWorkersAiConfig::account("account"),
        )
        .model("@cf/meta/llama-3.1-8b-instruct"),
        cohere::Cohere::from_env().model("command-a-03-2025"),
        cohere::Cohere::from_env()
            .model_with(
                "command-a-reasoning-08-2025",
                ModelDefinition::api("chat-completions"),
            )
            .unwrap(),
        deepinfra::DeepInfra::from_env().model("meta-llama/Llama-3.3-70B-Instruct"),
        deepseek::DeepSeek::from_env().model("deepseek-chat"),
        digitalocean::DigitalOcean::from_env().model("llama3.3-70b-instruct"),
        fireworks::Fireworks::from_env().model("accounts/fireworks/models/llama-v3p3-70b-instruct"),
        groq::Groq::from_env().model("llama-3.3-70b-versatile"),
        mistral::Mistral::from_env().model("mistral-small-latest"),
        local.model("llama-3.3-70b"),
        local
            .model_with("gpt-oss-120b", ModelDefinition::api("responses"))
            .unwrap(),
        openrouter::OpenRouter::from_env().model("openai/gpt-4.1-mini"),
        openrouter::OpenRouter::from_env()
            .model_with("openai/gpt-5.4-mini", ModelDefinition::api("responses"))
            .unwrap(),
        togetherai::TogetherAi::from_env().model("meta-llama/Llama-3.3-70B-Instruct-Turbo"),
        venice::Venice::from_env().model("venice-uncensored"),
        vercel_ai_gateway::VercelAiGateway::from_env().model("openai/gpt-4.1-mini"),
        xai::Xai::from_env().model("grok-4.5"),
    ]
    // #endregion
}

fn main() {
    #[cfg(all(
        feature = "cerebras",
        feature = "cloudflare-ai-gateway",
        feature = "cloudflare-workers-ai",
        feature = "cohere",
        feature = "deepinfra",
        feature = "deepseek",
        feature = "digitalocean",
        feature = "fireworks",
        feature = "groq",
        feature = "mistral",
        feature = "openai-compatible",
        feature = "openrouter",
        feature = "togetherai",
        feature = "venice",
        feature = "vercel-ai-gateway",
        feature = "xai"
    ))]
    for model in tier1_models() {
        println!(
            "{}/{} {:?} {}",
            model.provider(),
            model.id(),
            model.kind(),
            model.api().name()
        );
    }
}

#[cfg(all(
    test,
    feature = "cerebras",
    feature = "cloudflare-ai-gateway",
    feature = "cloudflare-workers-ai",
    feature = "cohere",
    feature = "deepinfra",
    feature = "deepseek",
    feature = "digitalocean",
    feature = "fireworks",
    feature = "groq",
    feature = "mistral",
    feature = "openai-compatible",
    feature = "openrouter",
    feature = "togetherai",
    feature = "venice",
    feature = "vercel-ai-gateway",
    feature = "xai"
))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::provider::ModelDefinition;
    use opencode_ai::providers::{cohere, openrouter};
    use opencode_ai::{Client, TextRequest};
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn constructs_all_tier1_models_and_replays_tier1_cassettes() {
        let models = super::tier1_models();
        assert_eq!(models.len(), 19);

        let transport = CassetteTransport::load(
            "cohere/streams-native-text-and-usage",
            ReplayOptions::default(),
        )
        .unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let ok = client
            .text(
                TextRequest::prompt(
                    cohere::Cohere::from_env()
                        .api_key("fixture")
                        .model("command-a-03-2025"),
                    "Reply exactly: OK",
                )
                .max_tokens(64),
            )
            .await
            .unwrap();
        assert!(ok.trim().starts_with("OK"));
        transport.assert_exhausted();

        let resp_transport = CassetteTransport::load(
            "openrouter-responses/streams-text",
            ReplayOptions::default(),
        )
        .unwrap();
        let resp_client = Client::builder()
            .transport(Arc::new(resp_transport.clone()))
            .build()
            .unwrap();
        let resp_ok = resp_client
            .text(
                TextRequest::prompt(
                    openrouter::OpenRouter::from_env()
                        .api_key("fixture")
                        .model_with("openai/gpt-5.4-mini", ModelDefinition::api("responses"))
                        .unwrap(),
                    "Reply exactly: OK",
                )
                .max_tokens(64),
            )
            .await
            .unwrap();
        assert!(resp_ok.trim().starts_with("OK"));
        resp_transport.assert_exhausted();
    }
}
